-- 0066：修復被 PTT 截斷的標題（2026-12-21）
-- PTT 標題有長度上限（約 45 個半形字寬），新聞標題常被切掉，例如「[新聞] 芬蘭法院開第一槍　民眾受騙案銀行須「連」。
-- 內文開頭通常有完整標題（新聞格式的「3.完整新聞標題:」下一行），就用那一行補完整。
-- - 只看寬度接近上限（≥ 40）的標題：短標題本來就是完整的，內文第一行常常只是「標題再多說一點」
-- - 內文前 60 行裡，去掉空白後「以原標題開頭、比原標題長」的第一行；推文、引言（: ）、系統行（※）、標記（⟦）不算
-- - 補上的部分只取到第一個逗號或句號，最多 40 字（內文第一行常把標題接成一整句話）
-- - 原標題保留在 title；修好的存在 title_full，網站（pub／mem.articles）顯示 coalesce(title_full, title)
-- - 由觸發器在寫入標題或內文時算好；內文被冷儲存清掉（latest_body 變 NULL）時保留原本算好的

-- 先鎖兩個 view 再改表：讀者是先 view 再表，反過來鎖會死結（整段約 3 秒，期間網站讀文章會稍等）
LOCK TABLE pub.articles, mem.articles IN ACCESS EXCLUSIVE MODE;

ALTER TABLE archive.articles ADD COLUMN title_full text;

CREATE FUNCTION archive.title_width(t text) RETURNS int LANGUAGE sql IMMUTABLE PARALLEL SAFE AS
$$ SELECT length(t) + length(regexp_replace(t, '[\x01-\x7F]', '', 'g')) $$;

CREATE FUNCTION archive.full_title(t text, body text) RETURNS text LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS $$
DECLARE
    prefix text;
    core text;
    k text;
    l text;
    ext text;
    i int;
    seen int;
BEGIN
    IF t IS NULL OR body IS NULL OR archive.title_width(t) < 40 THEN
        RETURN NULL;
    END IF;
    prefix := coalesce(substring(t FROM '^((?:Re: |Fw: )?\[[^]]*\] ?)'), '');
    core := substr(t, length(prefix) + 1);
    k := regexp_replace(core, '\s', '', 'g');
    IF length(k) < 6 THEN
        RETURN NULL;
    END IF;
    FOREACH l IN ARRAY (string_to_array(body, E'\n'))[1:60] LOOP
        l := regexp_replace(l, '^\s+|\s+$', '', 'g');
        CONTINUE WHEN l = '' OR l ~ '^(推|噓|→|※|:|＞|>|⟦|◆)' OR length(l) > 160;
        CONTINUE WHEN NOT starts_with(regexp_replace(l, '\s', '', 'g'), k);
        -- 跳過內文裡對應原標題的那段（不算空白），剩下的是被切掉的部分
        seen := 0;
        i := 0;
        WHILE seen < length(k) LOOP
            i := i + 1;
            IF substr(l, i, 1) !~ '\s' THEN
                seen := seen + 1;
            END IF;
        END LOOP;
        -- 內文常把標題接成一句話：只取到第一個逗號或句號；太長就不是標題
        ext := substring(substr(l, i + 1) FROM '^[^，。,]*');
        ext := regexp_replace(ext, '[\s:：]+$', '');
        IF ext = '' OR length(ext) > 40 THEN
            RETURN NULL;
        END IF;
        RETURN left(t || ext, 200);
    END LOOP;
    RETURN NULL;
END $$;

CREATE FUNCTION archive.set_title_full() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.latest_body IS NULL AND TG_OP = 'UPDATE' AND NEW.title IS NOT DISTINCT FROM OLD.title THEN
        RETURN NEW;
    END IF;
    NEW.title_full := archive.full_title(NEW.title, NEW.latest_body);
    RETURN NEW;
END $$;

CREATE TRIGGER articles_title_full BEFORE INSERT OR UPDATE OF title, latest_body ON archive.articles
    FOR EACH ROW EXECUTE FUNCTION archive.set_title_full();

-- 現有文章（還有內文的）
UPDATE archive.articles a SET title_full = x.f
  FROM (SELECT id, archive.full_title(title, latest_body) AS f FROM archive.articles
         WHERE latest_body IS NOT NULL AND title IS NOT NULL AND archive.title_width(title) >= 40) x
 WHERE a.id = x.id AND x.f IS NOT NULL;

CREATE OR REPLACE VIEW pub.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       coalesce(b.title, b.name) AS board_title,
       a.ptt_id,
       'https://www.ptt.cc/bbs/' || b.name || '/' || a.ptt_id || '.html' AS source_url,
       coalesce(a.author, a.index_author) AS author,
       coalesce(a.title_full, a.title, a.index_title) AS title,
       a.posted_ts,
       a.published_at,
       a.hot_at,
       a.net_push,
       a.push_up,
       a.push_down,
       a.push_arrow,
       a.ptt_deleted_at IS NOT NULL AS deleted_on_ptt,
       a.last_fetched_at,
       a.state = 'public' AS published,
       regexp_replace(a.latest_body, '⟦ip:\d+⟧', '(隱藏)', 'g') AS body,
       a.hot_at IS NOT NULL AS hot
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE (a.hot_at IS NOT NULL OR a.net_push > 5)
   AND NOT a.public_hidden
   AND a.latest_body IS NOT NULL
   AND (a.backfill_at IS NULL OR a.ptt_deleted_at IS NULL OR a.ptt_delete_reason = 'expired')
   AND (a.state = 'public' OR (a.state = 'watching' AND a.ptt_deleted_at IS NULL))
   AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                    WHERE r.article_id IS NULL AND r.hide_articles
                      AND lower(r.user_id) = lower(a.index_author));

CREATE OR REPLACE VIEW mem.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       coalesce(b.title, b.name) AS board_title,
       a.ptt_id,
       'https://www.ptt.cc/bbs/' || b.name || '/' || a.ptt_id || '.html' AS source_url,
       coalesce(a.author, a.index_author) AS author,
       coalesce(a.title_full, a.title, a.index_title) AS title,
       a.posted_ts,
       a.hot_at,
       a.net_push,
       a.push_up,
       a.push_down,
       a.push_arrow,
       a.ptt_deleted_at IS NOT NULL AS deleted_on_ptt,
       a.last_fetched_at,
       a.state = 'public' AS published,
       (a.hot_at IS NOT NULL OR a.net_push > 5) AND NOT a.public_hidden AND a.latest_body IS NOT NULL
         AND (a.backfill_at IS NULL OR a.ptt_deleted_at IS NULL OR a.ptt_delete_reason = 'expired')
         AND (a.state = 'public' OR (a.state = 'watching' AND a.ptt_deleted_at IS NULL)) AS is_public_hot,
       CASE WHEN a.ptt_deleted_at IS NULL AND a.state = 'watching' THEN 'alive_new'
            WHEN a.ptt_deleted_at IS NULL THEN 'alive_old'
            WHEN a.ptt_delete_reason = 'expired' THEN 'del_expired'
            WHEN a.ptt_delete_reason = 'self' THEN 'del_self'
            WHEN a.ptt_delete_reason = 'moderator' THEN 'del_mod'
            ELSE 'del_unknown' END AS category,
       regexp_replace(a.latest_body, '⟦ip:\d+⟧', '(隱藏)', 'g') AS body
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE a.state = ANY (ARRAY['watching', 'public', 'deleted']::archive.article_state[])
   AND a.captured_at IS NOT NULL
   AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                    WHERE r.article_id IS NULL AND r.hide_articles
                      AND lower(r.user_id) = lower(a.index_author));
