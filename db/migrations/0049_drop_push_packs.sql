-- 0049：拿掉推文封存包（0041、0045）與內容增量（0045）
--
-- 舊文冷儲存（0047）上線後，伺服器只留最近 archive.keep_days 天的文章，更舊的整篇搬走；
-- 推文封存包只省下這 30 天內停止觀察文章的空間，卻讓每個讀寫推文的地方都要多一層，整套拿掉：
-- 1. 所有封存包還原回推文表與 latest_body（和封存前完全一致，見 0041 的 archive.unpacked）
-- 2. 公開站／會員的檢視表、刪除申請的函式改回只讀推文表
-- 3. 刪掉封存包的表、函式、觸發器；內容增量的紀錄表與備份紀錄的 content_excluded 欄位

-- ---------- 1. 全部還原（不再記刪除紀錄） ----------
-- 先一次鎖齊（之後要改的檢視表與封存包），避免和正在讀的連線互相等待
LOCK TABLE pub.articles, pub.pushes, mem.articles, mem.pushes, archive.all_pushes, archive.push_packs IN ACCESS EXCLUSIVE MODE;
DROP TRIGGER push_packs_tombstone ON archive.push_packs;
DO $$
DECLARE
    a bigint;
BEGIN
    FOR a IN SELECT article_id FROM archive.push_packs ORDER BY article_id LOOP
        PERFORM archive.unpack_pushes(a);
    END LOOP;
END $$;

-- ---------- 2. 檢視表與函式改回只讀推文表（欄位不變） ----------
CREATE OR REPLACE VIEW pub.pushes WITH (security_barrier = true) AS
SELECT p.article_id, p.ord, btrim(p.tag) AS tag,
       CASE WHEN p.masked_at IS NULL THEN p.user_id END AS user_id,
       CASE WHEN p.masked_at IS NULL THEN p.content END AS content,
       p.time_text, p.masked_at IS NOT NULL AS masked
  FROM archive.pushes p
  JOIN pub.articles a ON a.id = p.article_id
  JOIN archive.articles x ON x.id = p.article_id
 WHERE p.last_seen_at >= x.last_fetched_at AND NOT p.forwarded;

CREATE OR REPLACE VIEW mem.pushes WITH (security_barrier = true) AS
SELECT p.article_id, p.ord, btrim(p.tag) AS tag,
       CASE WHEN p.masked_at IS NULL THEN p.user_id END AS user_id,
       CASE WHEN p.masked_at IS NULL THEN p.content END AS content,
       p.time_text, p.masked_at IS NOT NULL AS masked
  FROM archive.pushes p
  JOIN archive.articles x ON x.id = p.article_id
 WHERE p.last_seen_at >= x.last_fetched_at AND NOT p.forwarded
   AND x.state = ANY (ARRAY['watching', 'public', 'deleted']::archive.article_state[]);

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
   AND a.backfill_at IS NULL
   AND (a.state = 'public' OR (a.state = 'watching' AND a.ptt_deleted_at IS NULL))
   AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                    WHERE r.article_id IS NULL AND r.hide_articles
                      AND lower(r.user_id) = lower(a.index_author));

CREATE OR REPLACE VIEW mem.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       coalesce(b.title, b.name) AS board_title,
       a.ptt_id,
       'https://www.ptt.cc/bbs/' || b.name || '/' || a.ptt_id || '.html' AS source_url,
       coalesce(a.author, a.index_author) AS author,
       coalesce(a.title, a.index_title) AS title,
       a.posted_ts,
       a.hot_at,
       a.net_push,
       a.push_up,
       a.push_down,
       a.push_arrow,
       a.ptt_deleted_at IS NOT NULL AS deleted_on_ptt,
       a.last_fetched_at,
       a.state = 'public' AS published,
       -- 和 pub.articles 的條件一致：公開站本來就看得到的爆文，任何人（含會員）都能看
       (a.hot_at IS NOT NULL AND NOT a.public_hidden
        AND (a.state = 'public' OR (a.state = 'watching' AND a.ptt_deleted_at IS NULL))) AS is_public_hot,
       CASE
           WHEN a.ptt_deleted_at IS NULL AND a.state = 'watching' THEN 'alive_new'
           WHEN a.ptt_deleted_at IS NULL THEN 'alive_old'
           WHEN a.ptt_delete_reason = 'expired' THEN 'del_expired'
           WHEN a.ptt_delete_reason = 'self' THEN 'del_self'
           WHEN a.ptt_delete_reason = 'moderator' THEN 'del_mod'
           ELSE 'del_unknown'
       END AS category,
       regexp_replace(a.latest_body, '⟦ip:\d+⟧', '(隱藏)', 'g') AS body
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE a.state IN ('watching', 'public', 'deleted')
   AND a.captured_at IS NOT NULL
   AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                    WHERE r.article_id IS NULL AND r.hide_articles
                      AND lower(r.user_id) = lower(a.index_author));

CREATE OR REPLACE FUNCTION requests.find_user(p_user text, p_article bigint)
RETURNS TABLE (user_id text, pushes bigint, articles bigint)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
    WITH p AS (
        SELECT x.user_id FROM archive.pushes x
         WHERE lower(x.user_id) = lower(p_user) AND (p_article IS NULL OR x.article_id = p_article)
        UNION ALL
        -- 冷儲存取回的文章
        SELECT e->>'user' FROM ops.archive_cache c CROSS JOIN LATERAL jsonb_array_elements(coalesce(c.data->'pushes', '[]'::jsonb)) e
         WHERE p_article IS NOT NULL AND c.kind = 'article' AND (c.data->>'id')::bigint = p_article
           AND lower(e->>'user') = lower(p_user)
    ), a AS (
        SELECT x.index_author FROM archive.articles x
         WHERE p_article IS NULL AND lower(x.index_author) = lower(p_user) AND x.state <> 'purged'
    )
    SELECT coalesce((SELECT user_id FROM p LIMIT 1), (SELECT index_author FROM a LIMIT 1), p_user),
           (SELECT count(*) FROM p), (SELECT count(*) FROM a)
$$;

CREATE OR REPLACE FUNCTION requests.apply(p_case bigint, p_actor integer) RETURNS void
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

CREATE OR REPLACE FUNCTION requests.revert(p_case bigint) RETURNS void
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

-- 後台的「這條規則遮了幾則」改直接數推文表
CREATE INDEX pushes_mask_rule ON archive.pushes (mask_rule_id) WHERE mask_rule_id IS NOT NULL;

-- ---------- 3. 刪掉封存包與內容增量 ----------
DROP FUNCTION archive.pack_frozen(integer);
DROP FUNCTION archive.unpack_user(text);
DROP FUNCTION archive.pack_pushes(bigint);
DROP FUNCTION archive.unpack_pushes(bigint);
DROP FUNCTION archive.rule_masked_count(bigint);
DROP VIEW archive.all_pushes;
DROP FUNCTION archive.unpacked(archive.push_packs);
DROP TABLE archive.push_packs;
DROP FUNCTION archive.pack_tombstone();
DROP TABLE archive.pack_tombstones;
DROP FUNCTION archive.ts_micros(timestamptz);
DROP FUNCTION archive.micros_ts(bigint);

DROP TABLE ops.content_exports;
ALTER TABLE ops.backups DROP COLUMN content_excluded;
