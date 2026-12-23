-- 0068：連結預覽開放所有網站（2026-12-22 站長決定），但縮圖只存清單內網站的
-- - 清單（links.preview_hosts）內的網站：分享圖轉成小張 WebP 存在 image（同以前）
-- - 清單外的網站：只存分享圖的網址 image_url，由讀者的瀏覽器直接載入原圖；本站不下載、不備份那張圖

-- 先鎖 view 再改表（讀者是先 view 再表，反過來會死結）
LOCK TABLE pub.link_previews, mem.link_previews IN ACCESS EXCLUSIVE MODE;

ALTER TABLE archive.link_previews ADD COLUMN image_url text
    CHECK (image_url ~ '^https://' AND length(image_url) <= 1000);

CREATE OR REPLACE VIEW pub.link_previews WITH (security_barrier = true) AS
SELECT l.article_id, p.id, p.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at, p.image_url
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
  JOIN archive.link_previews p ON p.url = l.url
 WHERE p.status = 'ok'
UNION ALL
SELECT l.article_id, p.id, l.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at, p.image_url
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
  JOIN archive.short_links s ON s.url = l.url AND s.status = 'ok'
  JOIN archive.link_previews p ON p.url = s.final_url
 WHERE p.status = 'ok';

CREATE OR REPLACE VIEW mem.link_previews WITH (security_barrier = true) AS
SELECT l.article_id, p.id, p.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at, p.image_url
  FROM archive.article_links l
  JOIN archive.link_previews p ON p.url = l.url
 WHERE p.status = 'ok'
UNION ALL
SELECT l.article_id, p.id, l.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at, p.image_url
  FROM archive.article_links l
  JOIN archive.short_links s ON s.url = l.url AND s.status = 'ok'
  JOIN archive.link_previews p ON p.url = s.final_url
 WHERE p.status = 'ok';
