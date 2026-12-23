-- 0039：補舊文（爬蟲往回翻看板列表，把開站前的文章補進來）
--
-- - archive.articles.backfill_at：補檔排入的時間；NULL = 一般（從發文起就在觀察）的文章。
--   補回的文章只擷取一次，之後直接定案、不再複查。連結預覽（文字）與縮網址照做；
--   文章圖片與連結預覽的縮圖不抓（imager 依 backfill_at 略過，所以要能讀這個欄位）。
-- - 公開站不顯示補回的文章（只有權限會員看得到）：pub.articles 多一個條件，其他 pub.* 都經過它。
-- - archive.backfill_boards：每個看板往回翻到第幾頁。頁碼從最舊 = 1 開始，舊文過期只會讓後面的頁往前移，
--   往回翻時頂多重讀幾篇（已存在的會略過），不會漏。

ALTER TABLE archive.articles
    ADD COLUMN backfill_at       timestamptz,
    ADD COLUMN backfill_retry_at timestamptz;

CREATE INDEX articles_backfill_pending ON archive.articles (posted_ts DESC)
    WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching';

CREATE INDEX articles_backfill_board ON archive.articles (board_id) WHERE backfill_at IS NOT NULL;

CREATE TABLE archive.backfill_boards (
    board_id   smallint PRIMARY KEY REFERENCES archive.boards (id),
    next_page  integer CHECK (next_page >= 0),   -- 下一頁要讀的列表頁碼；NULL = 還沒開始（從最新一頁開始）
    pages_read integer NOT NULL DEFAULT 0,
    queued     integer NOT NULL DEFAULT 0,        -- 排入補檔的文章數
    started_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    done_at    timestamptz                        -- 翻到第 1 頁
);
GRANT SELECT, INSERT, UPDATE ON archive.backfill_boards TO pintt_crawler;
GRANT SELECT ON archive.backfill_boards TO pintt_admin;
GRANT SELECT (backfill_at, backfill_retry_at) ON archive.articles TO pintt_admin;
GRANT SELECT (backfill_at) ON archive.articles TO pintt_imager;

-- 公開視圖：多排除補回的文章（欄位不變，相依視圖不受影響）
CREATE OR REPLACE VIEW pub.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       coalesce(b.title, b.name) AS board_title,
       a.ptt_id,
       'https://www.ptt.cc/bbs/' || b.name || '/' || a.ptt_id || '.html' AS source_url,
       coalesce(a.author, a.index_author) AS author,
       coalesce(a.title, a.index_title) AS title,
       a.posted_ts,
       a.published_at,
       a.hot_at,
       a.net_push,
       a.push_up,
       a.push_down,
       a.push_arrow,
       a.ptt_deleted_at IS NOT NULL AS deleted_on_ptt,
       a.last_fetched_at,
       a.state = 'public' AS published,
       regexp_replace(a.latest_body, '⟦ip:\d+⟧', '(隱藏)', 'g') AS body
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE a.hot_at IS NOT NULL AND NOT a.public_hidden
   AND a.backfill_at IS NULL
   AND (a.state = 'public' OR (a.state = 'watching' AND a.ptt_deleted_at IS NULL))
   AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                    WHERE r.article_id IS NULL AND r.hide_articles
                      AND lower(r.user_id) = lower(a.index_author));
