-- 補回的舊文可能很快搬走；不要將暫存公開網址送進搜尋引擎。
CREATE VIEW pub.indexable_articles WITH (security_barrier = true) AS
SELECT a.* FROM pub.articles a
JOIN archive.articles raw ON raw.id = a.id
WHERE raw.backfill_at IS NULL;
GRANT SELECT ON pub.indexable_articles TO pintt_public, pintt_seo;
