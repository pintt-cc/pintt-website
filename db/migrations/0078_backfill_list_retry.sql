-- 0078：補舊文讀列表頁時，判斷不出是不是最後一頁（空白、錯誤頁、版型變了、下一頁指回原頁）的重試紀錄
-- （審查第 4 輪 B，P2-18）。這種情況保留游標（next_page 不動），隔一段時間再試，不標成翻完。
ALTER TABLE archive.backfill_boards
    ADD COLUMN list_fails    integer NOT NULL DEFAULT 0,
    ADD COLUMN list_retry_at timestamptz;
