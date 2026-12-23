-- 0065：話題系統省錢與品質（2026-12-21）
-- - alias_votes：待審話題的別名要有 2 篇以上的文章都這樣寫才加進別名表（單篇的誤判進不來）
-- - batches.meta：話題審核改成每天一次批次（半價），套用結果時需要的資料（每包的話題、允許合併的候選）存在這裡

CREATE TABLE seo.alias_votes (
    alias      text   NOT NULL,
    topic_id   bigint NOT NULL REFERENCES seo.topics(id) ON DELETE CASCADE,
    article_id bigint NOT NULL,
    PRIMARY KEY (alias, topic_id, article_id)
);

ALTER TABLE seo.batches ADD COLUMN meta jsonb;

GRANT SELECT, INSERT, DELETE ON seo.alias_votes TO pintt_seo;

-- 品質抽查 3 分以下的文章自動改用審核模型建議的話題；applied 記錄有沒有改
ALTER TABLE seo.quality_checks ADD COLUMN applied boolean NOT NULL DEFAULT false;
