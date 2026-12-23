-- 0076：冷儲存重寫與圖片搬移的失敗紀錄（審查第 4 輪 A）
--
-- - ops.image_packs.compact_failed_at：某一包沒辦法安全重寫（下載回來的長度或筆數不對、少了該留的圖）時記下來，
--   隔幾小時再試，不擋住其他包與新圖打包。
-- - ops.offsite_trash：重寫後資料庫不再指到的舊檔。和換新包同一個交易寫入，提交後才刪檔；
--   刪除失敗（或剛提交就中斷）留著紀錄，之後一直重試到刪掉為止——舊檔裡還有該刪的文章與圖片。
-- - ops.image_move_fails：圖片在本機與物件儲存之間搬移時，來源暫時讀不到的紀錄（次數、下次重試時間）。
--   只有確定不存在的才標成遺失；暫時失敗的過一段時間再試，不再永久跳過。

ALTER TABLE ops.image_packs
    ADD COLUMN compact_failed_at timestamptz,
    ADD COLUMN compact_error     text CHECK (char_length(compact_error) <= 300);
GRANT UPDATE (compact_failed_at, compact_error) ON ops.image_packs TO pintt_backup;

CREATE TABLE ops.offsite_trash (
    remote     text PRIMARY KEY,
    queued_at  timestamptz NOT NULL DEFAULT now(),
    attempts   integer NOT NULL DEFAULT 0,
    last_error text CHECK (char_length(last_error) <= 300),
    next_try   timestamptz NOT NULL DEFAULT now()
);
GRANT SELECT, INSERT, UPDATE (attempts, last_error, next_try), DELETE ON ops.offsite_trash TO pintt_backup;
GRANT SELECT ON ops.offsite_trash TO pintt_admin;

CREATE TABLE ops.image_move_fails (
    sha256     bytea PRIMARY KEY,
    fails      integer NOT NULL DEFAULT 1,
    last_error text CHECK (char_length(last_error) <= 300),
    failed_at  timestamptz NOT NULL DEFAULT now(),
    next_try   timestamptz NOT NULL
);
GRANT SELECT, INSERT, UPDATE (fails, last_error, failed_at, next_try), DELETE ON ops.image_move_fails TO pintt_imager;
GRANT SELECT ON ops.image_move_fails TO pintt_admin;
