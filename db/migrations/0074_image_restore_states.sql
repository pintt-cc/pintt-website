-- 0074：備份圖片取回的狀態（審查 P1-04、P2-12）
-- - failed_at：取回失敗的時間。原本用 requested_at 判斷「失敗滿一小時再試」，但每次輪詢都會更新 requested_at，
--   而且失敗時 API 先回 404，重試的判斷根本走不到
-- - member-api 發現「已完成但快取檔不見了」時要能把 done_at 清掉重排（原本不能改 done_at，worker 又只挑未完成的，
--   結果一直回 202、永遠沒人去取）
ALTER TABLE ops.image_restores ADD COLUMN failed_at timestamptz;
UPDATE ops.image_restores SET failed_at = requested_at WHERE error IS NOT NULL;
GRANT SELECT (failed_at), UPDATE (done_at, failed_at) ON ops.image_restores TO pintt_member;
GRANT SELECT (failed_at), UPDATE (failed_at) ON ops.image_restores TO pintt_backup;
