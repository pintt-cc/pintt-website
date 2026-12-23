-- 0067：文章頁的圖片／影片不再只限白名單圖床（2026-12-21 站長同意）
-- - 白名單（archive.image_hosts）仍然決定「本站要不要備份」：伺服器只連白名單上的圖床
-- - 文章頁顯示：任何 https、網址以圖片或影片副檔名結尾的連結，都由讀者的瀏覽器直接載入原圖／原影片
--   （載入失敗就只留連結；不經過本站伺服器，所以不會讓伺服器去連任意網站）
-- - 已確定抓不到、不是圖片的網址不列
-- - 補上 webyore 圖床（i.webyore.com）到白名單

INSERT INTO archive.image_hosts (host, note) VALUES ('i.webyore.com', 'webyore 圖床')
ON CONFLICT (host) DO NOTHING;

CREATE VIEW pub.article_media WITH (security_barrier = true) AS
SELECT l.article_id, l.url,
       CASE WHEN l.url ~* '\.(mp4|webm|gifv)([?#]|$)' THEN 'video' ELSE 'image' END AS kind
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
 WHERE l.url ~* '^https://[^/?#@]+/[^?#]*\.(jpe?g|png|gif|webp|avif|mp4|webm|gifv)([?#]|$)'
   AND NOT EXISTS (SELECT 1 FROM archive.image_sources s
                    WHERE s.url = l.url AND s.variant = 'std'
                      AND s.status IN ('gone', 'not_image', 'unsupported', 'failed'));

GRANT SELECT ON pub.article_media TO pintt_public;
