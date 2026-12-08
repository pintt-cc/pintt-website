-- 0030：冷備份打包時，同一篇文章（和差不多時間的文章）的圖放在同一包；早期的包搬到 images/packs/<年>/<月>/。
--
-- - backup 服務要能從圖片找到它出現在哪篇文章、發文時間（只開需要的欄位）。
-- - article_links 依網址查文章需要索引（原本只有 (article_id, url)）。
-- - 搬移包之後要更新 ops.image_packs.remote。

GRANT SELECT (url, image_sha256) ON archive.image_sources TO pintt_backup;
GRANT SELECT (article_id, url) ON archive.article_links TO pintt_backup;
GRANT SELECT (id, posted_ts) ON archive.articles TO pintt_backup;
GRANT UPDATE (remote) ON ops.image_packs TO pintt_backup;

CREATE INDEX IF NOT EXISTS article_links_url ON archive.article_links (url);
