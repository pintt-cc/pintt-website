-- 0017：線上申請
-- 三種申請：
--   article = 刪除整篇文章（從公開站隱藏）
--   pushes  = 遮蔽某篇文章裡某個 ID 的推文
--   user    = 遮蔽某個 ID 全站的文章與推文
-- 兩種處理方式：
--   instant = 立即處理：Email 驗證通過就先生效（隱藏／遮蔽，可還原），管理員之後確認或駁回（駁回即還原）
--   review  = 審核處理：不驗證 Email，管理員審核通過才生效；有留 Email 的會收到通過通知
-- 申請人必須選擇原因類別，並附上 1～3 張證明圖片（重新編碼去除 EXIF 等中繼資料、加密存放，結案一段時間後刪除）。
-- Email 原文以會員服務的金鑰加密，只用來寄驗證信與結果通知，用完即清除；另存帶金鑰的雜湊做次數限制。
-- 套用／還原的邏輯集中在 SECURITY DEFINER 函式，會員服務不需要 archive 的寫入權限。

-- ---------- 全站規則可以同時隱藏此人的文章 ----------
ALTER TABLE archive.mask_rules
    ADD COLUMN hide_articles boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT mask_rules_hide_scope CHECK (NOT hide_articles OR article_id IS NULL);
GRANT UPDATE (hide_articles) ON archive.mask_rules TO pintt_admin;

-- 申請人輸入的 ID 大小寫不一定正確，用這兩個索引找出實際的寫法
CREATE INDEX pushes_user_lower ON archive.pushes (lower(user_id));
CREATE INDEX articles_author_lower ON archive.articles (lower(index_author));

-- 公開視圖：多排除「作者被全站規則隱藏」的文章（欄位不變，相依視圖不受影響）
CREATE OR REPLACE VIEW pub.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       coalesce(b.title, b.name) AS board_title,
       a.ptt_id,
       'https://www.ptt.cc/bbs/' || b.name || '/' || a.ptt_id || '.html' AS source_url,
       coalesce(a.author, a.index_author) AS author,
       coalesce(a.title, a.index_title) AS title,
       a.posted_ts,
       a.published_at,
       a.hot_at,
       a.net_push,
       a.push_up,
       a.push_down,
       a.push_arrow,
       a.ptt_deleted_at IS NOT NULL AS deleted_on_ptt,
       a.last_fetched_at,
       a.state = 'public' AS published,
       regexp_replace(a.latest_body, '⟦ip:\d+⟧', '(隱藏)', 'g') AS body
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE a.hot_at IS NOT NULL AND NOT a.public_hidden
   AND (a.state = 'public' OR (a.state = 'watching' AND a.ptt_deleted_at IS NULL))
   AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                    WHERE r.article_id IS NULL AND r.hide_articles
                      AND lower(r.user_id) = lower(a.index_author));

-- ---------- 申請案件 ----------
CREATE SCHEMA requests;
REVOKE ALL ON SCHEMA requests FROM PUBLIC;

CREATE TABLE requests.cases (
    id                bigserial PRIMARY KEY,
    kind              text NOT NULL CHECK (kind IN ('article', 'pushes', 'user')),
    mode              text NOT NULL CHECK (mode IN ('instant', 'review')),
    -- unverified：等 Email 驗證（立即處理）／applied：已生效、待管理員確認／pending：待審核
    -- approved／rejected／reverted（通過後又撤銷）／expired（驗證信過期）
    status            text NOT NULL CHECK (status IN ('unverified', 'applied', 'pending', 'approved', 'rejected', 'reverted', 'expired')),
    article_id        bigint REFERENCES archive.articles (id),
    ptt_user          text CHECK (ptt_user ~ '^[A-Za-z0-9]{1,16}$'),
    target            text CHECK (char_length(target) <= 100),      -- 看板/文章代碼（寄通知信用）
    relation          text NOT NULL CHECK (relation IN ('author', 'pusher', 'mentioned', 'other')),
    reason_code       text NOT NULL CHECK (reason_code IN ('privacy', 'defamation', 'harassment', 'copyright', 'self', 'other')),
    reason            text NOT NULL CHECK (char_length(reason) <= 2000),   -- 補充說明；選「其他」時必填
    proofs_deleted_at timestamptz,
    email_enc         bytea,
    email_hash        bytea,
    has_email         boolean GENERATED ALWAYS AS (email_hash IS NOT NULL) STORED,
    email_verified_at timestamptz,
    notify_pending    boolean NOT NULL DEFAULT false,   -- 審核通過，等會員服務寄通知
    notified_at       timestamptz,
    ip_hash           bytea,
    created_at        timestamptz NOT NULL DEFAULT now(),
    -- 這個案件實際改了什麼（還原時只還原自己改的）
    applied_at            timestamptz,
    applied_hidden        boolean NOT NULL DEFAULT false,
    applied_rule_id       bigint REFERENCES archive.mask_rules (id) ON DELETE SET NULL,
    applied_rule_created  boolean NOT NULL DEFAULT false,
    applied_hide_articles boolean NOT NULL DEFAULT false,
    decided_at        timestamptz,
    decided_by        integer REFERENCES admin.users (id),
    decision_note     text CHECK (char_length(decision_note) <= 1000),
    CHECK (kind = 'user' OR article_id IS NOT NULL),
    CHECK (kind = 'article' OR ptt_user IS NOT NULL),
    CHECK (mode = 'review' OR email_hash IS NOT NULL)
);
CREATE INDEX request_cases_status ON requests.cases (status, created_at DESC);
CREATE INDEX request_cases_email ON requests.cases (email_hash, created_at DESC);
CREATE INDEX request_cases_ip ON requests.cases (ip_hash, created_at DESC);
CREATE INDEX request_cases_article ON requests.cases (article_id);

-- 證明圖片：重新編碼成 PNG／JPEG（去除中繼資料）後加密，金鑰為 secrets_key（會員服務寫入、後台讀取）
CREATE TABLE requests.proofs (
    case_id    bigint NOT NULL REFERENCES requests.cases (id) ON DELETE CASCADE,
    n          smallint NOT NULL CHECK (n BETWEEN 0 AND 2),
    mime       text NOT NULL CHECK (mime IN ('image/png', 'image/jpeg')),
    width      integer NOT NULL,
    height     integer NOT NULL,
    bytes      integer NOT NULL,
    data_enc   bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (case_id, n)
);

CREATE TABLE requests.email_tokens (
    token_hash bytea PRIMARY KEY,
    case_id    bigint NOT NULL REFERENCES requests.cases (id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL,
    used_at    timestamptz
);

-- ---------- 查詢用函式（會員服務讀不到 archive） ----------

-- 依看板與文章代碼找文章
CREATE FUNCTION requests.find_article(p_board text, p_pid text)
RETURNS TABLE (article_id bigint, board text, ptt_id text, title text, author_id text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
    SELECT a.id, b.name, a.ptt_id, coalesce(a.title, a.index_title), a.index_author
      FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
     WHERE lower(b.name) = lower(p_board) AND a.ptt_id = p_pid AND a.state <> 'purged'
     LIMIT 1
$$;

-- 申請人輸入的 ID → 本站資料裡實際的寫法（大小寫）與數量；p_article 有值時只看那一篇
CREATE FUNCTION requests.find_user(p_user text, p_article bigint)
RETURNS TABLE (user_id text, pushes bigint, articles bigint)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
    WITH p AS (
        SELECT x.user_id FROM archive.pushes x
         WHERE lower(x.user_id) = lower(p_user) AND (p_article IS NULL OR x.article_id = p_article)
    ), a AS (
        SELECT x.index_author FROM archive.articles x
         WHERE p_article IS NULL AND lower(x.index_author) = lower(p_user) AND x.state <> 'purged'
    )
    SELECT coalesce((SELECT user_id FROM p LIMIT 1), (SELECT index_author FROM a LIMIT 1), p_user),
           (SELECT count(*) FROM p), (SELECT count(*) FROM a)
$$;

-- ---------- 套用與還原 ----------

-- 套用申請。會員服務只能套用「立即處理、已驗證 Email」的案件；後台審核通過時傳入管理員 id。
CREATE FUNCTION requests.apply(p_case bigint, p_actor integer) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive, requests AS $$
DECLARE
    c       requests.cases%ROWTYPE;
    rid     bigint;
    created boolean := false;
    hid     boolean := false;
    hide    boolean := false;
    n       integer;
    note    text := '線上申請 #' || p_case;
BEGIN
    SELECT * INTO c FROM requests.cases WHERE id = p_case FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'request % not found', p_case; END IF;
    IF c.applied_at IS NOT NULL THEN RETURN; END IF;
    IF session_user = 'pintt_member' AND (c.mode <> 'instant' OR c.email_verified_at IS NULL OR p_actor IS NOT NULL) THEN
        RAISE EXCEPTION 'request % cannot be applied by member service', p_case;
    END IF;

    IF c.kind = 'article' THEN
        UPDATE archive.articles SET public_hidden = true
         WHERE id = c.article_id AND NOT public_hidden AND state <> 'purged';
        GET DIAGNOSTICS n = ROW_COUNT;
        hid := n > 0;
    ELSE
        SELECT id INTO rid FROM archive.mask_rules
         WHERE user_id = c.ptt_user
           AND article_id IS NOT DISTINCT FROM (CASE WHEN c.kind = 'pushes' THEN c.article_id END);
        IF rid IS NULL THEN
            INSERT INTO archive.mask_rules (user_id, article_id, note, created_by, hide_articles)
            VALUES (c.ptt_user, CASE WHEN c.kind = 'pushes' THEN c.article_id END, note, p_actor, c.kind = 'user')
            RETURNING id INTO rid;
            created := true;
        ELSIF c.kind = 'user' THEN
            UPDATE archive.mask_rules SET hide_articles = true WHERE id = rid AND NOT hide_articles;
            GET DIAGNOSTICS n = ROW_COUNT;
            hide := n > 0;
        END IF;
        UPDATE archive.pushes
           SET masked_at = now(), mask_note = note, masked_by = p_actor, mask_rule_id = rid
         WHERE user_id = c.ptt_user AND (c.kind = 'user' OR article_id = c.article_id) AND masked_at IS NULL;
    END IF;

    UPDATE requests.cases
       SET applied_at = now(), applied_hidden = hid, applied_rule_id = rid,
           applied_rule_created = created, applied_hide_articles = hide OR (created AND c.kind = 'user')
     WHERE id = p_case;
END $$;

-- 還原（駁回已生效的立即處理、或撤銷已通過的案件）：只還原這個案件自己改的部分
CREATE FUNCTION requests.revert(p_case bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive, requests AS $$
DECLARE
    c requests.cases%ROWTYPE;
    r archive.mask_rules%ROWTYPE;
BEGIN
    SELECT * INTO c FROM requests.cases WHERE id = p_case FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'request % not found', p_case; END IF;
    IF c.applied_at IS NULL THEN RETURN; END IF;

    IF c.applied_hidden THEN
        UPDATE archive.articles SET public_hidden = false WHERE id = c.article_id;
    END IF;
    IF c.applied_rule_id IS NOT NULL THEN
        SELECT * INTO r FROM archive.mask_rules WHERE id = c.applied_rule_id;
        IF FOUND AND c.applied_rule_created THEN
            -- 跟後台刪除規則相同：解除這條規則遮的推文，其他仍有效的規則重新套用
            UPDATE archive.pushes SET masked_at = NULL, mask_note = NULL, masked_by = NULL, mask_rule_id = NULL
             WHERE mask_rule_id = r.id;
            DELETE FROM archive.mask_rules WHERE id = r.id;
            UPDATE archive.pushes p
               SET masked_at = now(), mask_note = o.note, masked_by = o.created_by, mask_rule_id = o.id
              FROM archive.mask_rules o
             WHERE p.masked_at IS NULL AND p.user_id = r.user_id AND o.user_id = r.user_id
               AND (o.article_id IS NULL OR o.article_id = p.article_id);
        ELSIF FOUND AND c.applied_hide_articles THEN
            UPDATE archive.mask_rules SET hide_articles = false WHERE id = r.id;
        END IF;
    END IF;

    UPDATE requests.cases
       SET applied_at = NULL, applied_hidden = false, applied_rule_id = NULL,
           applied_rule_created = false, applied_hide_articles = false
     WHERE id = p_case;
END $$;

REVOKE ALL ON FUNCTION requests.find_article(text, text), requests.find_user(text, bigint),
    requests.apply(bigint, integer), requests.revert(bigint) FROM PUBLIC;

-- ---------- 權限：會員服務 ----------
GRANT USAGE ON SCHEMA requests TO pintt_member;
GRANT SELECT, INSERT ON requests.cases TO pintt_member;
GRANT UPDATE (status, email_enc, email_verified_at, notify_pending, notified_at, proofs_deleted_at) ON requests.cases TO pintt_member;
GRANT SELECT (case_id, n, created_at), INSERT, DELETE ON requests.proofs TO pintt_member;
GRANT USAGE ON SEQUENCE requests.cases_id_seq TO pintt_member;
GRANT SELECT, INSERT, UPDATE, DELETE ON requests.email_tokens TO pintt_member;
GRANT EXECUTE ON FUNCTION requests.find_article(text, text), requests.find_user(text, bigint),
    requests.apply(bigint, integer) TO pintt_member;
-- 收到申請時通知管理員
GRANT USAGE ON SCHEMA ops TO pintt_member;
GRANT INSERT ON ops.notifications TO pintt_member;
GRANT USAGE ON SEQUENCE ops.notifications_id_seq TO pintt_member;

-- ---------- 權限：後台（看不到 Email 原文以外的一切；Email 只能清除） ----------
GRANT USAGE ON SCHEMA requests TO pintt_admin;
GRANT SELECT (id, kind, mode, status, article_id, ptt_user, target, relation, reason_code, reason, proofs_deleted_at, has_email, email_verified_at,
              notify_pending, notified_at, created_at, applied_at, applied_hidden, applied_rule_id,
              applied_rule_created, applied_hide_articles, decided_at, decided_by, decision_note)
    ON requests.cases TO pintt_admin;
GRANT UPDATE (status, decided_at, decided_by, decision_note, notify_pending, email_enc) ON requests.cases TO pintt_admin;
GRANT SELECT ON requests.proofs TO pintt_admin;
GRANT EXECUTE ON FUNCTION requests.apply(bigint, integer), requests.revert(bigint) TO pintt_admin;
