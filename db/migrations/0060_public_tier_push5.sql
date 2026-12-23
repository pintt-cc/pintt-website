-- 0060：公開門檻再放寬（2026-12-20 站長決定）：爆文 或 淨推文 > 5 的文章公開（原本 > 10）。其餘規則同 0058。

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
       regexp_replace(a.latest_body, '⟦ip:\d+⟧', '(隱藏)', 'g') AS body,
       a.hot_at IS NOT NULL AS hot
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE (a.hot_at IS NOT NULL OR a.net_push > 5)
   AND NOT a.public_hidden
   AND a.latest_body IS NOT NULL
   AND (a.backfill_at IS NULL OR a.ptt_deleted_at IS NULL OR a.ptt_delete_reason = 'expired')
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
                      AND lower(r.user_id) = lower(a.index_author));
