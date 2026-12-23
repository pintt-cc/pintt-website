-- 0101：梗圖牆、後台通過下架後通知搜尋引擎移除
-- （0100 是補文分支的清單儲存；遷移依檔名個別記錄，先後套用都可以）

-- ===== 一、梗圖牆 =====
-- 梗圖 = 近期公開文章的「推文」裡，被貼在好幾篇文章、而且不只一個人貼過的圖。
-- imager 每 5 分鐘重算一次；公開站經由 pub.* 讀，文章下架、推文遮蔽時當下就查不到，不用等重算。
CREATE TABLE archive.memes (
    sha256   bytea PRIMARY KEY REFERENCES archive.images(sha256) ON DELETE CASCADE,
    added_at timestamptz NOT NULL DEFAULT now()        -- 第一次達到門檻的時間（「最新」排序用）
);
-- 每張圖、每篇文章、每個人留最早的一則推文
CREATE TABLE archive.meme_uses (
    sha256     bytea   NOT NULL REFERENCES archive.memes(sha256) ON DELETE CASCADE,
    article_id bigint  NOT NULL,
    push_hash  bytea   NOT NULL,
    occurrence integer NOT NULL,
    url        text    NOT NULL,                       -- 網站實際載入的圖片網址
    PRIMARY KEY (sha256, article_id, push_hash, occurrence),
    FOREIGN KEY (article_id, push_hash, occurrence) REFERENCES archive.pushes(article_id, push_hash, occurrence) ON DELETE CASCADE
);
CREATE INDEX meme_uses_push ON archive.meme_uses (article_id, push_hash, occurrence);

-- 管理員從牆上拿掉的圖。不隨重算消失，也不影響文章頁
CREATE TABLE archive.meme_hidden (
    sha256    bytea PRIMARY KEY CHECK (length(sha256) = 32),
    hidden_at timestamptz NOT NULL DEFAULT now(),
    hidden_by integer REFERENCES admin.users(id),
    note      text CHECK (char_length(note) <= 500)
);
CREATE TABLE archive.meme_reports (
    id         bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    sha256     bytea NOT NULL CHECK (length(sha256) = 32),
    reason     text  NOT NULL CHECK (reason IN ('sexual', 'privacy', 'copyright', 'other')),
    ip_hash    bytea,
    created_at timestamptz NOT NULL DEFAULT now(),
    handled_at timestamptz
);
CREATE INDEX meme_reports_open ON archive.meme_reports (sha256) WHERE handled_at IS NULL;
-- 同一個人對同一張圖只算一次
CREATE UNIQUE INDEX meme_reports_once ON archive.meme_reports (sha256, ip_hash) WHERE handled_at IS NULL AND ip_hash IS NOT NULL;

CREATE FUNCTION archive.refresh_memes(p_since timestamptz, p_exclude text[], p_min_articles integer, p_min_users integer)
RETURNS integer LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE n integer;
BEGIN
    CREATE TEMP TABLE meme_new ON COMMIT DROP AS
    WITH l AS MATERIALIZED (
        SELECT l.article_id, l.url, coalesce(s.direct_url, l.url) AS shown, s.image_sha256 AS sha
          FROM archive.article_links l
          JOIN archive.image_sources s ON s.url = l.url AND s.variant = 'std' AND s.status = 'stored'
          JOIN pub.articles a ON a.id = l.article_id
         WHERE a.posted_ts > p_since
           AND NOT (lower(a.board) = ANY (p_exclude))
           AND s.host NOT IN ('youtu.be', 'youtube.com', 'www.youtube.com', 'm.youtube.com', 'i.ytimg.com')
    ), c AS (
        SELECT l.sha FROM l JOIN archive.images im ON im.sha256 = l.sha
         WHERE im.width >= 120 AND im.height >= 90
         GROUP BY l.sha HAVING count(DISTINCT l.article_id) >= p_min_articles
    ), u AS (
        SELECT DISTINCT ON (l.sha, l.article_id, lower(p.user_id))
               l.sha, l.article_id, p.push_hash, p.occurrence, l.shown, lower(p.user_id) AS who
          FROM l JOIN c ON c.sha = l.sha
          JOIN archive.articles x ON x.id = l.article_id
          JOIN archive.pushes p ON p.article_id = l.article_id AND strpos(p.content, l.url) > 0
         WHERE p.masked_at IS NULL AND NOT p.forwarded AND p.last_seen_at >= x.last_fetched_at
         ORDER BY l.sha, l.article_id, lower(p.user_id), p.ord, l.shown
    )
    SELECT u.sha, u.article_id, u.push_hash, u.occurrence, u.shown FROM u
     WHERE u.sha IN (SELECT sha FROM u GROUP BY sha
                     HAVING count(DISTINCT article_id) >= p_min_articles AND count(DISTINCT who) >= p_min_users);

    DELETE FROM archive.memes m WHERE NOT EXISTS (SELECT 1 FROM pg_temp.meme_new t WHERE t.sha = m.sha256);
    INSERT INTO archive.memes (sha256) SELECT DISTINCT sha FROM pg_temp.meme_new ON CONFLICT DO NOTHING;
    DELETE FROM archive.meme_uses u WHERE NOT EXISTS (
        SELECT 1 FROM pg_temp.meme_new t WHERE t.sha = u.sha256 AND t.article_id = u.article_id
                                   AND t.push_hash = u.push_hash AND t.occurrence = u.occurrence);
    INSERT INTO archive.meme_uses (sha256, article_id, push_hash, occurrence, url)
    SELECT sha, article_id, push_hash, occurrence, shown FROM pg_temp.meme_new
    ON CONFLICT (sha256, article_id, push_hash, occurrence) DO UPDATE SET url = EXCLUDED.url WHERE meme_uses.url <> EXCLUDED.url;
    SELECT count(*) INTO n FROM archive.memes;
    RETURN n;
END $$;
REVOKE ALL ON FUNCTION archive.refresh_memes(timestamptz, text[], integer, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION archive.refresh_memes(timestamptz, text[], integer, integer) TO pintt_imager;
GRANT SELECT ON archive.memes TO pintt_imager;
-- 梗圖的縮圖從備份做；原圖只在冷儲存的，排進取回佇列（備份服務取回後放進快取，imager 唯讀掛載）
GRANT USAGE ON SCHEMA ops TO pintt_imager;
GRANT SELECT, INSERT, UPDATE (last_access) ON ops.image_restores TO pintt_imager;

CREATE VIEW pub.memes WITH (security_barrier = true) AS
SELECT m.sha256, m.added_at, im.width, im.height, coalesce(im.fp_animated, im.mime = 'image/gif') AS animated,
       im.fp_dhash, im.fp_thumb, t.sha256 IS NOT NULL AS has_thumb
  FROM archive.memes m
  JOIN archive.images im ON im.sha256 = m.sha256
  LEFT JOIN archive.image_thumbs t ON t.sha256 = m.sha256
 WHERE NOT EXISTS (SELECT 1 FROM archive.meme_hidden h WHERE h.sha256 = m.sha256);

CREATE VIEW pub.meme_uses WITH (security_barrier = true) AS
SELECT u.sha256, u.url, a.id AS article_id, a.board, a.board_title, a.ptt_id, a.title, a.posted_ts,
       btrim(p.tag) AS tag, p.user_id, p.content
  FROM archive.meme_uses u
  JOIN archive.pushes p ON p.article_id = u.article_id AND p.push_hash = u.push_hash AND p.occurrence = u.occurrence
  JOIN pub.articles a ON a.id = u.article_id
  JOIN archive.articles x ON x.id = u.article_id
 WHERE p.masked_at IS NULL AND NOT p.forwarded AND p.last_seen_at >= x.last_fetched_at
   AND NOT EXISTS (SELECT 1 FROM archive.meme_hidden h WHERE h.sha256 = u.sha256);
GRANT SELECT ON pub.memes, pub.meme_uses TO pintt_public;

-- 檢舉：公開站只能呼叫這個函式。一張圖從「沒有待處理的檢舉」變成有，才通知一次
CREATE FUNCTION pub.report_meme(p_sha bytea, p_reason text, p_ip_hash bytea) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE first boolean;
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pub.memes WHERE sha256 = p_sha) THEN RETURN false; END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('meme_report:' || encode(p_sha, 'hex'), 0));
    first := NOT EXISTS (SELECT 1 FROM archive.meme_reports WHERE sha256 = p_sha AND handled_at IS NULL);
    INSERT INTO archive.meme_reports (sha256, reason, ip_hash) VALUES (p_sha, p_reason, p_ip_hash) ON CONFLICT DO NOTHING;
    IF first THEN
        INSERT INTO ops.notifications (source, kind, title, message, priority, tags)
        VALUES ('event', 'meme_report', '梗圖牆收到檢舉',
                '原因：' || CASE p_reason WHEN 'sexual' THEN '色情或裸露' WHEN 'privacy' THEN '個人隱私' WHEN 'copyright' THEN '著作權' ELSE '其他' END
                || '。請到後台「梗圖」處理。', 3, ARRAY['triangular_flag_on_post']);
    END IF;
    RETURN true;
END $$;
REVOKE ALL ON FUNCTION pub.report_meme(bytea, text, bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION pub.report_meme(bytea, text, bytea) TO pintt_public;

GRANT SELECT ON archive.memes, archive.meme_uses TO pintt_admin;
GRANT SELECT, INSERT, UPDATE, DELETE ON archive.meme_hidden TO pintt_admin;
GRANT SELECT, UPDATE (handled_at) ON archive.meme_reports TO pintt_admin;

-- ===== 二、下架申請經後台通過後，通知搜尋引擎（IndexNow）重抓 =====
-- 搜尋引擎重抓時看到 404 就會移除。只有後台按「通過」才排入；撤銷時取消，已送出的改成重新通知收錄
CREATE TABLE seo.indexnow_removals (
    article_id bigint PRIMARY KEY,
    board      text NOT NULL,
    ptt_id     text NOT NULL,
    queued_at  timestamptz NOT NULL DEFAULT now(),
    sent_at    timestamptz
);
GRANT SELECT, UPDATE (sent_at) ON seo.indexnow_removals TO pintt_seo;

CREATE FUNCTION requests.queue_removal_notice(p_case bigint) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE n integer;
BEGIN
    INSERT INTO seo.indexnow_removals (article_id, board, ptt_id)
    SELECT a.id, b.name, a.ptt_id
      FROM requests.cases c
      JOIN archive.articles a ON (c.kind = 'article' AND a.id = c.article_id)
                              OR (c.kind = 'user' AND lower(a.index_author) = lower(c.ptt_user)
                                  AND EXISTS (SELECT 1 FROM seo.indexnow_sent s WHERE s.article_id = a.id))
      JOIN archive.boards b ON b.id = a.board_id
     WHERE c.id = p_case AND c.status = 'approved'
       AND NOT EXISTS (SELECT 1 FROM pub.articles p WHERE p.id = a.id)
    ON CONFLICT (article_id) DO UPDATE SET queued_at = now(), sent_at = NULL;
    GET DIAGNOSTICS n = ROW_COUNT;
    RETURN n;
END $$;
-- 撤銷後又公開的文章：取消還沒送的；已送過移除通知的，讓它重新排入「新公開」通知
CREATE FUNCTION requests.cancel_removal_notice(p_case bigint) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog AS $$
    WITH back AS (
        DELETE FROM seo.indexnow_removals r
         USING requests.cases c, archive.articles a
         WHERE c.id = p_case AND a.id = r.article_id
           AND ((c.kind = 'article' AND a.id = c.article_id) OR (c.kind = 'user' AND lower(a.index_author) = lower(c.ptt_user)))
           AND EXISTS (SELECT 1 FROM pub.articles p WHERE p.id = a.id)
        RETURNING r.article_id, r.sent_at)
    DELETE FROM seo.indexnow_sent s USING back WHERE s.article_id = back.article_id AND back.sent_at IS NOT NULL;
$$;
REVOKE ALL ON FUNCTION requests.queue_removal_notice(bigint), requests.cancel_removal_notice(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION requests.queue_removal_notice(bigint), requests.cancel_removal_notice(bigint) TO pintt_admin;
-- 這版上線前就已經通過的案件補排一次
SELECT requests.queue_removal_notice(id) FROM requests.cases WHERE status = 'approved';
