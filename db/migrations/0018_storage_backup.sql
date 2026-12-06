-- 0018：儲存位置與資料庫備份
-- - ops.status：各元件回報的狀態（R2 連線測試、備份），後台可要求「立即重新測試／立即備份」
-- - ops.backups：資料庫備份紀錄（備份檔本身在本機 volume 或 R2，加密、分段）
-- - pintt_backup：只讀全部資料的角色（pg_dump 用；BYPASSRLS 才讀得到開了 RLS 的表）

CREATE TABLE ops.status (
    component    text PRIMARY KEY CHECK (component ~ '^[a-z0-9_]{1,40}$'),
    ok           boolean,
    detail       jsonb NOT NULL DEFAULT '{}',
    checked_at   timestamptz,
    requested_at timestamptz      -- 後台按「重新測試」或「立即備份」
);
INSERT INTO ops.status (component) VALUES ('r2'), ('backup');

CREATE TABLE ops.backups (
    id          bigserial PRIMARY KEY,
    name        text NOT NULL UNIQUE CHECK (name ~ '^pintt-[0-9]{8}-[0-9]{6}$'),
    target      text NOT NULL CHECK (target IN ('local', 'r2')),
    trigger     text NOT NULL CHECK (trigger IN ('schedule', 'manual')),
    started_at  timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    bytes       bigint,            -- 加密後大小
    parts       integer,
    sha256      bytea,             -- 解密後（pg_dump 輸出）的雜湊，還原時驗證
    error       text CHECK (char_length(error) <= 1000),
    deleted_at  timestamptz        -- 超過保留數量被刪除
);
CREATE INDEX backups_started ON ops.backups (started_at DESC);

-- 備份服務
-- 必須 INHERIT 才會繼承 pg_read_all_data 的權限
CREATE ROLE pintt_backup LOGIN PASSWORD :'backup_pw' INHERIT BYPASSRLS CONNECTION LIMIT 3;
GRANT CONNECT ON DATABASE pintt TO pintt_backup;
GRANT pg_read_all_data TO pintt_backup;
GRANT USAGE ON SCHEMA ops TO pintt_backup;
GRANT INSERT, UPDATE ON ops.backups TO pintt_backup;
GRANT USAGE ON SEQUENCE ops.backups_id_seq TO pintt_backup;
GRANT UPDATE (ok, detail, checked_at) ON ops.status TO pintt_backup;
GRANT INSERT ON ops.notifications TO pintt_backup;
GRANT USAGE ON SEQUENCE ops.notifications_id_seq TO pintt_backup;

-- 抓圖服務回報 R2 連線狀態
GRANT USAGE ON SCHEMA ops TO pintt_imager;
GRANT SELECT, UPDATE (ok, detail, checked_at) ON ops.status TO pintt_imager;

-- 後台：看狀態、要求重新測試／立即備份、看備份紀錄
GRANT SELECT, UPDATE (requested_at) ON ops.status TO pintt_admin;
GRANT SELECT ON ops.backups TO pintt_admin;
