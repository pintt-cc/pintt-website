-- 0059：公開站卡片的圖片長寬（本站備份過的圖才有），卡片依長寬比決定圖片放右側或下方、齊行排列的格子寬度
CREATE VIEW pub.image_sizes WITH (security_barrier = true) AS
SELECT i.article_id, i.url, im.width, im.height
  FROM pub.images i
  JOIN archive.image_sources s ON s.url = i.url AND s.variant = 'std' AND s.status = 'stored'
  JOIN archive.images im ON im.sha256 = s.image_sha256
 WHERE im.width > 0 AND im.height > 0;

GRANT SELECT ON pub.image_sizes TO pintt_public;
