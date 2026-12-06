-- 0004：圖片分兩種版本 + 儲存位置
-- - std：一般圖片，壓得狠（200KB 以上轉 WebP、長邊 2048）
-- - hq ：爆文的圖片，原始畫質，上限 5MB（文章爆了之後重新抓一次）
-- - images 記錄存在哪個儲存後端（storage）與鍵（storage_key），之後可以搬家

CREATE TYPE archive.image_variant AS ENUM ('std', 'hq');

ALTER TABLE archive.image_sources ADD COLUMN variant archive.image_variant NOT NULL DEFAULT 'std';
ALTER TABLE archive.image_sources DROP CONSTRAINT image_sources_pkey;
ALTER TABLE archive.image_sources ADD PRIMARY KEY (url, variant);

ALTER TABLE archive.images
    ADD COLUMN storage     text NOT NULL DEFAULT 'local',
    ADD COLUMN storage_key text,
    ADD COLUMN profile     text NOT NULL DEFAULT 'std_v2';
-- 既有的圖是舊規格（1MB 門檻），之後由抓圖服務在空檔重新壓縮
UPDATE archive.images
   SET profile = 'std_v1',
       storage_key = encode(substr(sha256, 1, 1), 'hex') || '/' || encode(substr(sha256, 2, 1), 'hex') || '/'
                     || encode(sha256, 'hex') || '.'
                     || CASE mime WHEN 'image/jpeg' THEN 'jpg' WHEN 'image/png' THEN 'png'
                                  WHEN 'image/gif' THEN 'gif' ELSE 'webp' END;
ALTER TABLE archive.images ALTER COLUMN storage_key SET NOT NULL;
CREATE INDEX images_profile ON archive.images (profile);

GRANT SELECT (hot_at) ON archive.articles TO pintt_imager;
-- 重新壓縮：換成新檔後刪掉沒人引用的舊圖紀錄、標記處理過的規格
GRANT DELETE ON archive.images TO pintt_imager;
GRANT UPDATE (profile) ON archive.images TO pintt_imager;
