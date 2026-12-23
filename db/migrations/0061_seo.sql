-- 0061：SEO 服務（pintt-seo）。
-- - IndexNow：新公開的文章通知 Bing 等搜尋引擎。金鑰本來就是公開的（要放在網站上給搜尋引擎驗證），
--   由這裡隨機產生，公開站在 /indexnow.txt 提供。
-- - 主題標註試跑：用 Claude Haiku 讀公開文章，抽出有意義的專有名詞與事件，結果先存起來給站長比較。
-- pintt_seo 只讀得到公開文章（pub.articles）、網站設定、anthropic.* 金鑰。

CREATE ROLE pintt_seo LOGIN PASSWORD :'seo_pw' CONNECTION LIMIT 5;
GRANT CONNECT ON DATABASE pintt TO pintt_seo;

CREATE SCHEMA seo;
REVOKE ALL ON SCHEMA seo FROM PUBLIC;
GRANT USAGE ON SCHEMA seo TO pintt_seo;

-- 單列表：IndexNow 金鑰
CREATE TABLE seo.indexnow (
    one  boolean PRIMARY KEY DEFAULT true CHECK (one),
    key  text NOT NULL DEFAULT replace(gen_random_uuid()::text, '-', '')
);
INSERT INTO seo.indexnow DEFAULT VALUES;

-- 已通知過的文章（每篇只送一次）
CREATE TABLE seo.indexnow_sent (
    article_id bigint PRIMARY KEY,
    sent_at    timestamptz NOT NULL DEFAULT now()
);

-- Haiku 標註結果（一篇一列）
CREATE TABLE seo.tag_runs (
    article_id    bigint PRIMARY KEY,
    model         text NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    trial         boolean NOT NULL DEFAULT false,
    input_tokens  integer,
    output_tokens integer,
    result        jsonb,
    error         text
);

GRANT SELECT ON seo.indexnow TO pintt_seo;
GRANT SELECT, INSERT ON seo.indexnow_sent TO pintt_seo;
GRANT SELECT, INSERT, UPDATE, DELETE ON seo.tag_runs TO pintt_seo;

GRANT USAGE ON SCHEMA pub, config TO pintt_seo;
GRANT SELECT ON pub.articles TO pintt_seo;
GRANT SELECT ON config.settings TO pintt_seo;
GRANT SELECT (key, value_enc) ON config.secrets TO pintt_seo;
CREATE POLICY seo_keys ON config.secrets FOR SELECT TO pintt_seo USING (key LIKE 'anthropic.%');

-- 公開站提供金鑰檔
CREATE VIEW pub.indexnow_key AS SELECT key FROM seo.indexnow;
GRANT SELECT ON pub.indexnow_key TO pintt_public;
