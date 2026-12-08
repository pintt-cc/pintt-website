-- 0028：加入更多圖床（2026-12 盤點文章與推文裡實際出現的圖片連結）。
-- 新聞網站的圖（自由、ETtoday、中時…）刻意不加：那是媒體自己的照片，不適合轉存。

INSERT INTO archive.image_hosts (host, note) VALUES
    ('iili.io', 'freeimage.host'),
    ('meee.com.tw', '不帶 i. 的網址'),
    ('r2.uploads.tw', 'uploads.tw'),
    ('files.catbox.moe', 'catbox'),
    ('i.vgy.me', 'vgy.me'),
    ('cdn.imgchest.com', 'imgchest'),
    ('upload.cc', NULL),
    ('img.verb.tw', 'verb.tw 的另一種網址'),
    ('i.redd.it', 'Reddit 圖片'),
    ('puu.sh', NULL)
ON CONFLICT (host) DO NOTHING;

-- 既有文章裡這些圖床的連結也排入抓取（之後的新連結由 imager 自動排入）
INSERT INTO archive.image_sources (url, host)
SELECT DISTINCT l.url, h.host
  FROM archive.article_links l
  JOIN archive.image_hosts h
    ON h.enabled
   AND h.host = lower(substring(l.url FROM '^https?://([^/:?#@\\]+)(?::\d+)?(?:[/?#]|$)'))
 WHERE h.host IN ('iili.io', 'meee.com.tw', 'r2.uploads.tw', 'files.catbox.moe', 'i.vgy.me',
                  'cdn.imgchest.com', 'upload.cc', 'img.verb.tw', 'i.redd.it', 'puu.sh')
ON CONFLICT (url, variant) DO NOTHING;
