-- 0069：討論串（原文與 Re: 回覆）與推文重點（2026-12-22）
--
-- 一、討論串鍵：同看板、標題去掉開頭的 Re:／Fw: 後相同的文章是同一串。
--   PTT 的標題有長度上限，回文多了「Re: 」所以會比原文早 4 格被切掉；
--   只比前 38 格寬（中文 2、英數 1），原文和回文才對得起來。空白不算、英文不分大小寫。
CREATE FUNCTION archive.thread_key(t text) RETURNS text LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS $$
DECLARE
    s text;
    c text;
    w int := 0;
    n int := 0;
BEGIN
    IF t IS NULL THEN
        RETURN NULL;
    END IF;
    s := lower(regexp_replace(regexp_replace(t, '^\s*((Re|Fw|R)\s*[:：]\s*)+', '', 'i'), '\s+', '', 'g'));
    IF s = '' THEN
        RETURN NULL;
    END IF;
    WHILE n < length(s) LOOP
        c := substr(s, n + 1, 1);
        w := w + CASE WHEN ascii(c) < 128 THEN 1 ELSE 2 END;
        EXIT WHEN w > 38;
        n := n + 1;
    END LOOP;
    RETURN left(s, n);
END $$;

-- 二、推文重點（「鄉民怎麼說」）：Claude 整理爆文推文的主要看法，文章頁顯示。每篇一筆。
CREATE TABLE seo.push_digests (
    -- 不設外鍵（建外鍵要鎖 archive.articles，會和爬蟲互卡）；文章不在了的由 pintt-seo 每小時清掉
    article_id bigint PRIMARY KEY,
    digest     jsonb,
    model      text NOT NULL,
    pushes     integer NOT NULL,
    error      text,
    created_at timestamptz NOT NULL DEFAULT now()
);
GRANT SELECT, INSERT, UPDATE, DELETE ON seo.push_digests TO pintt_seo;
GRANT SELECT ON seo.push_digests TO pintt_admin;
-- 整理時讀公開的推文（已套用遮蔽）
GRANT SELECT ON pub.pushes TO pintt_seo;

-- 公開站：只給公開文章的（文章下架、隱藏，重點也跟著不顯示）
CREATE VIEW pub.push_digests WITH (security_barrier = true) AS
SELECT d.article_id, d.digest, d.created_at
  FROM seo.push_digests d
  JOIN pub.articles a ON a.id = d.article_id
 WHERE d.digest IS NOT NULL;
GRANT SELECT ON pub.push_digests TO pintt_public;

-- 三、討論串索引放最後：建索引期間擋寫入（爬蟲稍等約 1 秒），不擋讀取
CREATE INDEX articles_thread ON archive.articles (board_id, archive.thread_key(COALESCE(title, index_title)), posted_ts);
