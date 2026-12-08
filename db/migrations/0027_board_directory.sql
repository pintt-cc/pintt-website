-- 0027：看板目錄。爬蟲每週從 PTT 的分類看板（/cls/）讀一次所有看板的中文名稱與分類，
-- 讓還沒有中文名的看板（固定對照表沒列到的）也能顯示中文。
-- 優先順序：固定對照表（title_source = 'table'）> PTT 目錄（'ptt'）> 英文板名。

CREATE TABLE archive.board_directory (
    name        text PRIMARY KEY CHECK (name ~ '^[A-Za-z0-9_-]{1,32}$'),
    title       text CHECK (char_length(title) <= 40),     -- 中文簡稱（例如「股票」），抓不到就是 NULL
    class       text CHECK (char_length(class) <= 20),     -- PTT 的分類（例如「學術」）
    description text CHECK (char_length(description) <= 200),
    seen_at     timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE archive.boards ADD COLUMN title_source text CHECK (title_source IN ('table', 'ptt'));
UPDATE archive.boards SET title_source = 'table' WHERE title IS NOT NULL;

GRANT SELECT, INSERT, UPDATE ON archive.board_directory TO pintt_crawler;
GRANT UPDATE (title, title_source) ON archive.boards TO pintt_crawler;
GRANT SELECT ON archive.board_directory TO pintt_admin;
