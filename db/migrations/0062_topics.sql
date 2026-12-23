-- 0062：話題字典（Claude 標註）。
-- - Haiku 逐篇標註公開文章 → 名稱查字典（別名表），查不到就建立「待審」話題。
-- - Opus 審核待審話題：啟用、合併到既有話題、或拒絕。後台可以推翻（locked 後 Opus 不再改）。
-- - 公開站只顯示「已啟用」且文章數達門檻的話題；合併掉的舊名稱導向新話題。
-- - 每週由 Opus 抽查標註品質；所有 Claude 呼叫記在 seo.usage，超過每月預算就停。

CREATE TABLE seo.topics (
    id          bigserial PRIMARY KEY,
    name        text NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 60),
    kind        text NOT NULL CHECK (kind IN ('person', 'name', 'event', 'place', 'thing')),
    status      text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'active', 'rejected', 'merged')),
    merged_into bigint REFERENCES seo.topics(id),
    note        text,
    decided_by  text,
    decided_at  timestamptz,
    -- 管理員決定過：Opus 不再更動
    locked      boolean NOT NULL DEFAULT false,
    created_at  timestamptz NOT NULL DEFAULT now(),
    CHECK ((status = 'merged') = (merged_into IS NOT NULL))
);
CREATE INDEX topics_status ON seo.topics (status);

-- 別名（正規化後：小寫、臺→台、去掉空白與間隔號）→ 話題。話題本身的名稱也是一筆別名。
CREATE TABLE seo.topic_aliases (
    alias    text PRIMARY KEY CHECK (length(alias) BETWEEN 1 AND 80),
    topic_id bigint NOT NULL REFERENCES seo.topics(id) ON DELETE CASCADE
);
CREATE INDEX topic_aliases_topic ON seo.topic_aliases (topic_id);

-- 文章的話題。source：llm = Claude 標註；local = 新文章先用字典比對標題（Claude 結果回來後取代）
CREATE TABLE seo.article_topics (
    article_id bigint NOT NULL,
    topic_id   bigint NOT NULL REFERENCES seo.topics(id) ON DELETE CASCADE,
    rank       smallint NOT NULL DEFAULT 0,
    source     text NOT NULL DEFAULT 'llm' CHECK (source IN ('llm', 'local')),
    PRIMARY KEY (article_id, topic_id)
);
CREATE INDEX article_topics_topic ON seo.article_topics (topic_id);

-- 送出的批次（Message Batches API）
CREATE TABLE seo.batches (
    id          text PRIMARY KEY,
    kind        text NOT NULL,
    model       text NOT NULL,
    requests    integer NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    ended_at    timestamptz,
    imported_at timestamptz,
    status      text NOT NULL DEFAULT 'in_progress'
);

-- 每次呼叫的用量與估計費用（美元）
CREATE TABLE seo.usage (
    id            bigserial PRIMARY KEY,
    at            timestamptz NOT NULL DEFAULT now(),
    purpose       text NOT NULL,
    model         text NOT NULL,
    requests      integer NOT NULL DEFAULT 1,
    input_tokens  bigint NOT NULL,
    output_tokens bigint NOT NULL,
    cost_usd      numeric(12, 6) NOT NULL
);
CREATE INDEX usage_at ON seo.usage (at);

-- 每週品質抽查（Opus 評 Haiku 的標註）
CREATE TABLE seo.quality_checks (
    id         bigserial PRIMARY KEY,
    run_at     timestamptz NOT NULL,
    article_id bigint NOT NULL,
    score      smallint NOT NULL CHECK (score BETWEEN 1 AND 5),
    problems   text NOT NULL DEFAULT '',
    suggested  jsonb NOT NULL DEFAULT '[]'
);
CREATE INDEX quality_checks_run ON seo.quality_checks (run_at);

-- 合併：文章、別名、之前併進來的話題都改指向 dst（seo 服務與後台共用）
CREATE FUNCTION seo.merge_topic(src bigint, dst bigint, by_whom text, why text, lock boolean)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = seo, pg_temp AS $$
BEGIN
    IF src = dst THEN RETURN; END IF;
    IF NOT EXISTS (SELECT 1 FROM seo.topics WHERE id = dst AND status <> 'merged') THEN
        RAISE EXCEPTION 'merge target % is missing or merged', dst;
    END IF;
    INSERT INTO seo.article_topics (article_id, topic_id, rank, source)
        SELECT article_id, dst, rank, source FROM seo.article_topics WHERE topic_id = src
        ON CONFLICT DO NOTHING;
    DELETE FROM seo.article_topics WHERE topic_id = src;
    UPDATE seo.topic_aliases SET topic_id = dst WHERE topic_id = src;
    UPDATE seo.topics SET merged_into = dst WHERE merged_into = src;
    UPDATE seo.topics SET status = 'merged', merged_into = dst, decided_by = by_whom, decided_at = now(),
                          note = why, locked = locked OR lock
     WHERE id = src;
END $$;
REVOKE ALL ON FUNCTION seo.merge_topic(bigint, bigint, text, text, boolean) FROM PUBLIC;

-- ---------- 權限：SEO 服務 ----------
GRANT SELECT, INSERT, UPDATE ON seo.topics, seo.topic_aliases TO pintt_seo;
GRANT SELECT, INSERT, UPDATE, DELETE ON seo.article_topics TO pintt_seo;
GRANT SELECT, INSERT, UPDATE ON seo.batches TO pintt_seo;
GRANT SELECT, INSERT ON seo.usage, seo.quality_checks TO pintt_seo;
GRANT USAGE ON SEQUENCE seo.topics_id_seq, seo.usage_id_seq, seo.quality_checks_id_seq TO pintt_seo;
GRANT EXECUTE ON FUNCTION seo.merge_topic(bigint, bigint, text, text, boolean) TO pintt_seo;

-- ---------- 權限：後台（管理話題、看用量與抽查） ----------
GRANT USAGE ON SCHEMA seo TO pintt_admin;
GRANT SELECT, UPDATE ON seo.topics TO pintt_admin;
GRANT SELECT, INSERT, UPDATE, DELETE ON seo.topic_aliases TO pintt_admin;
GRANT SELECT ON seo.article_topics, seo.batches, seo.usage, seo.quality_checks, seo.tag_runs TO pintt_admin;
GRANT EXECUTE ON FUNCTION seo.merge_topic(bigint, bigint, text, text, boolean) TO pintt_admin;

-- ---------- 公開站 ----------
-- 已啟用話題與公開文章數
CREATE VIEW pub.topic_stats AS
SELECT t.id, t.name, t.kind, count(a.id) AS n
  FROM seo.topics t
  JOIN seo.article_topics x ON x.topic_id = t.id
  JOIN pub.articles a ON a.id = x.article_id
 WHERE t.status = 'active'
 GROUP BY t.id, t.name, t.kind;

-- 文章的已啟用話題
CREATE VIEW pub.article_topic_list AS
SELECT x.article_id, t.id AS topic_id, t.name, x.rank
  FROM seo.article_topics x
  JOIN seo.topics t ON t.id = x.topic_id
 WHERE t.status = 'active';

-- 網址（任何別名、合併掉的舊名稱）→ 已啟用的話題
CREATE VIEW pub.topic_alias AS
SELECT a.alias, t.id, t.name
  FROM seo.topic_aliases a
  JOIN seo.topics t ON t.id = a.topic_id
 WHERE t.status = 'active';

GRANT SELECT ON pub.topic_stats, pub.article_topic_list, pub.topic_alias TO pintt_public;
