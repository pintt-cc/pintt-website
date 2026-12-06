-- 0010：公開站
-- - 看板顯示名稱、推／噓／→ 數量、每個快照的淨推文數（熱度曲線）
-- - 公開視圖改版：多回傳統計欄位；另有「預覽」欄位（published = false 的爆文只在網站設定開啟預覽時顯示）
-- - 圖片只給原圖網址；熱度曲線、看板清單
-- - 文章瀏覽紀錄（自保與防止濫用，保留天數由網站設定決定）

-- ---------- 看板 ----------
ALTER TABLE archive.boards ADD COLUMN title text CHECK (char_length(title) <= 32);
UPDATE archive.boards SET title = CASE name WHEN 'Gossiping' THEN '八卦' WHEN 'Stock' THEN '股票' WHEN 'C_Chat' THEN '希洽' END;
GRANT UPDATE (title) ON archive.boards TO pintt_admin;

-- ---------- 推噓數量（爬蟲每次擷取時更新） ----------
ALTER TABLE archive.articles
    ADD COLUMN push_up    integer NOT NULL DEFAULT 0,
    ADD COLUMN push_down  integer NOT NULL DEFAULT 0,
    ADD COLUMN push_arrow integer NOT NULL DEFAULT 0;
UPDATE archive.articles a
   SET push_up = s.up, push_down = s.down, push_arrow = s.arrow
  FROM (SELECT p.article_id,
               count(*) FILTER (WHERE btrim(p.tag) = '推')::int AS up,
               count(*) FILTER (WHERE btrim(p.tag) = '噓')::int AS down,
               count(*) FILTER (WHERE btrim(p.tag) NOT IN ('推', '噓'))::int AS arrow
          FROM archive.pushes p JOIN archive.articles x ON x.id = p.article_id
         WHERE p.last_seen_at >= coalesce(x.last_fetched_at, p.last_seen_at)
         GROUP BY p.article_id) s
 WHERE s.article_id = a.id;
GRANT UPDATE (push_up, push_down, push_arrow) ON archive.articles TO pintt_crawler;

-- ---------- 每個快照的淨推文數 ----------
ALTER TABLE archive.snapshots ADD COLUMN net_push integer;
UPDATE archive.snapshots s
   SET net_push = coalesce((SELECT sum(CASE btrim(p.tag) WHEN '推' THEN 1 WHEN '噓' THEN -1 ELSE 0 END)
                              FROM archive.pushes p
                             WHERE p.article_id = s.article_id AND p.first_seen_at <= s.taken_at
                               AND p.last_seen_at >= s.taken_at), 0);

-- ---------- 公開視圖 ----------
DROP VIEW pub.pushes;
DROP VIEW pub.articles;

-- 爆過、未被後台撤下、未清除。published = 已過公開等待期（觀察中的爆文只有開啟預覽時才會被 API 使用，
-- 而且觀察期內在 PTT 被刪的不列入）。IP 一律以「(隱藏)」取代。
CREATE VIEW pub.articles WITH (security_barrier = true) AS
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
   AND (a.state = 'public' OR (a.state = 'watching' AND a.ptt_deleted_at IS NULL));

-- 只列最後一次抓到時還在的推文；被遮蔽的推文保留位置，ID 與內容不出現
CREATE VIEW pub.pushes WITH (security_barrier = true) AS
SELECT p.article_id,
       p.ord,
       btrim(p.tag) AS tag,
       CASE WHEN p.masked_at IS NULL THEN p.user_id END AS user_id,
       CASE WHEN p.masked_at IS NULL THEN p.content END AS content,
       p.time_text,
       p.masked_at IS NOT NULL AS masked
  FROM archive.pushes p
  JOIN pub.articles a ON a.id = p.article_id
  JOIN archive.articles x ON x.id = p.article_id
 WHERE p.last_seen_at >= x.last_fetched_at;

-- 圖片：只有原圖網址（確認是圖片的才列），依出現順序
CREATE VIEW pub.images WITH (security_barrier = true) AS
SELECT l.article_id, l.url, l.first_seen_at
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
 WHERE EXISTS (SELECT 1 FROM archive.image_sources s WHERE s.url = l.url AND s.variant = 'std' AND s.status = 'stored');

-- 熱度曲線：每個快照的淨推文數
CREATE VIEW pub.heat WITH (security_barrier = true) AS
SELECT s.article_id, s.taken_at, s.net_push
  FROM archive.snapshots s
  JOIN pub.articles a ON a.id = s.article_id
 WHERE s.net_push IS NOT NULL;

CREATE VIEW pub.boards AS
SELECT name, coalesce(title, name) AS title FROM archive.boards WHERE enabled;

GRANT SELECT ON pub.articles, pub.pushes, pub.images, pub.heat, pub.boards TO pintt_public;

-- ---------- 文章瀏覽紀錄 ----------
-- 用途僅限自保與防止濫用。IP 加密存放，另存帶金鑰的雜湊供比對；過期由 notifier 刪除。
CREATE TABLE ops.pageviews (
    at         timestamptz NOT NULL DEFAULT now(),
    article_id bigint NOT NULL,
    ip_hash    bytea,
    ip_enc     bytea,
    user_agent text CHECK (char_length(user_agent) <= 300),
    member_id  bigint
);
CREATE INDEX pageviews_at ON ops.pageviews (at);
CREATE INDEX pageviews_article ON ops.pageviews (article_id, at DESC);
CREATE INDEX pageviews_ip ON ops.pageviews (ip_hash, at DESC);

GRANT USAGE ON SCHEMA ops TO pintt_public;
GRANT INSERT ON ops.pageviews TO pintt_public;
GRANT SELECT ON ops.pageviews TO pintt_admin;
GRANT SELECT, DELETE ON ops.pageviews TO pintt_notifier;
