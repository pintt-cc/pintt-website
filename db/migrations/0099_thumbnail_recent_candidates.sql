-- 先用發文時間挑候選，再依圖片去重並讀取原檔資料。保留舊 view 讓前一版 imager 可以退回。
CREATE INDEX articles_posted_ts ON archive.articles (posted_ts DESC);

CREATE FUNCTION archive.thumb_candidates_since(p_cutoff timestamptz)
RETURNS SETOF archive.thumb_candidates
LANGUAGE sql STABLE STRICT SECURITY DEFINER
SET search_path = pg_catalog
AS $$
WITH recent AS MATERIALIZED (
  SELECT s.image_sha256 AS sha256, max(a.posted_ts) AS posted_ts
  FROM pub.articles a
  CROSS JOIN LATERAL (SELECT i.url FROM pub.images i WHERE i.article_id=a.id ORDER BY i.first_seen_at,i.url LIMIT 4) f
  JOIN archive.image_sources s ON s.url=f.url AND s.variant='std' AND s.status='stored'
  WHERE a.posted_ts>p_cutoff
    AND s.host NOT IN ('imgur.com','i.imgur.com','m.imgur.com','youtu.be','youtube.com','www.youtube.com','m.youtube.com','i.ytimg.com')
  GROUP BY s.image_sha256
)
SELECT im.sha256,im.mime,im.storage,im.storage_key,im.width,im.height,im.bytes,c.posted_ts
  FROM recent c CROSS JOIN LATERAL (
    SELECT sha256,mime,storage,storage_key,width,height,bytes FROM archive.images
    WHERE sha256=c.sha256 AND mime<>'image/gif' AND (bytes>80*1024 OR least(width,height)>600)
    OFFSET 0
  ) im;
$$;
REVOKE ALL ON FUNCTION archive.thumb_candidates_since(timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION archive.thumb_candidates_since(timestamptz) TO pintt_imager;
