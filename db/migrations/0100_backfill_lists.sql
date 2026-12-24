-- 0100：補舊文改為六階段，大板的列表只翻一次
--
-- 第 1 階段：小板全收（不變）。大板的列表頁讀回來後整頁存進 backfill_lists，不直接排入文章；
-- 再依推文數分四級取出來排：第 2 階段 50 以上、第 3 階段 30～49、第 4 階段 10～29、第 5 階段其餘。
-- 第 6 階段：買賣、徵求類看板（設定 backfill.last_boards），前面都做完才翻。
--
-- entries：這一頁的文章（代碼、標題、作者、推文數、來源），JSON 以 zlib 壓縮。
-- rank   ：這一頁還沒排入的最高一級（2～5）；四級都排完就刪掉這一列。9 = 內容讀不出來，留著人工看。
CREATE TABLE archive.backfill_lists (
    board_id  smallint NOT NULL REFERENCES archive.boards (id) ON DELETE CASCADE,
    n         integer NOT NULL CHECK (n >= 0),      -- pttweb 的列表頁碼（0 = 最新一頁）
    rank      smallint NOT NULL CHECK (rank IN (2, 3, 4, 5, 9)),
    listed_at timestamptz NOT NULL DEFAULT now(),
    entries   bytea NOT NULL,
    PRIMARY KEY (board_id, n)
);
CREATE INDEX backfill_lists_next ON archive.backfill_lists (rank, listed_at, board_id, n);
GRANT SELECT, INSERT, UPDATE, DELETE ON archive.backfill_lists TO pintt_crawler;

-- list_done_at：大板的列表翻到最舊了（done_at 要等存下來的文章也全部排完）
-- tier_found／tier_queued：各級（50 以上、30～49、10～29、其餘）在列表上找到、已取出排入的篇數
ALTER TABLE archive.backfill_boards
    ADD COLUMN list_done_at timestamptz,
    ADD COLUMN tier_found   integer[] NOT NULL DEFAULT '{0,0,0,0}' CHECK (cardinality(tier_found) = 4),
    ADD COLUMN tier_queued  integer[] NOT NULL DEFAULT '{0,0,0,0}' CHECK (cardinality(tier_queued) = 4);
