-- 0044：補舊文改成從 pttweb.cc 由新往舊抓（取代 0043 的「急件／過期前緣／普查」，那套太複雜）
--
-- - pttweb 的看板列表除了 PTT 目前還在的文章，也保留了它開始收錄（約 2017 年底）之後被 PTT 回收（過期）或刪除的文章。
--   各看板輪流，從最新一頁往舊的翻（pttweb 的頁碼 n 從最舊 = 25 起算，每頁 25 篇；backfill_boards.next_page 存 n）。
-- - 文章頁轉回 PTT 的 HTML 格式，交給原本的解析器（IP 遮蔽、推文之間的補充、簽名檔都照舊）。
-- - pttweb 的文章頁只放前後各約 40 則推文；被截斷的文章如果 PTT 上還在，改抓 PTT 的完整版；不在了就留部分推文，
--   pushes_partial = true（後台顯示）。
-- - 「已回收」= PTT 過期回收 → 已刪除：過期（會員權限 del_expired）；「已刪文」= 作者或板主刪除 → 已刪除：原因不明（del_unknown）。
-- - source：補回的文章是從哪裡抓的（'pttweb'／'ptt'），只在後台顯示。

-- 拿掉 0043 的急件、前緣、普查
DROP TABLE archive.board_census;
DROP INDEX archive.backfill_boards_frontier;
ALTER TABLE archive.backfill_boards
    DROP COLUMN daily_posts, DROP COLUMN total_pages, DROP COLUMN fr_lo, DROP COLUMN fr_hi, DROP COLUMN fr_hi_ts,
    DROP COLUMN frontier_page, DROP COLUMN frontier_ts, DROP COLUMN frontier_at, DROP COLUMN frontier_speed,
    DROP COLUMN expiring, DROP COLUMN urgent_page, DROP COLUMN urgent_last_ts, DROP COLUMN urgent_queued,
    DROP COLUMN urgent_done_at;
ALTER TABLE archive.articles DROP COLUMN backfill_due;   -- 連同用到它的 articles_backfill_pending 索引
CREATE INDEX articles_backfill_pending ON archive.articles (posted_ts DESC)
    WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching';

-- 只保留設定裡的看板的進度，並從頭開始（頁碼改成 pttweb 的 n）
DELETE FROM archive.backfill_boards;

ALTER TABLE archive.articles
    ADD COLUMN source         text CHECK (source IN ('ptt', 'pttweb')),   -- 補回的文章從哪裡抓的；NULL = 一般流程（PTT）
    ADD COLUMN pushes_partial boolean NOT NULL DEFAULT false;            -- 推文不完整（pttweb 截斷、PTT 上又已不在）
GRANT UPDATE (source, pushes_partial) ON archive.articles TO pintt_crawler;
GRANT SELECT (source, pushes_partial) ON archive.articles TO pintt_admin;
