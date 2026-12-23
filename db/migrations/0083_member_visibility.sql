-- 案件的 applied_at 是可撤銷的隱藏記錄，文章移到冷儲存後仍保留。
-- 手動隱藏的文章則在搬走時另外記下，以免撤銷申請時抹除手動設定。
CREATE TABLE archive.hidden_evicted (article_id bigint PRIMARY KEY);
CREATE FUNCTION archive.remember_hidden() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM requests.cases WHERE article_id = OLD.id AND kind = 'article'
                   AND applied_at IS NOT NULL AND applied_hidden) THEN
        INSERT INTO archive.hidden_evicted VALUES (OLD.id) ON CONFLICT DO NOTHING;
    END IF;
    RETURN OLD;
END $$;
REVOKE ALL ON FUNCTION archive.remember_hidden() FROM PUBLIC;
CREATE TRIGGER remember_hidden BEFORE DELETE ON archive.articles
    FOR EACH ROW WHEN (OLD.public_hidden) EXECUTE FUNCTION archive.remember_hidden();

CREATE VIEW mem.hidden_articles WITH (security_barrier = true) AS
SELECT article_id FROM requests.cases WHERE kind = 'article' AND applied_at IS NOT NULL
UNION ALL SELECT article_id FROM archive.hidden_evicted;
GRANT SELECT ON mem.hidden_articles TO pintt_member;

-- 反查單張圖片時從雜湊索引起查，不必先對整份 mem.article_images 排序去重。
CREATE VIEW mem.image_articles WITH (security_barrier = true) AS
SELECT s.image_sha256 AS sha256, l.article_id
FROM archive.image_sources s JOIN archive.article_links l ON l.url = s.url
WHERE s.status = 'stored' AND s.image_sha256 IS NOT NULL;
GRANT SELECT ON mem.image_articles TO pintt_member;

CREATE OR REPLACE VIEW mem.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       coalesce(b.title, b.name) AS board_title,
       a.ptt_id,
       'https://www.ptt.cc/bbs/' || b.name || '/' || a.ptt_id || '.html' AS source_url,
       coalesce(a.author, a.index_author) AS author,
       coalesce(a.title_full, a.title, a.index_title) AS title,
       a.posted_ts,
       a.hot_at,
       a.net_push,
       a.push_up,
       a.push_down,
       a.push_arrow,
       a.ptt_deleted_at IS NOT NULL AS deleted_on_ptt,
       a.last_fetched_at,
       a.state = 'public' AS published,
       (a.hot_at IS NOT NULL OR a.net_push > 5) AND NOT a.public_hidden AND a.latest_body IS NOT NULL
         AND (a.backfill_at IS NULL OR a.ptt_deleted_at IS NULL OR a.ptt_delete_reason = 'expired')
         AND (a.state = 'public' OR (a.state = 'watching' AND a.ptt_deleted_at IS NULL)) AS is_public_hot,
       CASE WHEN a.ptt_deleted_at IS NULL AND a.state = 'watching' THEN 'alive_new'
            WHEN a.ptt_deleted_at IS NULL THEN 'alive_old'
            WHEN a.ptt_delete_reason = 'expired' THEN 'del_expired'
            WHEN a.ptt_delete_reason = 'self' THEN 'del_self'
            WHEN a.ptt_delete_reason = 'moderator' THEN 'del_mod'
            ELSE 'del_unknown' END AS category,
       regexp_replace(a.latest_body, '⟦ip:\d+⟧', '(隱藏)', 'g') AS body
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE a.state = ANY (ARRAY['watching', 'public', 'deleted']::archive.article_state[])
   AND a.captured_at IS NOT NULL
   AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                    WHERE r.article_id IS NULL AND r.hide_articles
                      AND lower(r.user_id) = lower(a.index_author))
   AND NOT a.public_hidden
   AND NOT EXISTS (SELECT 1 FROM mem.hidden_articles h WHERE h.article_id = a.id);

CREATE OR REPLACE FUNCTION members.bookmark_list(p_member bigint)
RETURNS TABLE (article_id bigint, saved_at timestamptz, board text, board_title text, ptt_id text,
               title text, posted_ts timestamptz, net_push integer, available boolean)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH x AS (
        SELECT k.article_id, k.created_at, a, b, k,
               CASE WHEN EXISTS (SELECT 1 FROM mem.hidden_articles h WHERE h.article_id = k.article_id) THEN false
                    WHEN a.id IS NOT NULL THEN
                    a.state NOT IN ('taken_down', 'purged') AND NOT a.public_hidden
                    AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                                     WHERE r.article_id IS NULL AND r.hide_articles AND lower(r.user_id) = lower(a.index_author))
               ELSE
                    k.board IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM ops.archive_gone g WHERE g.board = k.board AND g.ptt_id = k.ptt_id)
                    AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                                     WHERE r.article_id IS NULL AND r.hide_articles
                                       AND lower(r.user_id) = lower(split_part(coalesce(k.author, ''), ' ', 1)))
               END AS ok
          FROM members.bookmarks k
          LEFT JOIN archive.articles a ON a.id = k.article_id
          LEFT JOIN archive.boards b ON b.id = a.board_id
         WHERE k.member_id = p_member
    )
    SELECT article_id, created_at,
           CASE WHEN ok THEN coalesce((b).name, (k).board) END,
           CASE WHEN ok THEN coalesce((b).title, (b).name, (k).board) END,
           CASE WHEN ok THEN coalesce((a).ptt_id, (k).ptt_id) END,
           CASE WHEN ok THEN coalesce((a).title, (a).index_title, (k).title) END,
           CASE WHEN ok THEN coalesce((a).posted_ts, (k).posted_ts) END,
           CASE WHEN ok THEN coalesce((a).net_push, (k).net_push) END,
           ok
      FROM x
     ORDER BY created_at DESC
$$;
