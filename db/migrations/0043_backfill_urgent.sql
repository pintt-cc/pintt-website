-- 0043：補舊文分兩類——快過期的先抓（急件），其他之後慢慢抓
--
-- PTT 的過期規則：看板文章超過上限時，從最舊、沒有標記（M）的文章開始刪；有標記的保留。
-- 所以每個看板有一條「過期前緣」：前緣之前只剩有標記的文章，之後是連續完整的。
-- - 前緣：二分搜尋「第一個有未標記文章的列表頁」，記下那頁最舊的未標記文章時間（frontier_ts）。
-- - 速度：每天回頭看一次前緣頁，前緣時間往後推了多少（天／天）。沒在動 = 這個看板沒有在過期。
-- - 預計過期：now + (發文時間 − frontier_ts) ÷ 速度。backfill.urgent_days 天內會過期的未標記文章是急件，
--   從前緣往新的方向讀列表、全部排入（不限推文數），依預計過期時間先抓。
-- - 其他（設定的看板往回翻、只挑推文數夠的）照舊，排在急件之後。

ALTER TABLE archive.articles
    ADD COLUMN index_nrec   smallint,      -- 排入補檔時列表上的推文數
    ADD COLUMN backfill_due timestamptz;   -- 急件：預計過期時間（NULL = 不急）
GRANT UPDATE (backfill_due) ON archive.articles TO pintt_crawler;
GRANT SELECT (index_nrec, backfill_due) ON archive.articles TO pintt_admin;

DROP INDEX archive.articles_backfill_pending;
CREATE INDEX articles_backfill_pending ON archive.articles (backfill_due ASC NULLS LAST, index_nrec DESC NULLS LAST, posted_ts DESC)
    WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching';

ALTER TABLE archive.backfill_boards
    ADD COLUMN daily_posts         real,           -- 最近 7 天每天新文章數（我們自己的資料）
    ADD COLUMN total_pages         integer,        -- 找前緣時的列表總頁數
    ADD COLUMN fr_lo               integer,        -- 二分搜尋：這頁（含）以前都沒有未標記文章
    ADD COLUMN fr_hi               integer,        -- 二分搜尋：這頁有未標記文章
    ADD COLUMN fr_hi_ts            timestamptz,    -- fr_hi 那頁最舊的未標記文章時間
    ADD COLUMN frontier_page       integer,
    ADD COLUMN frontier_ts         timestamptz,
    ADD COLUMN frontier_at         timestamptz,    -- 上次確認前緣的時間
    ADD COLUMN frontier_speed      real,           -- 前緣推進速度（天／天）；NULL = 還沒量到（先當 1）
    ADD COLUMN expiring            boolean,        -- NULL = 還不知道；false = 前緣沒在動
    ADD COLUMN urgent_page         integer,        -- 急件：下一頁要讀的列表頁（往新的方向）
    ADD COLUMN urgent_last_ts      timestamptz,    -- 急件：已讀到的最新文章時間
    ADD COLUMN urgent_queued       integer NOT NULL DEFAULT 0,
    ADD COLUMN urgent_done_at      timestamptz;    -- 已讀到「urgent_days 天後才過期」的位置

CREATE INDEX backfill_boards_frontier ON archive.backfill_boards (frontier_at NULLS FIRST);

-- 看板普查：PTT 分類目錄裡每個看板的列表總頁數（每板讀一次最新一頁），用來估計還有多少舊文可補
CREATE TABLE archive.board_census (
    name       text PRIMARY KEY,
    pages      integer,                 -- NULL = 看板不存在或打不開
    newest_ts  timestamptz,             -- 最新一頁最新的文章時間
    checked_at timestamptz NOT NULL DEFAULT now()
);
GRANT SELECT, INSERT, UPDATE ON archive.board_census TO pintt_crawler;
GRANT SELECT ON archive.board_census TO pintt_admin;
