-- pintt 資料庫結構 v1
-- archive：私有資料（只有擁有者與 pintt_crawler 能存取）
-- pub：公開視圖（pintt_public 只能讀這裡，讀不到 archive）

\set ON_ERROR_STOP on

REVOKE ALL ON DATABASE pintt FROM PUBLIC;
GRANT CONNECT ON DATABASE pintt TO pintt_crawler, pintt_public;
REVOKE ALL ON SCHEMA public FROM PUBLIC;

CREATE SCHEMA archive;
CREATE SCHEMA pub;

CREATE TYPE archive.article_state AS ENUM ('watching', 'public', 'deleted', 'taken_down', 'purged');

CREATE TABLE archive.boards (
    id           smallserial PRIMARY KEY,
    name         text NOT NULL UNIQUE CHECK (name ~ '^[A-Za-z0-9_-]{1,32}$'),
    enabled      boolean NOT NULL DEFAULT true,
    show_ip      boolean NOT NULL DEFAULT false,
    started_at   timestamptz NOT NULL DEFAULT now(),  -- 只備份這個時間之後的文章
    last_scan_at timestamptz
);

CREATE TABLE archive.articles (
    id              bigserial PRIMARY KEY,
    board_id        smallint NOT NULL REFERENCES archive.boards (id),
    ptt_id          text NOT NULL CHECK (ptt_id ~ '^M\.\d+\.A\.[0-9A-F]{3}$'),
    index_title     text NOT NULL,
    index_author    text NOT NULL,
    author          text,
    title           text,
    posted_at_text  text,
    posted_ts       timestamptz NOT NULL,
    first_seen_at   timestamptz NOT NULL DEFAULT now(),
    captured_at     timestamptz,
    state           archive.article_state NOT NULL DEFAULT 'watching',
    checks_done     smallint NOT NULL DEFAULT 0,
    miss_count      smallint NOT NULL DEFAULT 0,
    next_check_at   timestamptz,
    last_checked_at timestamptz,
    published_at    timestamptz,
    ptt_deleted_at  timestamptz,
    latest_seq      integer NOT NULL DEFAULT 0,
    latest_body     text,            -- 系統行 IP 已替換為 ⟦ip:N⟧
    latest_sha256   bytea,
    ip_enc          bytea,           -- 加密後的 IP 清單（應用層加密）
    UNIQUE (board_id, ptt_id)
);
CREATE INDEX articles_due ON archive.articles (next_check_at) WHERE next_check_at IS NOT NULL;
CREATE INDEX articles_board_posted ON archive.articles (board_id, posted_ts DESC);
CREATE INDEX articles_author ON archive.articles (index_author);

-- 舊版本：反向差異（從下一版還原回這一版），每 10 版一份完整快照
CREATE TABLE archive.article_versions (
    article_id  bigint NOT NULL REFERENCES archive.articles (id) ON DELETE CASCADE,
    seq         integer NOT NULL,
    captured_at timestamptz NOT NULL,
    is_snapshot boolean NOT NULL,
    data        text NOT NULL,
    PRIMARY KEY (article_id, seq)
);

CREATE TABLE archive.pushes (
    article_id    bigint NOT NULL REFERENCES archive.articles (id) ON DELETE CASCADE,
    push_hash     bytea NOT NULL,
    occurrence    integer NOT NULL,
    ord           integer NOT NULL,
    tag           text NOT NULL,
    user_id       text NOT NULL,
    content       text NOT NULL,
    time_text     text NOT NULL,
    ip_enc        bytea,
    first_seen_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (article_id, push_hash, occurrence)
);
CREATE INDEX pushes_user ON archive.pushes (user_id);

-- 文章與推文裡的連結（之後由 image-fetcher 依白名單抓圖）
CREATE TABLE archive.article_links (
    article_id    bigint NOT NULL REFERENCES archive.articles (id) ON DELETE CASCADE,
    url           text NOT NULL,
    first_seen_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (article_id, url)
);

-- ---------- 權限：爬蟲 ----------
GRANT USAGE ON SCHEMA archive TO pintt_crawler;
GRANT SELECT ON archive.boards TO pintt_crawler;
GRANT UPDATE (last_scan_at) ON archive.boards TO pintt_crawler;
GRANT SELECT, INSERT, UPDATE ON archive.articles TO pintt_crawler;
GRANT SELECT, INSERT ON archive.article_versions, archive.pushes, archive.article_links TO pintt_crawler;
GRANT USAGE ON SEQUENCE archive.articles_id_seq TO pintt_crawler;

-- Row-Level Security：爬蟲碰不到已撤下／已清除的文章，也不能把文章改成這兩種狀態
ALTER TABLE archive.articles ENABLE ROW LEVEL SECURITY;
CREATE POLICY crawler_select ON archive.articles FOR SELECT TO pintt_crawler
    USING (state IN ('watching', 'public', 'deleted'));
CREATE POLICY crawler_insert ON archive.articles FOR INSERT TO pintt_crawler
    WITH CHECK (state = 'watching');
CREATE POLICY crawler_update ON archive.articles FOR UPDATE TO pintt_crawler
    USING (state IN ('watching', 'public'))
    WITH CHECK (state IN ('watching', 'public', 'deleted'));

-- ---------- 公開視圖 ----------
-- 視圖以擁有者身分執行，pintt_public 對 archive 沒有任何權限。
-- 只有 state = 'public' 的文章；IP 一律以「(隱藏)」顯示，看板開啟 show_ip 時由 API 解密補上。
CREATE VIEW pub.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       a.ptt_id,
       a.author,
       a.title,
       a.posted_ts,
       a.published_at,
       regexp_replace(a.latest_body, '⟦ip:\d+⟧', '(隱藏)', 'g') AS body,
       b.show_ip
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE a.state = 'public';

CREATE VIEW pub.pushes WITH (security_barrier = true) AS
SELECT p.article_id, p.ord, p.first_seen_at, p.tag, p.user_id, p.content, p.time_text
  FROM archive.pushes p
  JOIN archive.articles a ON a.id = p.article_id
 WHERE a.state = 'public';

GRANT USAGE ON SCHEMA pub TO pintt_public;
GRANT SELECT ON pub.articles, pub.pushes TO pintt_public;

-- ---------- 第一批看板 ----------
INSERT INTO archive.boards (name) VALUES ('Stock'), ('Gossiping'), ('C_Chat');
