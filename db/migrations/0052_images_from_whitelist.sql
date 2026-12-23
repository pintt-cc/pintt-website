-- 0052：圖片網址在圖床白名單裡的，就算本站沒有備份也當成圖片顯示（直接載入原圖）
-- 原本只有本站備份過的圖才顯示，補舊文抓回的文章（刻意不備份圖片）一張圖都看不到。
-- 前端本來就先載入原圖、失效才用備份；沒有備份的，原圖失效就不顯示。
CREATE OR REPLACE VIEW mem.image_urls WITH (security_barrier = true) AS
SELECT l.article_id, l.url, l.first_seen_at
  FROM archive.article_links l
 WHERE EXISTS (SELECT 1 FROM archive.image_sources s
                WHERE s.url = l.url AND s.variant = 'std' AND s.status = 'stored')
    OR EXISTS (SELECT 1 FROM archive.image_hosts h
                WHERE h.enabled AND h.host = lower(substring(l.url FROM '^https?://([^/:?#@\\]+)(?::\d+)?(?:[/?#]|$)')));

CREATE OR REPLACE VIEW pub.images WITH (security_barrier = true) AS
SELECT l.article_id, l.url, l.first_seen_at
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
 WHERE EXISTS (SELECT 1 FROM archive.image_sources s WHERE s.url = l.url AND s.variant = 'std' AND s.status = 'stored')
    OR EXISTS (SELECT 1 FROM archive.image_hosts h
                WHERE h.enabled AND h.host = lower(substring(l.url FROM '^https?://([^/:?#@\\]+)(?::\d+)?(?:[/?#]|$)')));

-- 冷儲存的舊文：連結清單在封存紀錄裡，會員服務用這個判斷哪些是圖片
CREATE VIEW mem.image_hosts WITH (security_barrier = true) AS
SELECT host FROM archive.image_hosts WHERE enabled;
GRANT SELECT ON mem.image_hosts TO pintt_member;
