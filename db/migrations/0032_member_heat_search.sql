-- 0032：會員看非公開文章時也顯示熱度曲線、快照次數與圖片（原本固定是 0／空的）。
-- member-api 先確認這篇看得到才會查這兩個 view，所以 view 本身不再過濾權限。
CREATE VIEW mem.heat WITH (security_barrier = true) AS
SELECT s.article_id, s.taken_at, s.net_push
  FROM archive.snapshots s
 WHERE s.net_push IS NOT NULL;

CREATE VIEW mem.image_urls WITH (security_barrier = true) AS
SELECT l.article_id, l.url, l.first_seen_at
  FROM archive.article_links l
 WHERE EXISTS (SELECT 1 FROM archive.image_sources s
                WHERE s.url = l.url AND s.variant = 'std' AND s.status = 'stored');

GRANT SELECT ON mem.heat, mem.image_urls TO pintt_member;
