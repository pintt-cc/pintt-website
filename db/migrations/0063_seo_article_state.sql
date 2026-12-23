-- 0063：話題標註只送會留在伺服器上的文章（2026-12-21）。
-- 補回的舊文（backfill_at）和超過 archive.keep_days 的文章，擷取後會被冷儲存整筆搬走；
-- 先前 Haiku 也會標這些文章，標完幾小時就被刪，白花費用，Opus 審核的文章數也被灌水。
-- pintt_seo 只拿得到 id 和「是不是補回的舊文」，看不到其他欄位。

CREATE VIEW seo.article_state AS
SELECT a.id, (a.backfill_at IS NOT NULL) AS backfilled
  FROM archive.articles a;

GRANT SELECT ON seo.article_state TO pintt_seo;
