-- 0070：pub.articles 多一欄 thread_key（討論串鍵，見 0069；用 archive.articles_thread 索引查同一串的文章）
-- 用原標題算（不是修復後的完整標題）：回文的標題截斷位置和原文不同

CREATE OR REPLACE VIEW pub.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       coalesce(b.title, b.name) AS board_title,
       a.ptt_id,
       'https://www.ptt.cc/bbs/' || b.name || '/' || a.ptt_id || '.html' AS source_url,
       coalesce(a.author, a.index_author) AS author,
       coalesce(a.title_full, a.title, a.index_title) AS title,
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
       a.hot_at IS NOT NULL AS hot,
       archive.thread_key(coalesce(a.title, a.index_title)) AS thread_key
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

