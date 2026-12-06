-- 0003：規格第二版
-- - 新複查時程（第 1 天每小時、第 2／3 天、第 7／14／21／28 天）
-- - 爆文：淨推文數 ≥ 100 才進公開層（爆過一次就一直公開，後台可手動關閉）
-- - 推文記錄最後一次看到的時間；推文遮蔽
-- - IP 一律不公開：拿掉看板的 show_ip 開關
-- - 爬蟲的 UPDATE 權限縮到欄位層級（碰不到後台用的欄位）

-- ---------- 文章 ----------
ALTER TABLE archive.articles
    ADD COLUMN last_fetched_at timestamptz,          -- 最後一次成功抓到內容（不含 404）
    ADD COLUMN net_push        integer NOT NULL DEFAULT 0,
    ADD COLUMN hot_at          timestamptz,           -- 第一次達到爆的時間（之後不再清除）
    ADD COLUMN public_hidden   boolean NOT NULL DEFAULT false;  -- 後台手動從公開層撤下

UPDATE archive.articles SET last_fetched_at = last_checked_at WHERE captured_at IS NOT NULL AND miss_count = 0;

-- 依新時程重算下一次複查：第一個晚於現在的時間點（不補跑錯過的）
UPDATE archive.articles a
   SET next_check_at = (
        SELECT min(a.first_seen_at + o)
          FROM (SELECT make_interval(hours => h) AS o FROM generate_series(1, 24) AS h
                UNION ALL
                SELECT unnest('{48 hours,72 hours,7 days,14 days,21 days,28 days}'::interval[])) s
         WHERE a.first_seen_at + o > now())
 WHERE state IN ('watching', 'public') AND captured_at IS NOT NULL AND next_check_at IS NOT NULL
   AND miss_count = 0;

-- ---------- 推文 ----------
ALTER TABLE archive.pushes
    ADD COLUMN last_seen_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN masked_at    timestamptz,   -- 應要求遮蔽（套用到所有快照）
    ADD COLUMN mask_note    text;
UPDATE archive.pushes p SET last_seen_at = COALESCE(a.last_fetched_at, p.first_seen_at)
  FROM archive.articles a WHERE a.id = p.article_id;

-- 用現有推文回填淨推文數與爆文時間
UPDATE archive.articles a
   SET net_push = s.net,
       hot_at = CASE WHEN s.net >= 100 THEN now() END
  FROM (SELECT article_id,
               sum(CASE btrim(tag) WHEN '推' THEN 1 WHEN '噓' THEN -1 ELSE 0 END)::int AS net
          FROM archive.pushes GROUP BY article_id) s
 WHERE s.article_id = a.id;

-- ---------- 爬蟲權限：改成欄位層級 ----------
REVOKE UPDATE ON archive.articles FROM pintt_crawler;
GRANT UPDATE (author, title, posted_at_text, captured_at, checks_done, state, published_at,
              next_check_at, last_checked_at, last_fetched_at, miss_count, ptt_deleted_at,
              latest_seq, latest_body, latest_sha256, ip_enc, net_push, hot_at)
    ON archive.articles TO pintt_crawler;
GRANT UPDATE (last_seen_at) ON archive.pushes TO pintt_crawler;

-- ---------- 公開層（Google 可收錄）：已公開 + 爆過 + 未被後台撤下 ----------
DROP VIEW pub.pushes;
DROP VIEW pub.articles;
ALTER TABLE archive.boards DROP COLUMN show_ip;

CREATE VIEW pub.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       a.ptt_id,
       'https://www.ptt.cc/bbs/' || b.name || '/' || a.ptt_id || '.html' AS source_url,
       a.author,
       a.title,
       a.posted_ts,
       a.published_at,
       a.hot_at,
       a.net_push,
       a.ptt_deleted_at IS NOT NULL AS deleted_on_ptt,
       regexp_replace(a.latest_body, '⟦ip:\d+⟧', '(隱藏)', 'g') AS body
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE a.state = 'public' AND a.hot_at IS NOT NULL AND NOT a.public_hidden;

-- 只列最後一次抓到時還在的推文；被遮蔽的推文保留位置，但 ID 與內容不出現
CREATE VIEW pub.pushes WITH (security_barrier = true) AS
SELECT p.article_id,
       p.ord,
       p.tag,
       CASE WHEN p.masked_at IS NULL THEN p.user_id END AS user_id,
       CASE WHEN p.masked_at IS NULL THEN p.content END AS content,
       p.time_text,
       p.masked_at IS NOT NULL AS masked
  FROM archive.pushes p
  JOIN archive.articles a ON a.id = p.article_id
 WHERE a.state = 'public' AND a.hot_at IS NOT NULL AND NOT a.public_hidden
   AND p.last_seen_at >= a.last_fetched_at;

GRANT SELECT ON pub.articles, pub.pushes TO pintt_public;
