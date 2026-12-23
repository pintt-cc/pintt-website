-- 0035：文章裡的縮網址（reurl.cc、bit.ly…）還原成實際網址，存下來（縮網址服務失效後也查得到）。
-- 由 pintt-imager 還原（只讀轉址回應，不下載目的網頁；縮網址服務清單在網站設定 links.shorteners）。
CREATE TABLE archive.short_links (
    id              bigserial PRIMARY KEY,
    url             text NOT NULL UNIQUE,
    host            text NOT NULL,
    -- pending：待還原；ok：已還原；gone：縮網址已失效（404/410）；failed：還原不了（要密碼、用 JavaScript 跳轉等，不再重試）
    status          text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'ok', 'gone', 'failed')),
    final_url       text CHECK (length(final_url) <= 2000),
    attempts        smallint NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    last_error      text,
    discovered_at   timestamptz NOT NULL DEFAULT now(),
    resolved_at     timestamptz
);
CREATE INDEX short_links_due ON archive.short_links (next_attempt_at) WHERE status = 'pending';
CREATE INDEX short_links_final ON archive.short_links (final_url) WHERE status = 'ok';
CREATE INDEX short_links_resolved ON archive.short_links (resolved_at) WHERE status = 'ok';

GRANT SELECT, INSERT, UPDATE ON archive.short_links TO pintt_imager;
GRANT USAGE ON SEQUENCE archive.short_links_id_seq TO pintt_imager;

-- 公開站／會員：文章裡縮網址的實際網址
CREATE VIEW pub.short_links WITH (security_barrier = true) AS
SELECT l.article_id, s.url, s.final_url
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
  JOIN archive.short_links s ON s.url = l.url
 WHERE s.status = 'ok';
GRANT SELECT ON pub.short_links TO pintt_public;

CREATE VIEW mem.short_links WITH (security_barrier = true) AS
SELECT l.article_id, s.url, s.final_url
  FROM archive.article_links l
  JOIN archive.short_links s ON s.url = l.url
 WHERE s.status = 'ok';
GRANT SELECT ON mem.short_links TO pintt_member;

-- 預覽卡片：縮網址還原後的網址在預覽網域清單裡，也顯示卡片（掛在原本的縮網址上）
CREATE OR REPLACE VIEW pub.link_previews WITH (security_barrier = true) AS
SELECT l.article_id, p.id, p.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
  JOIN archive.link_previews p ON p.url = l.url
 WHERE p.status = 'ok'
UNION ALL
SELECT l.article_id, p.id, l.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at
  FROM archive.article_links l
  JOIN pub.articles a ON a.id = l.article_id
  JOIN archive.short_links s ON s.url = l.url AND s.status = 'ok'
  JOIN archive.link_previews p ON p.url = s.final_url
 WHERE p.status = 'ok';

CREATE OR REPLACE VIEW pub.link_preview_images WITH (security_barrier = true) AS
SELECT p.id, p.image, p.fetched_at
  FROM archive.link_previews p
 WHERE p.status = 'ok' AND p.image IS NOT NULL
   AND (EXISTS (SELECT 1 FROM archive.article_links l JOIN pub.articles a ON a.id = l.article_id WHERE l.url = p.url)
        OR EXISTS (SELECT 1 FROM archive.short_links s
                     JOIN archive.article_links l ON l.url = s.url
                     JOIN pub.articles a ON a.id = l.article_id
                    WHERE s.status = 'ok' AND s.final_url = p.url));

CREATE OR REPLACE VIEW mem.link_previews WITH (security_barrier = true) AS
SELECT l.article_id, p.id, p.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at
  FROM archive.article_links l
  JOIN archive.link_previews p ON p.url = l.url
 WHERE p.status = 'ok'
UNION ALL
SELECT l.article_id, p.id, l.url, p.title, p.description, p.site_name,
       p.image IS NOT NULL AS has_image, p.image_w, p.image_h, p.fetched_at
  FROM archive.article_links l
  JOIN archive.short_links s ON s.url = l.url AND s.status = 'ok'
  JOIN archive.link_previews p ON p.url = s.final_url
 WHERE p.status = 'ok';
