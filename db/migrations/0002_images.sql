-- 0002：抓圖服務（pintt-imager）
-- 只抓白名單圖床；來源網址 → 抓取狀態；圖片以內容雜湊（SHA-256）存放、去重。

CREATE ROLE pintt_imager LOGIN PASSWORD :'imager_pw' NOINHERIT CONNECTION LIMIT 4;
GRANT CONNECT ON DATABASE pintt TO pintt_imager;

CREATE INDEX article_links_seen ON archive.article_links (first_seen_at);

-- 允許的圖床（完全比對主機名稱，不支援萬用字元，避免子網域被拿來 SSRF）
CREATE TABLE archive.image_hosts (
    host    text PRIMARY KEY CHECK (host ~ '^[a-z0-9.-]{1,253}$'),
    enabled boolean NOT NULL DEFAULT true,
    note    text
);
INSERT INTO archive.image_hosts (host, note) VALUES
    ('i.imgur.com', 'imgur'),
    ('imgur.com', 'imgur 單張頁面，轉成 i.imgur.com；相簿不支援'),
    ('i.meee.com.tw', NULL),
    ('i.mopix.cc', NULL),
    ('i.urusai.cc', NULL),
    ('l.urusai.cc', NULL),
    ('i.verb.tw', NULL),
    ('imgpoi.com', NULL),
    ('duk.tw', NULL),
    ('pbs.twimg.com', 'X／Twitter 圖片'),
    ('images.plurk.com', NULL),
    ('i.pixiv.re', 'pixiv 代理'),
    ('i.ibb.co', NULL),
    ('i.postimg.cc', NULL);

CREATE TYPE archive.image_status AS ENUM (
    'pending',      -- 等待抓取（或等待重試）
    'stored',       -- 已存檔
    'gone',         -- 來源已刪除（404／410／imgur removed）
    'not_image',    -- 內容不是支援的圖片格式
    'video',        -- 影片：只保留連結
    'too_large',    -- 超過 20MB
    'unsupported',  -- 相簿、轉址到白名單外等
    'failed'        -- 重試多次仍失敗
);

CREATE TABLE archive.images (
    sha256         bytea PRIMARY KEY CHECK (length(sha256) = 32),
    mime           text NOT NULL CHECK (mime IN ('image/jpeg', 'image/png', 'image/gif', 'image/webp')),
    width          integer NOT NULL,
    height         integer NOT NULL,
    bytes          integer NOT NULL,
    original_bytes integer NOT NULL,
    compressed     boolean NOT NULL,
    created_at     timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE archive.image_sources (
    url             text PRIMARY KEY,
    host            text NOT NULL,
    status          archive.image_status NOT NULL DEFAULT 'pending',
    attempts        smallint NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    last_error      text,
    image_sha256    bytea REFERENCES archive.images (sha256),
    discovered_at   timestamptz NOT NULL DEFAULT now(),
    fetched_at      timestamptz
);
CREATE INDEX image_sources_due ON archive.image_sources (next_attempt_at) WHERE status = 'pending';
CREATE INDEX image_sources_image ON archive.image_sources (image_sha256);

-- ---------- 權限：抓圖服務 ----------
GRANT USAGE ON SCHEMA archive TO pintt_imager;
GRANT SELECT ON archive.image_hosts TO pintt_imager;
GRANT SELECT (article_id, url, first_seen_at) ON archive.article_links TO pintt_imager;
GRANT SELECT (id, state) ON archive.articles TO pintt_imager;
GRANT SELECT, INSERT, UPDATE ON archive.image_sources TO pintt_imager;
GRANT SELECT, INSERT ON archive.images TO pintt_imager;

-- 已撤下／已清除文章裡的連結不抓
CREATE POLICY imager_select ON archive.articles FOR SELECT TO pintt_imager
    USING (state IN ('watching', 'public', 'deleted'));
