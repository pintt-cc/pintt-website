-- 0081：待刪清單的「已認領」狀態（第 4 輪複查 04k，P1-09）
--
-- 清理程序要刪一個檔之前，先把 claimed_at 寫進去並提交，之後才對冷儲存送出刪除。
-- 一旦認領，這個路徑就永遠不能再被搬移的提交拿去用（提交只接受 claimed_at IS NULL 的暫存包）：
-- 不管遠端刪除成功後資料庫那一步失敗、還是遠端其實刪了但回應逾時、或刪除要求晚一點才生效，都不會變成
-- 「檔案已經沒了，提交卻照樣刪掉伺服器上的文章」。認領之後清理失敗就留著重試，直到刪掉為止。
ALTER TABLE ops.offsite_trash ADD COLUMN claimed_at timestamptz;
GRANT UPDATE (claimed_at) ON ops.offsite_trash TO pintt_backup;
