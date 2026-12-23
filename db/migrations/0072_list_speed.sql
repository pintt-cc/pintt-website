-- 0072：列表頁變快（話題頁、月份頁原本約 1 秒；Google 依回應時間決定要爬多少）
-- 一、卡片上每張圖的長寬比與本站縮圖：一個 view 一次查出（原本 pub.image_sizes、pub.image_thumbs 各自再繞一次 pub.images）
CREATE VIEW pub.image_cards WITH (security_barrier = true) AS
SELECT i.article_id, i.url, coalesce(i.direct_url, i.url) AS shown_url, i.first_seen_at,
       CASE WHEN im.width > 0 AND im.height > 0 THEN round(im.width::numeric / im.height, 3)::float8 ELSE 0 END AS ratio,
       t.sha256 AS thumb_sha
  FROM pub.images i
  LEFT JOIN archive.image_sources s ON s.url = i.url AND s.variant = 'std' AND s.status = 'stored'
  LEFT JOIN archive.images im ON im.sha256 = s.image_sha256
  LEFT JOIN archive.image_thumbs t ON t.sha256 = s.image_sha256;
GRANT SELECT ON pub.image_cards TO pintt_public;

-- 二、卡片上的前幾則推文：依樓層取前 6 則，不用把整篇幾千則推文讀出來排序
CREATE INDEX pushes_article_ord ON archive.pushes (article_id, ord);
