-- 0048：舊文索引先暫存在伺服器，累積夠了才寫成一個索引段
-- 原本每批搬移都替每個「看板＋月份」各寫一段索引（補檔一批常跨幾百個看板月份 → 幾百個小檔、十幾分鐘）。
-- 改成：搬移時索引項目先放這裡；同一看板月份累積 5,000 篇、或最舊的一筆放了 7 天，才寫成一段上傳。
-- 讀取時合併這裡與冷儲存上的索引段。這張表最多約一週的量（幾十 MB），伺服器大小維持固定。
CREATE TABLE ops.archive_pending (
    board      text NOT NULL,
    month      date NOT NULL,
    ptt_id     text NOT NULL,
    entry      jsonb NOT NULL,          -- 和索引段裡的一項相同（id、代碼、標題、作者、時間、推文數、分類、包名、位置）
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (board, ptt_id)
);
CREATE INDEX archive_pending_month ON ops.archive_pending (board, month);
GRANT SELECT, INSERT, UPDATE, DELETE ON ops.archive_pending TO pintt_backup;
GRANT SELECT ON ops.archive_pending TO pintt_admin;

-- 有舊文的看板月份（索引段 ∪ 暫存）：會員服務判斷「這個看板／月份有沒有舊文」用
CREATE VIEW ops.archive_months AS
SELECT DISTINCT board, month FROM ops.archive_segments
UNION
SELECT DISTINCT board, month FROM ops.archive_pending;
GRANT SELECT ON ops.archive_months TO pintt_member, pintt_admin, pintt_backup;
