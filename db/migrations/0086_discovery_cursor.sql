-- 每個索引各自記住已掃到的範圍與未完成頁，重啟時接續。
CREATE TABLE archive.discovery_cursor (
    source text PRIMARY KEY,
    covered_until timestamptz NOT NULL,
    scan_started_at timestamptz NOT NULL,
    next_path text
);
GRANT SELECT, INSERT, UPDATE ON archive.discovery_cursor TO pintt_crawler;
