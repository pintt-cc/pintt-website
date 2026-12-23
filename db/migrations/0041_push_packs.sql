-- 0041：推文封存層
--
-- 停止觀察的文章（以及好幾天後才會再查的文章）推文不會再變，改成「一篇一包」存在 archive.push_packs：
-- 推文內容是 lz4 壓縮的 jsonb 陣列，IP 密文另存一個陣列，users 記這篇有哪些推文 ID（GIN 索引，刪除申請用）。
-- 實測約省 7 成空間。
--
-- 原則：
-- - 讀：一律透過 archive.all_pushes（推文表 ∪ 封存包展開），欄位與 archive.pushes 完全相同。
--   pub.pushes／mem.pushes 改讀它，公開站、會員、後台的畫面不變。
-- - 寫：任何要改推文的地方先 unpack（把那篇／那個 ID 的封存包還原回推文表），再照原本的邏輯改；
--   爬蟲複查前、後台遮蔽、刪除申請的套用與還原都這樣做。之後由爬蟲的背景工作重新封存。
-- - 還原必須和封存前一模一樣：時間存到微秒（整數），push_hash 用和爬蟲相同的算法重算。

CREATE TABLE archive.push_packs (
    article_id bigint PRIMARY KEY REFERENCES archive.articles (id) ON DELETE CASCADE,
    -- [{o: ord, n: occurrence, t: tag, u: user_id, c: content, tt: time_text, f/l: first/last_seen_at（微秒）,
    --   fw: forwarded（只在 true 時有）, ma/mn/mb/mr: 遮蔽時間（微秒）／說明／管理員／規則}]，依 ord, occurrence 排序
    pushes     jsonb COMPRESSION lz4 NOT NULL,
    ips        bytea[] COMPRESSION lz4,       -- 與 pushes 同順序的 ip_enc；整篇都沒有 IP 時為 NULL
    users      text[] NOT NULL,               -- lower(user_id) 去重
    n          integer NOT NULL,
    packed_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX push_packs_users ON archive.push_packs USING gin (users);

-- 時間 ↔ 微秒整數（整數運算，來回不失真）
CREATE FUNCTION archive.ts_micros(t timestamptz) RETURNS bigint
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT (extract(epoch FROM date_trunc('second', t))::bigint * 1000000) + extract(microseconds FROM t)::bigint % 1000000
$$;
CREATE FUNCTION archive.micros_ts(v bigint) RETURNS timestamptz
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT to_timestamp(div(v, 1000000)) + (mod(v, 1000000) * interval '1 microsecond')
$$;

-- 封存包 → 推文列（欄位順序與 archive.pushes 相同）。可被內嵌（純 SQL、STABLE、不設 search_path），
-- 所以 all_pushes 依 article_id 查詢時只會展開那一篇。
CREATE FUNCTION archive.unpacked(k archive.push_packs) RETURNS SETOF archive.pushes
LANGUAGE sql STABLE AS $$
    SELECT k.article_id,
           sha256(convert_to((e->>'t') || chr(31) || (e->>'u') || chr(31) || (e->>'c') || chr(31) || (e->>'tt'), 'UTF8')),
           (e->>'n')::integer,
           (e->>'o')::integer,
           e->>'t', e->>'u', e->>'c', e->>'tt',
           k.ips[x.i],
           archive.micros_ts((e->>'f')::bigint),
           archive.micros_ts((e->>'l')::bigint),
           archive.micros_ts((e->>'ma')::bigint),
           e->>'mn',
           (e->>'mb')::integer,
           (e->>'mr')::bigint,
           coalesce((e->>'fw')::boolean, false)
      FROM jsonb_array_elements(k.pushes) WITH ORDINALITY AS x(e, i)
$$;

CREATE VIEW archive.all_pushes AS
SELECT * FROM archive.pushes
UNION ALL
SELECT u.* FROM archive.push_packs k CROSS JOIN LATERAL archive.unpacked(k) u;

-- 封存一篇：推文表裡這篇的推文 → 一包。回傳封存的推文數（0 = 沒有可封存的）。
CREATE FUNCTION archive.pack_pushes(p_article bigint) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
DECLARE
    n integer;
BEGIN
    PERFORM 1 FROM archive.articles WHERE id = p_article FOR UPDATE;
    -- 已經有一包（不該發生）：先合併回推文表，再整篇重新封存
    PERFORM archive.unpack_pushes(p_article);
    INSERT INTO archive.push_packs (article_id, pushes, ips, users, n)
    SELECT p_article,
           jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
               'o', ord, 'n', occurrence, 't', tag, 'u', user_id, 'c', content, 'tt', time_text,
               'f', archive.ts_micros(first_seen_at), 'l', archive.ts_micros(last_seen_at),
               'fw', CASE WHEN forwarded THEN true END,
               'ma', archive.ts_micros(masked_at), 'mn', mask_note, 'mb', masked_by, 'mr', mask_rule_id))
               ORDER BY ord, occurrence, push_hash),
           CASE WHEN count(ip_enc) > 0 THEN array_agg(ip_enc ORDER BY ord, occurrence, push_hash) END,
           array_agg(DISTINCT lower(user_id)),
           count(*)
      FROM archive.pushes WHERE article_id = p_article
    HAVING count(*) > 0;
    GET DIAGNOSTICS n = ROW_COUNT;
    IF n = 0 THEN
        RETURN 0;
    END IF;
    DELETE FROM archive.pushes WHERE article_id = p_article;
    GET DIAGNOSTICS n = ROW_COUNT;
    RETURN n;
END $$;

-- 還原一篇：封存包 → 推文表。回傳還原的推文數（0 = 這篇沒有封存）。
CREATE FUNCTION archive.unpack_pushes(p_article bigint) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
DECLARE
    k archive.push_packs%ROWTYPE;
    n integer;
BEGIN
    DELETE FROM archive.push_packs WHERE article_id = p_article RETURNING * INTO k;
    IF NOT FOUND THEN
        RETURN 0;
    END IF;
    INSERT INTO archive.pushes SELECT * FROM archive.unpacked(k);
    GET DIAGNOSTICS n = ROW_COUNT;
    RETURN n;
END $$;

-- 還原某個 PTT ID 出現過的所有封存包（全站遮蔽規則、刪除申請用）。回傳還原的篇數。
CREATE FUNCTION archive.unpack_user(p_user text) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
DECLARE
    a bigint;
    n integer := 0;
BEGIN
    FOR a IN SELECT article_id FROM archive.push_packs WHERE users @> ARRAY[lower(p_user)] ORDER BY article_id LOOP
        PERFORM archive.unpack_pushes(a);
        n := n + 1;
    END LOOP;
    RETURN n;
END $$;

-- 背景封存：已擷取、停止觀察（或 3 天以上才會再查）、最近 1 小時沒動過、推文還在推文表的文章，一次最多 p_limit 篇。
CREATE FUNCTION archive.pack_frozen(p_limit integer) RETURNS TABLE (articles integer, pushes integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
DECLARE
    a bigint;
BEGIN
    articles := 0;
    pushes := 0;
    FOR a IN
        SELECT x.id FROM archive.articles x
         WHERE x.captured_at IS NOT NULL
           AND (x.next_check_at IS NULL OR x.next_check_at > now() + interval '3 days')
           AND coalesce(x.last_fetched_at, x.captured_at) < now() - interval '1 hour'
           AND EXISTS (SELECT 1 FROM archive.pushes p WHERE p.article_id = x.id)
         ORDER BY x.id
         LIMIT least(greatest(p_limit, 1), 1000)
    LOOP
        pushes := pushes + archive.pack_pushes(a);
        articles := articles + 1;
    END LOOP;
    RETURN NEXT;
END $$;

-- 某條遮蔽規則遮了幾則推文（推文表＋封存包）
CREATE FUNCTION archive.rule_masked_count(p_rule bigint) RETURNS bigint
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
    SELECT (SELECT count(*) FROM archive.pushes WHERE mask_rule_id = p_rule)
         + coalesce((SELECT count(*) FROM archive.push_packs k CROSS JOIN LATERAL jsonb_array_elements(k.pushes) e
                      WHERE k.users @> ARRAY[(SELECT lower(user_id) FROM archive.mask_rules WHERE id = p_rule)]
                        AND (e->>'mr')::bigint = p_rule), 0)
$$;

REVOKE ALL ON FUNCTION archive.pack_pushes(bigint), archive.unpack_pushes(bigint), archive.unpack_user(text),
    archive.pack_frozen(integer), archive.rule_masked_count(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION archive.unpack_pushes(bigint), archive.pack_frozen(integer) TO pintt_crawler;
GRANT EXECUTE ON FUNCTION archive.unpack_pushes(bigint), archive.unpack_user(text), archive.rule_masked_count(bigint) TO pintt_admin;
GRANT SELECT ON archive.all_pushes TO pintt_admin;
GRANT SELECT, DELETE ON archive.push_packs TO pintt_admin;

-- ---------- 公開站／會員的推文視圖改讀 all_pushes（欄位不變） ----------
CREATE OR REPLACE VIEW pub.pushes WITH (security_barrier = true) AS
SELECT p.article_id, p.ord, btrim(p.tag) AS tag,
       CASE WHEN p.masked_at IS NULL THEN p.user_id END AS user_id,
       CASE WHEN p.masked_at IS NULL THEN p.content END AS content,
       p.time_text, p.masked_at IS NOT NULL AS masked
  FROM archive.all_pushes p
  JOIN pub.articles a ON a.id = p.article_id
  JOIN archive.articles x ON x.id = p.article_id
 WHERE p.last_seen_at >= x.last_fetched_at AND NOT p.forwarded;

CREATE OR REPLACE VIEW mem.pushes WITH (security_barrier = true) AS
SELECT p.article_id, p.ord, btrim(p.tag) AS tag,
       CASE WHEN p.masked_at IS NULL THEN p.user_id END AS user_id,
       CASE WHEN p.masked_at IS NULL THEN p.content END AS content,
       p.time_text, p.masked_at IS NOT NULL AS masked
  FROM archive.all_pushes p
  JOIN archive.articles x ON x.id = p.article_id
 WHERE p.last_seen_at >= x.last_fetched_at AND NOT p.forwarded
   AND x.state = ANY (ARRAY['watching', 'public', 'deleted']::archive.article_state[]);

-- ---------- 刪除申請：先還原相關封存包，再照原本的邏輯 ----------
CREATE OR REPLACE FUNCTION requests.find_user(p_user text, p_article bigint)
RETURNS TABLE (user_id text, pushes bigint, articles bigint)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
    WITH p AS (
        SELECT x.user_id FROM archive.pushes x
         WHERE lower(x.user_id) = lower(p_user) AND (p_article IS NULL OR x.article_id = p_article)
        UNION ALL
        SELECT e->>'u' FROM archive.push_packs k CROSS JOIN LATERAL jsonb_array_elements(k.pushes) e
         WHERE k.users @> ARRAY[lower(p_user)] AND (p_article IS NULL OR k.article_id = p_article)
           AND lower(e->>'u') = lower(p_user)
    ), a AS (
        SELECT x.index_author FROM archive.articles x
         WHERE p_article IS NULL AND lower(x.index_author) = lower(p_user) AND x.state <> 'purged'
    )
    SELECT coalesce((SELECT user_id FROM p LIMIT 1), (SELECT index_author FROM a LIMIT 1), p_user),
           (SELECT count(*) FROM p), (SELECT count(*) FROM a)
$$;

CREATE OR REPLACE FUNCTION requests.apply(p_case bigint, p_actor integer) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive, requests AS $$
DECLARE
    c       requests.cases%ROWTYPE;
    rid     bigint;
    created boolean := false;
    hid     boolean := false;
    hide    boolean := false;
    n       integer;
    note    text := '線上申請 #' || p_case;
BEGIN
    SELECT * INTO c FROM requests.cases WHERE id = p_case FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'request % not found', p_case; END IF;
    IF c.applied_at IS NOT NULL THEN RETURN; END IF;
    IF session_user = 'pintt_member' AND (c.mode <> 'instant' OR c.email_verified_at IS NULL OR p_actor IS NOT NULL) THEN
        RAISE EXCEPTION 'request % cannot be applied by member service', p_case;
    END IF;

    IF c.kind = 'article' THEN
        UPDATE archive.articles SET public_hidden = true
         WHERE id = c.article_id AND NOT public_hidden AND state <> 'purged';
        GET DIAGNOSTICS n = ROW_COUNT;
        hid := n > 0;
    ELSE
        SELECT id INTO rid FROM archive.mask_rules
         WHERE user_id = c.ptt_user
           AND article_id IS NOT DISTINCT FROM (CASE WHEN c.kind = 'pushes' THEN c.article_id END);
        IF rid IS NULL THEN
            INSERT INTO archive.mask_rules (user_id, article_id, note, created_by, hide_articles)
            VALUES (c.ptt_user, CASE WHEN c.kind = 'pushes' THEN c.article_id END, note, p_actor, c.kind = 'user')
            RETURNING id INTO rid;
            created := true;
        ELSIF c.kind = 'user' THEN
            UPDATE archive.mask_rules SET hide_articles = true WHERE id = rid AND NOT hide_articles;
            GET DIAGNOSTICS n = ROW_COUNT;
            hide := n > 0;
        END IF;
        IF c.kind = 'user' THEN
            PERFORM archive.unpack_user(c.ptt_user);
        ELSE
            PERFORM archive.unpack_pushes(c.article_id);
        END IF;
        UPDATE archive.pushes
           SET masked_at = now(), mask_note = note, masked_by = p_actor, mask_rule_id = rid
         WHERE user_id = c.ptt_user AND (c.kind = 'user' OR article_id = c.article_id) AND masked_at IS NULL;
    END IF;

    UPDATE requests.cases
       SET applied_at = now(), applied_hidden = hid, applied_rule_id = rid,
           applied_rule_created = created, applied_hide_articles = hide OR (created AND c.kind = 'user')
     WHERE id = p_case;
END $$;

CREATE OR REPLACE FUNCTION requests.revert(p_case bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive, requests AS $$
DECLARE
    c requests.cases%ROWTYPE;
    r archive.mask_rules%ROWTYPE;
BEGIN
    SELECT * INTO c FROM requests.cases WHERE id = p_case FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'request % not found', p_case; END IF;
    IF c.applied_at IS NULL THEN RETURN; END IF;

    IF c.applied_hidden THEN
        UPDATE archive.articles SET public_hidden = false WHERE id = c.article_id;
    END IF;
    IF c.applied_rule_id IS NOT NULL THEN
        SELECT * INTO r FROM archive.mask_rules WHERE id = c.applied_rule_id;
        IF FOUND AND c.applied_rule_created THEN
            PERFORM archive.unpack_user(r.user_id);
            -- 跟後台刪除規則相同：解除這條規則遮的推文，其他仍有效的規則重新套用
            UPDATE archive.pushes SET masked_at = NULL, mask_note = NULL, masked_by = NULL, mask_rule_id = NULL
             WHERE mask_rule_id = r.id;
            DELETE FROM archive.mask_rules WHERE id = r.id;
            UPDATE archive.pushes p
               SET masked_at = now(), mask_note = o.note, masked_by = o.created_by, mask_rule_id = o.id
              FROM archive.mask_rules o
             WHERE p.masked_at IS NULL AND p.user_id = r.user_id AND o.user_id = r.user_id
               AND (o.article_id IS NULL OR o.article_id = p.article_id);
        ELSIF FOUND AND c.applied_hide_articles THEN
            UPDATE archive.mask_rules SET hide_articles = false WHERE id = r.id;
        END IF;
    END IF;

    UPDATE requests.cases
       SET applied_at = NULL, applied_hidden = false, applied_rule_id = NULL,
           applied_rule_created = false, applied_hide_articles = false
     WHERE id = p_case;
END $$;
