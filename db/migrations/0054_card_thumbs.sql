-- 0054：公開首頁卡片的縮圖（本站從備份的圖產生）
--
-- 卡片上的圖原本直接連原圖床的原圖，有些圖床的原圖好幾 MB，首頁很慢。imgur 有自己的縮小版可以用，
-- 其他圖床沒有，所以由 imager 從已備份的圖做一張小 WebP，公開首頁的卡片用它；放大檢視與文章內文仍連原圖床。
-- 只做「近期公開文章、卡片上會顯示的前 4 張」，保留天數由網站設定 imager.thumb.keep_days 決定（預設 14 天）。
-- 縮圖檔放在 thumbs volume（imager 寫、public-api 唯讀），這張表記錄有哪些。

CREATE TABLE archive.image_thumbs (
    sha256     bytea PRIMARY KEY CHECK (length(sha256) = 32),  -- 原圖（archive.images）的雜湊；檔名也用它
    width      integer NOT NULL,
    height     integer NOT NULL,
    bytes      integer NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX image_thumbs_created ON archive.image_thumbs (created_at);

-- 需要縮圖的圖：公開文章卡片上的前 4 張（順序同 public-api 首頁），已備份、不是動圖。
-- imgur（有自己的縮小版）與 YouTube（網站用 YouTube 自己的小預覽圖）不做。本來就小的圖也不做。
-- 天數由 imager 依 posted_ts 篩選；原圖已只在冷儲存（storage = 'offsite'）的也由 imager 略過（讀不到），
-- 但仍列在這裡，已做好的縮圖才不會被當成「不再需要」而刪掉。
CREATE VIEW archive.thumb_candidates WITH (security_barrier = true) AS
SELECT DISTINCT ON (im.sha256)
       im.sha256, im.mime, im.storage, im.storage_key, im.width, im.height, im.bytes, a.posted_ts
  FROM pub.articles a
  CROSS JOIN LATERAL (SELECT i.url FROM pub.images i WHERE i.article_id = a.id
                       ORDER BY i.first_seen_at, i.url LIMIT 4) f
  JOIN archive.image_sources s ON s.url = f.url AND s.variant = 'std' AND s.status = 'stored'
  JOIN archive.images im ON im.sha256 = s.image_sha256
 WHERE s.host NOT IN ('imgur.com', 'i.imgur.com', 'm.imgur.com',
                      'youtu.be', 'youtube.com', 'www.youtube.com', 'm.youtube.com', 'i.ytimg.com')
   AND im.mime <> 'image/gif'
   AND (im.bytes > 80 * 1024 OR least(im.width, im.height) > 600)
 ORDER BY im.sha256, a.posted_ts DESC;

-- 公開站讀：哪篇文章的哪個網址有縮圖（文章不再公開、被遮蔽時自然查不到）。
-- shown_url 是網站實際顯示的網址（ibb.co 分享頁是 i.ibb.co 上的圖），和首頁 API 的 images 對得上。
CREATE VIEW pub.image_thumbs WITH (security_barrier = true) AS
SELECT i.article_id, i.url, coalesce(i.direct_url, i.url) AS shown_url, t.sha256
  FROM pub.images i
  JOIN archive.image_sources s ON s.url = i.url AND s.variant = 'std' AND s.status = 'stored'
  JOIN archive.image_thumbs t ON t.sha256 = s.image_sha256;

GRANT SELECT, INSERT, DELETE ON archive.image_thumbs TO pintt_imager;
GRANT SELECT ON archive.thumb_candidates TO pintt_imager;
GRANT SELECT ON pub.image_thumbs TO pintt_public;
