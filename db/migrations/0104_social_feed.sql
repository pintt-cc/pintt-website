-- 0104：社群素材（每天挑幾則、AI 寫好文案，由站長手動貼到 Threads／IG／FB）、上過首頁即時熱門的文章紀錄、Telegram／Discord 頻道推播
-- 只新增表、檢視與權限，不改既有資料。

-- ===== 一、每日素材 =====
-- 一列是一則素材。同一篇文章、同一張梗圖、同一個連結只會被挑一次（UNIQUE (kind, ref)），貼過或略過的不會再出現。
CREATE TABLE seo.social_items (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    day          date NOT NULL,                                   -- 台北時間的日期
    kind         text NOT NULL CHECK (kind IN ('article', 'meme', 'link')),
    ref          text NOT NULL CHECK (char_length(ref) BETWEEN 1 AND 120),  -- 文章：看板/代碼；梗圖：組編號；連結：預覽編號
    article_id   bigint,                                          -- 文章才有（不設外鍵：文章搬走後紀錄仍留著）
    path         text NOT NULL CHECK (path LIKE '/%' AND char_length(path) <= 300),   -- 公開站上的路徑
    image        text CHECK (char_length(image) <= 600),          -- 圖片：/ 開頭是公開站路徑，否則是完整網址
    title        text NOT NULL CHECK (char_length(title) <= 300),
    board        text,
    net_push     integer,
    source       jsonb NOT NULL,                                  -- 送給模型的資料（標題、摘要；不含內文與任何 ID）
    captions     jsonb,                                           -- {threads, facebook, instagram, hashtags[]}；還沒寫好是 NULL
    sensitive    boolean NOT NULL DEFAULT false,                  -- 需確認（政治、社會案件、涉及個人…）
    reason       text CHECK (char_length(reason) <= 200),
    model        text,
    fails        smallint NOT NULL DEFAULT 0,
    error        text CHECK (char_length(error) <= 500),
    regen_requested_at timestamptz,                               -- 後台按了「重新產生文案」
    regen_count  smallint NOT NULL DEFAULT 0,
    skipped_at   timestamptz,
    skipped_by   integer REFERENCES admin.users(id),
    created_at   timestamptz NOT NULL DEFAULT now(),
    generated_at timestamptz,
    UNIQUE (kind, ref)
);
CREATE INDEX social_items_day ON seo.social_items (day DESC, id);
CREATE INDEX social_items_regen ON seo.social_items (regen_requested_at) WHERE regen_requested_at IS NOT NULL;

-- 站長標記「已發到哪個平台」
CREATE TABLE seo.social_posts (
    item_id   bigint NOT NULL REFERENCES seo.social_items(id) ON DELETE CASCADE,
    platform  text NOT NULL CHECK (platform IN ('threads', 'instagram', 'facebook')),
    posted_at timestamptz NOT NULL DEFAULT now(),
    posted_by integer REFERENCES admin.users(id),
    PRIMARY KEY (item_id, platform)
);
CREATE INDEX social_posts_at ON seo.social_posts (posted_at DESC);

-- 每天一輪：到了設定的時間自動跑，或後台按「現在產生」
CREATE TABLE seo.social_runs (
    day          date PRIMARY KEY,
    requested_at timestamptz,
    requested_by integer REFERENCES admin.users(id),
    started_at   timestamptz,
    finished_at  timestamptz,
    picked       integer,
    fails        smallint NOT NULL DEFAULT 0,
    error        text CHECK (char_length(error) <= 500)
);

GRANT SELECT, INSERT, UPDATE ON seo.social_items, seo.social_runs TO pintt_seo;
GRANT SELECT ON seo.social_posts TO pintt_seo;
-- 挑當天最多人用的梗圖、討論最熱的連結
GRANT SELECT ON pub.meme_groups, pub.memes, pub.meme_uses, pub.link_previews TO pintt_seo;

GRANT SELECT ON seo.social_items TO pintt_admin;
GRANT UPDATE (regen_requested_at, skipped_at, skipped_by) ON seo.social_items TO pintt_admin;
GRANT SELECT, INSERT, DELETE ON seo.social_posts TO pintt_admin;
GRANT SELECT, INSERT ON seo.social_runs TO pintt_admin;
GRANT UPDATE (requested_at, requested_by) ON seo.social_runs TO pintt_admin;

-- ===== 二、上過首頁「即時熱門」的文章 =====
-- 一篇文章第一次出現在首頁預設畫面（即時熱門第一頁）的時間。public-api 每 90 秒看一次首頁那份資料（和訪客看到的是同一份快取），
-- 把新出現的記下來。頻道推播和全站 RSS 都以這張表為準：只要上過首頁即時熱門就算，不論是不是爆文。
CREATE TABLE archive.trend_seen (
    article_id    bigint PRIMARY KEY,                     -- 不設外鍵：文章被冷儲存搬走後紀錄仍留著，不會再被記一次
    first_seen_at timestamptz NOT NULL DEFAULT now(),
    gain          integer NOT NULL,                       -- 上榜以來看到的最高「一小時內增加的淨推文」（還在榜上時持續更新）
    net_push      integer NOT NULL                        -- 當時的淨推文
);
CREATE INDEX trend_seen_at ON archive.trend_seen (first_seen_at DESC);

-- 公開站只能經由這個函式寫：只收公開、不是補回來的文章，而且一小時內推文真的有增加（深夜拿來補滿版面的舊文不算）
CREATE FUNCTION pub.record_trending(p_ids bigint[], p_gains integer[]) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE n integer;
BEGIN
    IF coalesce(cardinality(p_ids), 0) = 0 OR cardinality(p_ids) <> cardinality(p_gains) OR cardinality(p_ids) > 200 THEN
        RETURN 0;
    END IF;
    -- 已經記過的：只把增加量更新成看過的最高值（安靜時段的推播門檻看這個數），上榜時間不動。回傳新記下的篇數
    WITH up AS (
        INSERT INTO archive.trend_seen (article_id, gain, net_push)
        SELECT x.id, x.gain, a.net_push
          FROM unnest(p_ids, p_gains) AS x(id, gain)
          JOIN pub.articles a ON a.id = x.id
          JOIN archive.articles raw ON raw.id = x.id AND raw.backfill_at IS NULL
         WHERE x.gain > 0
        ON CONFLICT (article_id) DO UPDATE SET gain = EXCLUDED.gain WHERE EXCLUDED.gain > archive.trend_seen.gain
        RETURNING (xmax = 0) AS fresh
    )
    SELECT count(*) FILTER (WHERE fresh) INTO n FROM up;
    RETURN n;
END $$;
REVOKE ALL ON FUNCTION pub.record_trending(bigint[], integer[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION pub.record_trending(bigint[], integer[]) TO pintt_public;

CREATE VIEW pub.trend_seen AS SELECT article_id, first_seen_at, gain FROM archive.trend_seen;
GRANT SELECT ON pub.trend_seen TO pintt_public, pintt_seo;

-- ===== 三、頻道推播（Telegram／Discord） =====
-- 推播看得到的文章：上過首頁即時熱門、現在仍公開、不是補回來的舊文。附上「鄉民怎麼說」的摘要（有的話）。
-- 文章下架後就不在這個檢視裡：notifier 靠這點把已經發出去的訊息刪掉。
CREATE VIEW pub.feed_articles WITH (security_barrier = true) AS
SELECT a.id, a.board, a.board_title, a.ptt_id, a.title, a.posted_ts, a.net_push, a.push_up, a.push_down,
       t.first_seen_at AS trend_at, t.gain,
       d.digest->>'summary' AS summary
  FROM archive.trend_seen t
  JOIN pub.articles a ON a.id = t.article_id
  JOIN archive.articles raw ON raw.id = a.id AND raw.backfill_at IS NULL
  LEFT JOIN seo.push_digests d ON d.article_id = a.id AND d.digest IS NOT NULL;
GRANT USAGE ON SCHEMA pub TO pintt_notifier;
GRANT SELECT ON pub.feed_articles TO pintt_notifier;

-- 每篇文章、每個頻道一列：發過的不再發（主鍵），也記下訊息編號（文章下架時刪訊息用）
CREATE TABLE ops.feed_posts (
    article_id   bigint NOT NULL,
    dest         text NOT NULL CHECK (dest IN ('telegram', 'discord')),
    board        text NOT NULL,
    ptt_id       text NOT NULL,
    title        text NOT NULL,
    net_push     integer NOT NULL,
    state        text NOT NULL CHECK (state IN ('sent', 'retry', 'failed', 'dropped')),
    message_id   text,
    attempts     smallint NOT NULL DEFAULT 0,
    next_try_at  timestamptz,
    error        text CHECK (char_length(error) <= 500),
    created_at   timestamptz NOT NULL DEFAULT now(),
    sent_at      timestamptz,
    removed_at   timestamptz,
    remove_error text CHECK (char_length(remove_error) <= 500),
    PRIMARY KEY (article_id, dest)
);
CREATE INDEX feed_posts_recent ON ops.feed_posts (dest, created_at DESC);
CREATE INDEX feed_posts_retry ON ops.feed_posts (next_try_at) WHERE state = 'retry';

-- 後台「傳送測試訊息」：後台排入，notifier 送出後寫回結果
CREATE TABLE ops.feed_tests (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    dest         text NOT NULL CHECK (dest IN ('telegram', 'discord')),
    requested_by integer REFERENCES admin.users(id),
    requested_at timestamptz NOT NULL DEFAULT now(),
    done_at      timestamptz,
    ok           boolean,
    error        text CHECK (char_length(error) <= 500)
);

GRANT SELECT, INSERT, UPDATE ON ops.feed_posts TO pintt_notifier;
GRANT SELECT ON ops.feed_tests TO pintt_notifier;
GRANT UPDATE (done_at, ok, error) ON ops.feed_tests TO pintt_notifier;
GRANT SELECT ON ops.feed_posts TO pintt_admin;
GRANT SELECT, INSERT ON ops.feed_tests TO pintt_admin;

-- 頻道的憑證（機器人 token、頻道 ID、Webhook 網址）只有 notifier 讀得到
CREATE POLICY notifier_feed ON config.secrets FOR SELECT TO pintt_notifier USING (key LIKE 'feed.%');
