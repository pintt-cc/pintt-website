-- 0055：公開的圖片清單不列「已確定抓不到」的網址
--
-- pub.images 原本收「已備份」或「網址在已啟用的圖床上」的連結。圖床上的網址抓過、確定不是圖
-- （404、內容不是圖片、相簿、重試多次仍失敗）時仍列在裡面，首頁卡片就顯示成破圖。
-- 例：推文被 PTT 切成兩行，網址前半段（https://i.mopix.cc/eEau9W，少了 .jpg）被當成一個連結，抓了是 404。
-- 太大沒備份的（too_large）仍是圖，照樣列出；還沒抓的（pending）也照樣列出。

CREATE OR REPLACE VIEW pub.images WITH (security_barrier = true) AS
SELECT l.article_id, l.url, l.first_seen_at,
       (SELECT s.direct_url FROM archive.image_sources s WHERE s.url = l.url AND s.direct_url IS NOT NULL LIMIT 1) AS direct_url
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
 WHERE EXISTS (SELECT 1 FROM archive.image_sources s WHERE s.url = l.url AND s.variant = 'std' AND s.status = 'stored')
    OR (EXISTS (SELECT 1 FROM archive.image_hosts h
                 WHERE h.enabled AND h.host = lower(substring(l.url FROM '^https?://([^/:?#@\\]+)(?::\d+)?(?:[/?#]|$)')))
        AND NOT EXISTS (SELECT 1 FROM archive.image_sources s
                         WHERE s.url = l.url AND s.variant = 'std'
                           AND s.status IN ('gone', 'not_image', 'video', 'unsupported', 'failed')));
