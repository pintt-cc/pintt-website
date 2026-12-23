-- 0051：舊文索引段也打包
-- 原本每個索引段是冷儲存上的一個檔案，放在「看板＋月份」各自的資料夾（archive/idx/<HMAC>/…seg）。
-- 補舊文一次跨幾千個看板月份，每個只有幾篇 → 幾千個資料夾、每個一個幾百 bytes 的檔案，長期會到幾十萬個。
-- 改成：每次寫索引，把這一輪所有看板月份的索引段合成一包 archive/idx/<年>/<月>/<時間>-<亂碼>.pack
-- （格式同文章包），這裡記每段在哪一包的哪個位置，讀的時候用 HTTP Range 只抓那一段。
-- seg_offset 為 NULL 的是舊格式（單獨一個檔案），backup 服務會自動重新打包、刪掉舊檔與資料夾。
ALTER TABLE ops.archive_segments
    ADD COLUMN seg_offset bigint,
    ADD COLUMN seg_len integer,
    ADD CONSTRAINT archive_segments_loc CHECK ((seg_offset IS NULL) = (seg_len IS NULL));
ALTER TABLE ops.archive_segments DROP CONSTRAINT archive_segments_remote_key;
CREATE INDEX archive_segments_remote ON ops.archive_segments (remote);

-- 索引包：沒有任何一段指到它時就從冷儲存刪掉
CREATE TABLE ops.archive_idx_packs (
    remote     text PRIMARY KEY,
    bytes      bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
GRANT SELECT, INSERT, DELETE ON ops.archive_idx_packs TO pintt_backup;
GRANT SELECT ON ops.archive_idx_packs TO pintt_admin;
