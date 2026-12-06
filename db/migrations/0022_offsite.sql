-- 0022：異地備份（WebDAV，例如 Koofr）
-- - 資料庫備份完成後，加密的分段另外複製一份到 WebDAV；ops.backups 記錄異地那份的狀態
-- - 備份圖片逐張加密上傳；ops.offsite_images 記錄哪些已上傳，圖片被刪除時異地那份也跟著刪
-- - 後台可要求「測試連線」（ops.status 的 offsite）

ALTER TABLE ops.backups
    ADD COLUMN offsite_at         timestamptz,   -- 已複製到異地
    ADD COLUMN offsite_deleted_at timestamptz,   -- 異地那份超過保留數量被刪除
    ADD COLUMN offsite_error      text CHECK (char_length(offsite_error) <= 1000);

CREATE TABLE ops.offsite_images (
    storage_key text PRIMARY KEY,                -- archive.images.storage_key
    remote      text NOT NULL,                   -- 異地上的檔名（加密過的雜湊，不透露原圖雜湊）
    bytes       integer NOT NULL,                -- 加密後大小
    uploaded_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO ops.status (component) VALUES ('offsite');

GRANT SELECT, INSERT, DELETE ON ops.offsite_images TO pintt_backup;
GRANT SELECT ON ops.offsite_images TO pintt_admin;

-- 備份服務多了一條背景工作（異地圖片同步），另留空間給還原時的 docker compose run
ALTER ROLE pintt_backup CONNECTION LIMIT 6;
