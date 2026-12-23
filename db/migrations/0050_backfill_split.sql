-- 0050：補舊文分兩個來源抓——pttweb 與 PTT 本站（PTT 只在爬蟲空閒時）
--
-- backfill_src（讀 pttweb 列表時決定）：
-- - 'pttweb'：列表上標「已刪文」或「已回收」，PTT 上已經沒有，只能從 pttweb 抓
-- - 'ptt'   ：推文多（pttweb 會截斷推文），要從 PTT 抓完整版；PTT 一直沒空、等太久才由 pttweb 先抓不完整的
-- - 'any'   ：兩邊都可以（PTT 從新的抓、pttweb 從舊的抓）
ALTER TABLE archive.articles ADD COLUMN backfill_src text CHECK (backfill_src IN ('ptt', 'pttweb', 'any'));
UPDATE archive.articles SET backfill_src = 'any'
 WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching';

CREATE INDEX articles_backfill_src ON archive.articles (backfill_src, posted_ts DESC)
 WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching';

GRANT UPDATE (backfill_src) ON archive.articles TO pintt_crawler;
GRANT SELECT (backfill_src) ON archive.articles TO pintt_admin;
