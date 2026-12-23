-- 0056：補舊文多來源（moptt / ptt.best）+ 高推文優先索引 + 擴充圖床白名單
--
-- 1. archive.articles.source 加入 'moptt' 與 'pttbest'
ALTER TABLE archive.articles DROP CONSTRAINT IF EXISTS articles_source_check;
ALTER TABLE archive.articles
  ADD CONSTRAINT articles_source_check CHECK (source IN ('ptt', 'pttweb', 'moptt', 'pttbest'));

-- 2. 高推文優先補爬索引（待補池通常僅數千筆，建立極快）
CREATE INDEX IF NOT EXISTS articles_backfill_priority
  ON archive.articles (coalesce(index_nrec, 0) DESC, posted_ts DESC)
  WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching'
    AND backfill_src IN ('ptt', 'any');

CREATE INDEX IF NOT EXISTS articles_backfill_pttweb_nrec
  ON archive.articles (coalesce(index_nrec, 0) DESC, posted_ts DESC)
  WHERE backfill_at IS NOT NULL AND captured_at IS NULL AND state = 'watching'
    AND backfill_src = 'pttweb';

-- 3. 擴充圖床白名單（直連圖床 + OgImage 單圖分享頁 + 行動版 imgur）
INSERT INTO archive.image_hosts (host, note) VALUES
  ('uploads.tw', 'uploads.tw 分享頁：讀 og:image 取得 r2.uploads.tw 原圖'),
  ('postimg.cc', 'postimg.cc 分享頁：讀 og:image 取得 i.postimg.cc 原圖'),
  ('imgpile.com', 'imgpile.com 分享頁：讀 og:image 取得原圖'),
  ('i.imgpile.com', 'imgpile.com 直連圖床'),
  ('imgbox.com', 'imgbox.com 分享頁：讀 og:image 取得原圖'),
  ('images2.imgbox.com', 'imgbox.com 直連圖床'),
  ('m.imgur.com', '行動版 imgur：轉成 i.imgur.com'),
  ('www.imgur.com', 'imgur www 網址：轉成 i.imgur.com'),
  ('cdn.discordapp.com', 'Discord 圖片附件'),
  ('media.discordapp.net', 'Discord 媒體代理圖'),
  ('media.tenor.com', 'Tenor 動圖'),
  ('c.tenor.com', 'Tenor 動圖'),
  ('media.giphy.com', 'Giphy 動圖'),
  ('i.giphy.com', 'Giphy 動圖'),
  ('i.imgflip.com', 'Imgflip 梗圖'),
  ('preview.redd.it', 'Reddit 預覽圖'),
  ('i.loli.net', 'SM.MS 圖床'),
  ('s2.loli.net', 'SM.MS 圖床'),
  ('truth.bahamut.com.tw', '巴哈姆特圖床'),
  ('p2.bahamut.com.tw', '巴哈姆特圖床'),
  ('attach.mobile01.com', 'Mobile01 圖床'),
  ('lh3.googleusercontent.com', 'Google Photos / Blogger 圖床'),
  ('upload.wikimedia.org', 'Wikimedia Commons 圖床')
ON CONFLICT (host) DO NOTHING;
