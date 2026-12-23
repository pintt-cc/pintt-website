-- 暫存的回填文章與仍沒有整理重點的非爆文，保留原有公開頁面，但不收錄。
CREATE OR REPLACE VIEW pub.indexable_articles WITH (security_barrier = true) AS
SELECT a.* FROM pub.articles a
JOIN archive.articles raw ON raw.id = a.id
WHERE raw.backfill_at IS NULL
  AND (a.hot OR EXISTS (
    SELECT 1 FROM seo.push_digests d WHERE d.article_id = a.id AND d.digest IS NOT NULL
  ));
