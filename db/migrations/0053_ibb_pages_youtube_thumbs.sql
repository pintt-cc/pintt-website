-- 0053：ibb.co 分享頁、YouTube 影片預覽圖
--
-- ibb.co/AbC123 是「一張圖一個網頁」：imager 抓網頁讀 og:image，才知道真正的圖片網址（i.ibb.co 上）。
-- 記在 direct_url，網站用它直接顯示原圖（公開頁面仍只連原圖床）。
ALTER TABLE archive.image_sources
  ADD COLUMN direct_url text CHECK (direct_url IS NULL OR (direct_url ~ '^https://' AND length(direct_url) <= 2000));

-- 白名單：ibb.co 分享頁；YouTube 影片連結（備份預覽圖，網站用預覽圖當卡片封面）與 YouTube 的圖床
INSERT INTO archive.image_hosts (host, note) VALUES
  ('ibb.co', 'ibb.co 分享頁：讀 og:image 取得 i.ibb.co 上的圖'),
  ('youtu.be', 'YouTube 影片：備份預覽圖'),
  ('youtube.com', 'YouTube 影片：備份預覽圖'),
  ('www.youtube.com', 'YouTube 影片：備份預覽圖'),
  ('m.youtube.com', 'YouTube 影片：備份預覽圖'),
  ('i.ytimg.com', 'YouTube 預覽圖的圖床')
ON CONFLICT (host) DO NOTHING;

-- 圖片清單多一欄 direct_url（CREATE OR REPLACE VIEW 只能把新欄位加在最後）
CREATE OR REPLACE VIEW mem.image_urls WITH (security_barrier = true) AS
SELECT l.article_id, l.url, l.first_seen_at,
       (SELECT s.direct_url FROM archive.image_sources s WHERE s.url = l.url AND s.direct_url IS NOT NULL LIMIT 1) AS direct_url
  FROM archive.article_links l
 WHERE EXISTS (SELECT 1 FROM archive.image_sources s
                WHERE s.url = l.url AND s.variant = 'std' AND s.status = 'stored')
    OR EXISTS (SELECT 1 FROM archive.image_hosts h
                WHERE h.enabled AND h.host = lower(substring(l.url FROM '^https?://([^/:?#@\\]+)(?::\d+)?(?:[/?#]|$)')));

CREATE OR REPLACE VIEW pub.images WITH (security_barrier = true) AS
SELECT l.article_id, l.url, l.first_seen_at,
       (SELECT s.direct_url FROM archive.image_sources s WHERE s.url = l.url AND s.direct_url IS NOT NULL LIMIT 1) AS direct_url
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
 WHERE EXISTS (SELECT 1 FROM archive.image_sources s WHERE s.url = l.url AND s.variant = 'std' AND s.status = 'stored')
    OR EXISTS (SELECT 1 FROM archive.image_hosts h
                WHERE h.enabled AND h.host = lower(substring(l.url FROM '^https?://([^/:?#@\\]+)(?::\d+)?(?:[/?#]|$)')));
