-- 0024：會員閱讀。會員依自己的權限（未滿 3 天、各種刪除原因、整個看板）看文章；
-- 應要求撤下／清除的文章、遮蔽的作者與推文，會員一樣看不到。權限判斷在 member-api（依 members.accounts 的 perm_*）。

CREATE SCHEMA mem;
REVOKE ALL ON SCHEMA mem FROM PUBLIC;

-- category：alive_new（還在 PTT、未定案）、alive_old（還在 PTT、已定案）、
--           del_expired／del_self／del_mod／del_unknown（PTT 上已刪除，依原因）
CREATE VIEW mem.articles WITH (security_barrier = true) AS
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

CREATE VIEW mem.pushes WITH (security_barrier = true) AS
SELECT p.article_id,
       p.ord,
       btrim(p.tag) AS tag,
       CASE WHEN p.masked_at IS NULL THEN p.user_id END AS user_id,
       CASE WHEN p.masked_at IS NULL THEN p.content END AS content,
       p.time_text,
       p.masked_at IS NOT NULL AS masked
  FROM archive.pushes p
  JOIN archive.articles x ON x.id = p.article_id
 WHERE p.last_seen_at >= x.last_fetched_at
   AND x.state IN ('watching', 'public', 'deleted');

-- 所有看板（含沒有爆文的）：給「所有看板」頁，不需登入，只有板名與近 30 天公開爆文數
CREATE VIEW mem.boards AS
SELECT b.name,
       coalesce(b.title, b.name) AS title,
       (SELECT count(*) FROM archive.articles a
         WHERE a.board_id = b.id AND a.hot_at IS NOT NULL AND NOT a.public_hidden
           AND a.state IN ('watching', 'public') AND a.posted_ts > now() - interval '30 days') AS hot_30d
  FROM archive.boards b
 WHERE b.enabled;

GRANT USAGE ON SCHEMA mem TO pintt_member;
GRANT SELECT ON mem.articles, mem.pushes, mem.boards TO pintt_member;
