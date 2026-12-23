-- 0034：轉錄文（Fw:）裡從原文複製過來的推文，不算這篇的推文。
-- PTT 轉錄時把原文連同推文整篇複製，最後加一行「※ 轉錄者:」；那行之前的推文都是原文的。
-- 爬蟲之後不再存這些推文；這裡處理已經存下來的：標記 forwarded（不刪除），公開／會員 view 不顯示，
-- 重新計算推噓數，沒達到爆文門檻的轉錄文取消爆文。
ALTER TABLE archive.pushes ADD COLUMN forwarded boolean NOT NULL DEFAULT false;

CREATE OR REPLACE VIEW pub.pushes WITH (security_barrier = true) AS
SELECT p.article_id, p.ord, btrim(p.tag) AS tag,
       CASE WHEN p.masked_at IS NULL THEN p.user_id END AS user_id,
       CASE WHEN p.masked_at IS NULL THEN p.content END AS content,
       p.time_text, p.masked_at IS NOT NULL AS masked
  FROM archive.pushes p
  JOIN pub.articles a ON a.id = p.article_id
  JOIN archive.articles x ON x.id = p.article_id
 WHERE p.last_seen_at >= x.last_fetched_at AND NOT p.forwarded;

CREATE OR REPLACE VIEW mem.pushes WITH (security_barrier = true) AS
SELECT p.article_id, p.ord, btrim(p.tag) AS tag,
       CASE WHEN p.masked_at IS NULL THEN p.user_id END AS user_id,
       CASE WHEN p.masked_at IS NULL THEN p.content END AS content,
       p.time_text, p.masked_at IS NOT NULL AS masked
  FROM archive.pushes p
  JOIN archive.articles x ON x.id = p.article_id
 WHERE p.last_seen_at >= x.last_fetched_at AND NOT p.forwarded
   AND x.state = ANY (ARRAY['watching', 'public', 'deleted']::archive.article_state[]);

-- 已存的轉錄文：和爬蟲相同的規則（見 crawler/src/ptt.rs 的 drop_forwarded_pushes）
DO $$
DECLARE
    r record;
    lines text[];
    out text[];
    m text[];
    fw int;
    n int;
    i int;
    body text;
    threshold int := coalesce((SELECT (value #>> '{}')::int FROM config.settings WHERE key = 'crawler.hot_threshold'), 100);
BEGIN
    FOR r IN SELECT id, latest_body FROM archive.articles WHERE latest_body LIKE '%※ 轉錄者:%' LOOP
        lines := string_to_array(r.latest_body, E'\n');
        fw := 0;
        FOR i IN REVERSE array_length(lines, 1)..1 LOOP
            IF starts_with(lines[i], '※ 轉錄者:') THEN fw := i; EXIT; END IF;
        END LOOP;
        CONTINUE WHEN fw = 0;
        -- 轉錄者那行之前的最後一個推文標記 = 原文有幾則推文
        n := 0;
        FOR i IN REVERSE fw - 1..1 LOOP
            m := regexp_match(lines[i], '^⟦push:(\d+)⟧$');
            IF m IS NOT NULL THEN n := m[1]::int; EXIT; END IF;
        END LOOP;
        CONTINUE WHEN n = 0;

        out := '{}';
        FOR i IN 1..array_length(lines, 1) LOOP
            m := regexp_match(lines[i], '^⟦push:(\d+)⟧$');
            IF m IS NULL THEN
                out := out || lines[i];
            ELSIF i > fw AND m[1]::int > n THEN
                out := out || ('⟦push:' || (m[1]::int - n) || '⟧');
            END IF;
        END LOOP;
        body := array_to_string(out, E'\n');

        UPDATE archive.pushes SET forwarded = true WHERE article_id = r.id AND ord < n;
        UPDATE archive.pushes SET ord = ord - n WHERE article_id = r.id AND ord >= n;
        UPDATE archive.articles x
           SET latest_body = body,
               latest_sha256 = sha256(convert_to(body, 'UTF8')),
               push_up = c.up, push_down = c.down, push_arrow = c.total - c.up - c.down,
               net_push = c.up - c.down,
               hot_at = CASE WHEN c.up - c.down < threshold THEN NULL ELSE x.hot_at END
          FROM (SELECT count(*) FILTER (WHERE btrim(p.tag) = '推') AS up,
                       count(*) FILTER (WHERE btrim(p.tag) = '噓') AS down,
                       count(*) AS total
                  FROM archive.pushes p JOIN archive.articles a ON a.id = p.article_id
                 WHERE p.article_id = r.id AND NOT p.forwarded AND p.last_seen_at >= a.last_fetched_at) c
         WHERE x.id = r.id;
    END LOOP;
END $$;
