-- 0033：文章裡常見網站（新聞等）連結的預覽卡片（Open Graph 標題、說明、縮圖）。
-- 由 pintt-imager 抓取（網域清單在網站設定 links.preview_hosts）；縮圖轉成小張 WebP 直接存在資料庫。
CREATE TABLE archive.link_previews (
    id              bigserial PRIMARY KEY,
    url             text NOT NULL UNIQUE,
    host            text NOT NULL,
    -- pending：待抓；ok：有預覽；none：頁面沒有可用的標題；failed：抓不到（不再重試）
    status          text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'ok', 'none', 'failed')),
    attempts        smallint NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    last_error      text,
    title           text CHECK (length(title) <= 300),
    description     text CHECK (length(description) <= 500),
    site_name       text CHECK (length(site_name) <= 100),
    image           bytea CHECK (octet_length(image) <= 262144),
    image_w         integer,
    image_h         integer,
    discovered_at   timestamptz NOT NULL DEFAULT now(),
    fetched_at      timestamptz
);
CREATE INDEX link_previews_due ON archive.link_previews (next_attempt_at) WHERE status = 'pending';

GRANT SELECT, INSERT, UPDATE ON archive.link_previews TO pintt_imager;
GRANT USAGE ON SEQUENCE archive.link_previews_id_seq TO pintt_imager;

-- 公開站：公開文章裡的連結預覽
CREATE VIEW pub.link_previews WITH (security_barrier = true) AS
SELECT l.article_id, p.id, p.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
  JOIN archive.link_previews p ON p.url = l.url
 WHERE p.status = 'ok';

-- 縮圖：只給有被公開文章引用的
CREATE VIEW pub.link_preview_images WITH (security_barrier = true) AS
SELECT p.id, p.image, p.fetched_at
  FROM archive.link_previews p
 WHERE p.status = 'ok' AND p.image IS NOT NULL
   AND EXISTS (SELECT 1 FROM archive.article_links l JOIN pub.articles a ON a.id = l.article_id WHERE l.url = p.url);

GRANT SELECT ON pub.link_previews, pub.link_preview_images TO pintt_public;

-- 會員：member-api 先確認文章看得到才查，所以 view 本身不過濾權限
CREATE VIEW mem.link_previews WITH (security_barrier = true) AS
SELECT l.article_id, p.id, p.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at
  FROM archive.article_links l
  JOIN archive.link_previews p ON p.url = l.url
 WHERE p.status = 'ok';

CREATE VIEW mem.link_preview_images WITH (security_barrier = true) AS
SELECT p.id, p.image, p.fetched_at
  FROM archive.link_previews p
 WHERE p.status = 'ok' AND p.image IS NOT NULL;

GRANT SELECT ON mem.link_previews, mem.link_preview_images TO pintt_member;
