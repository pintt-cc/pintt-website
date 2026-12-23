-- 逐步補找既有卡片缺少的圖片，不重新排入正文預覽。
ALTER TABLE archive.link_previews ADD COLUMN thumbnail_checked_at timestamptz;
ALTER TABLE archive.link_previews ADD COLUMN thumbnail_attempts smallint NOT NULL DEFAULT 0;
CREATE INDEX link_previews_thumbnail_refresh ON archive.link_previews(discovered_at DESC, id)
WHERE status = 'ok' AND image IS NULL AND thumbnail_checked_at IS NULL AND thumbnail_attempts < 3;

CREATE INDEX link_previews_thumbnail_retry ON archive.link_previews(discovered_at DESC, id)
WHERE status = 'ok' AND image IS NULL AND thumbnail_checked_at IS NULL
  AND thumbnail_attempts > 0 AND thumbnail_attempts < 3;

-- 預覽服務只需要公開文章引用的缺圖卡片 ID，無需讀公開文章的內容。
CREATE VIEW archive.preview_public_missing WITH (security_barrier = true) AS
SELECT DISTINCT id FROM pub.link_previews WHERE NOT has_image AND image_url IS NULL;
GRANT SELECT ON archive.preview_public_missing TO pintt_imager;
