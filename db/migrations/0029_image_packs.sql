-- 0029：圖片冷備份（異地 WebDAV，例如 Koofr）改成「打包」，並支援只留在異地的圖片與按需還原。
--
-- - 圖片逐張加密後串成約 48 MB 一包上傳（ops.image_packs），避免雲端硬碟上有上百萬個小檔。
--   ops.offsite_images 記錄每張圖在哪一包、哪個位置；pack_id 為 NULL 的是舊的逐張上傳。
-- - 圖片從資料庫刪除後（撤下、不備份的看板），異地那筆標上 gone_at；7 天內重寫那一包把它拿掉。
-- - imager 把「已打包、超過 imager.local_keep_days 天」的圖從本機／R2 刪掉，archive.images.storage 改成 'offsite'。
-- - 有權限的會員要看備份圖時，若圖只在異地，排入 ops.image_restores；backup 服務取回後放進快取，閒置 7 天後清掉。

CREATE TABLE ops.image_packs (
    id         bigserial PRIMARY KEY,
    remote     text NOT NULL UNIQUE,           -- WebDAV 上的相對路徑（images/packs/…）
    bytes      bigint NOT NULL,
    records    integer NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE ops.offsite_images
    ADD COLUMN pack_id     bigint REFERENCES ops.image_packs (id),
    ADD COLUMN pack_offset bigint,
    ADD COLUMN pack_len    integer,
    ADD COLUMN gone_at     timestamptz,
    ADD CONSTRAINT offsite_pack_pos CHECK ((pack_id IS NULL) = (pack_offset IS NULL) AND (pack_id IS NULL) = (pack_len IS NULL));
CREATE INDEX offsite_images_pack ON ops.offsite_images (pack_id) WHERE pack_id IS NOT NULL;
CREATE INDEX offsite_images_gone ON ops.offsite_images (gone_at) WHERE gone_at IS NOT NULL;

CREATE TABLE ops.image_restores (
    storage_key  text PRIMARY KEY,
    requested_at timestamptz NOT NULL DEFAULT now(),
    done_at      timestamptz,
    error        text CHECK (char_length(error) <= 300),
    last_access  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX image_restores_pending ON ops.image_restores (requested_at) WHERE done_at IS NULL AND error IS NULL;

-- backup：打包、還原、清快取
GRANT SELECT, INSERT, DELETE ON ops.image_packs TO pintt_backup;
GRANT USAGE ON SEQUENCE ops.image_packs_id_seq TO pintt_backup;
GRANT UPDATE (pack_id, pack_offset, pack_len, gone_at) ON ops.offsite_images TO pintt_backup;
GRANT SELECT, UPDATE (done_at, error), DELETE ON ops.image_restores TO pintt_backup;

-- imager：要知道哪些圖已打包（才能從本機／R2 刪掉）
GRANT USAGE ON SCHEMA ops TO pintt_imager;
GRANT SELECT ON ops.offsite_images TO pintt_imager;

-- 會員：看備份圖（依權限，在 member-api 判斷）
CREATE VIEW mem.images WITH (security_barrier = true) AS
SELECT i.sha256, i.mime, i.storage, i.storage_key
  FROM archive.images i;
-- 某篇文章裡每個連結對應的備份圖（爆文高畫質版優先）
CREATE VIEW mem.article_images WITH (security_barrier = true) AS
SELECT DISTINCT ON (l.article_id, s.url) l.article_id, s.url, s.image_sha256 AS sha256
  FROM archive.article_links l
  JOIN archive.image_sources s ON s.url = l.url AND s.status = 'stored' AND s.image_sha256 IS NOT NULL
 ORDER BY l.article_id, s.url, (s.variant = 'hq') DESC;
GRANT SELECT ON mem.images, mem.article_images TO pintt_member;
GRANT USAGE ON SCHEMA ops TO pintt_member;
GRANT SELECT, INSERT, UPDATE (requested_at, error, last_access) ON ops.image_restores TO pintt_member;

-- 後台「儲存與備份」頁顯示打包與取回狀況
GRANT SELECT ON ops.image_packs, ops.image_restores TO pintt_admin;
