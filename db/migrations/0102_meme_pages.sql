-- 0102：梗圖頁。同一張梗圖（不同圖床、不同大小）併成一組，一組一個固定網址 /meme/<編號>；
-- AI 讀出圖上的文字、取標題；離開「最近一個月」後頁面仍保留。

-- ===== 一、分組 =====
CREATE TABLE archive.meme_groups (
    id          integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    created_at  timestamptz NOT NULL DEFAULT now(),
    merged_into integer REFERENCES archive.meme_groups(id),      -- 併進別組：舊網址轉到這一組（一定指向最後那組）
    ocr_text    text CHECK (char_length(ocr_text) <= 1000),
    title       text CHECK (char_length(title) <= 60),
    description text CHECK (char_length(description) <= 200),
    tags        text[] NOT NULL DEFAULT '{}',
    flag        text NOT NULL DEFAULT 'none' CHECK (flag IN ('none', 'sexual', 'private', 'gore', 'hate')),
    model       text,
    read_at     timestamptz,
    read_fails  integer NOT NULL DEFAULT 0,
    read_error  text
);
CREATE INDEX meme_groups_merged ON archive.meme_groups (merged_into) WHERE merged_into IS NOT NULL;

-- archive.memes 改成「組員」：一張圖屬於哪一組。上過牆就保留，不再隨 31 天的範圍刪掉
ALTER TABLE archive.memes ADD COLUMN group_id integer REFERENCES archive.meme_groups(id),
                          ADD COLUMN detached boolean NOT NULL DEFAULT false;   -- 後台拆出來的：不再自動併組
DO $$
DECLARE r record; g integer;
BEGIN
    FOR r IN SELECT sha256, added_at FROM archive.memes ORDER BY added_at, sha256 LOOP
        INSERT INTO archive.meme_groups (created_at) VALUES (r.added_at) RETURNING id INTO g;
        UPDATE archive.memes SET group_id = g WHERE sha256 = r.sha256;
    END LOOP;
END $$;
ALTER TABLE archive.memes ALTER COLUMN group_id SET NOT NULL;
CREATE INDEX memes_group ON archive.memes (group_id);

-- AI 看過的組合（a < b），看過就不再問
CREATE TABLE archive.meme_pairs (
    a          integer NOT NULL REFERENCES archive.meme_groups(id),
    b          integer NOT NULL REFERENCES archive.meme_groups(id),
    same       boolean NOT NULL,
    checked_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (a, b), CHECK (a < b)
);

-- 兩組併成一組：留編號小的（網址比較早出現），回傳留下的編號
CREATE FUNCTION archive.merge_memes(p_a integer, p_b integer) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE a integer; b integer; k archive.meme_groups; d archive.meme_groups;
BEGIN
    SELECT coalesce(merged_into, id) INTO a FROM archive.meme_groups WHERE id = p_a;
    SELECT coalesce(merged_into, id) INTO b FROM archive.meme_groups WHERE id = p_b;
    IF a IS NULL OR b IS NULL OR a = b THEN RETURN a; END IF;
    SELECT * INTO k FROM archive.meme_groups WHERE id = least(a, b) FOR UPDATE;
    SELECT * INTO d FROM archive.meme_groups WHERE id = greatest(a, b) FOR UPDATE;
    UPDATE archive.memes SET group_id = k.id WHERE group_id = d.id;
    UPDATE archive.meme_groups SET merged_into = k.id WHERE id = d.id OR merged_into = d.id;
    IF k.read_at IS NULL AND d.read_at IS NOT NULL THEN
        UPDATE archive.meme_groups SET ocr_text = d.ocr_text, title = d.title, description = d.description, tags = d.tags,
               flag = d.flag, model = d.model, read_at = d.read_at WHERE id = k.id;
    ELSIF k.flag = 'none' AND d.flag <> 'none' THEN
        UPDATE archive.meme_groups SET flag = d.flag WHERE id = k.id;
    END IF;
    RETURN k.id;
END $$;
REVOKE ALL ON FUNCTION archive.merge_memes(integer, integer) FROM PUBLIC;

-- 圖片備份去重時（兩個檔案併成一個）：組員與使用紀錄跟著搬到留下的那張，頁面網址不變
CREATE FUNCTION archive.move_meme(p_from bytea, p_into bytea) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE g integer; h integer;
BEGIN
    SELECT group_id INTO g FROM archive.memes WHERE sha256 = p_from;
    IF g IS NULL THEN RETURN; END IF;
    INSERT INTO archive.memes (sha256, added_at, group_id, detached)
    SELECT p_into, added_at, group_id, detached FROM archive.memes WHERE sha256 = p_from ON CONFLICT DO NOTHING;
    SELECT group_id INTO h FROM archive.memes WHERE sha256 = p_into;
    IF h <> g THEN PERFORM archive.merge_memes(g, h); END IF;
    INSERT INTO archive.meme_uses (sha256, article_id, push_hash, occurrence, url)
    SELECT p_into, article_id, push_hash, occurrence, url FROM archive.meme_uses WHERE sha256 = p_from ON CONFLICT DO NOTHING;
    INSERT INTO archive.meme_hidden (sha256, hidden_at, hidden_by, note)
    SELECT p_into, hidden_at, hidden_by, note FROM archive.meme_hidden WHERE sha256 = p_from ON CONFLICT DO NOTHING;
END $$;
REVOKE ALL ON FUNCTION archive.move_meme(bytea, bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION archive.move_meme(bytea, bytea) TO pintt_imager;

-- 期間內公開文章裡的圖片連結（不含縮圖太小的）
CREATE FUNCTION archive.meme_links_since(p_since timestamptz, p_exclude text[])
RETURNS TABLE (article_id bigint, url text, shown text, sha bytea) LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT l.article_id, l.url, coalesce(s.direct_url, l.url), s.image_sha256
      FROM archive.article_links l
      JOIN archive.image_sources s ON s.url = l.url AND s.variant = 'std' AND s.status = 'stored'
      JOIN archive.images im ON im.sha256 = s.image_sha256 AND im.width >= 120 AND im.height >= 90
      JOIN pub.articles a ON a.id = l.article_id
     WHERE a.posted_ts > p_since
       AND NOT (lower(a.board) = ANY (p_exclude))
       AND s.host NOT IN ('youtu.be', 'youtube.com', 'www.youtube.com', 'm.youtube.com', 'i.ytimg.com');
$$;
-- 給 imager 比對畫面用：每張圖的指紋
CREATE FUNCTION archive.meme_candidates(p_since timestamptz, p_exclude text[])
RETURNS TABLE (sha256 bytea, dhash bigint, width integer, height integer) LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT im.sha256, im.fp_dhash, im.width, im.height
      FROM archive.images im
     WHERE (im.sha256 IN (SELECT sha FROM archive.meme_links_since(p_since, p_exclude)) OR im.sha256 IN (SELECT m.sha256 FROM archive.memes m))
       AND im.fp_dhash IS NOT NULL AND length(im.fp_thumb) = 1024
       AND NOT EXISTS (SELECT 1 FROM archive.memes m WHERE m.sha256 = im.sha256 AND m.detached);
$$;
REVOKE ALL ON FUNCTION archive.meme_links_since(timestamptz, text[]), archive.meme_candidates(timestamptz, text[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION archive.meme_candidates(timestamptz, text[]) TO pintt_imager;

-- 重算：p_sha[i] 屬於第 p_set[i] 堆（imager 依指紋分好、畫面幾乎一樣的圖；沒有同伴的不用傳）。
-- 門檻看整組：同一張圖分散在不同圖床也能達標。
DROP FUNCTION archive.refresh_memes(timestamptz, text[], integer, integer);
CREATE FUNCTION archive.refresh_memes(p_since timestamptz, p_exclude text[], p_min_articles integer, p_min_users integer,
                                      p_sha bytea[], p_set integer[])
RETURNS integer LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE r record; g integer; n integer;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('archive.memes', 0));
    CREATE TEMP TABLE meme_set ON COMMIT DROP AS
    SELECT t.sha, min(t.n) AS set_no FROM unnest(p_sha, p_set) AS t(sha, n)
     WHERE NOT EXISTS (SELECT 1 FROM archive.memes m WHERE m.sha256 = t.sha AND m.detached) GROUP BY t.sha;
    -- 同一堆裡已經有好幾組：併起來
    FOR r IN SELECT DISTINCT s.set_no, min(m.group_id) OVER (PARTITION BY s.set_no) AS keep, m.group_id
               FROM pg_temp.meme_set s JOIN archive.memes m ON m.sha256 = s.sha LOOP
        IF r.group_id <> r.keep THEN PERFORM archive.merge_memes(r.keep, r.group_id); END IF;
    END LOOP;

    CREATE TEMP TABLE meme_l ON COMMIT DROP AS
    SELECT l.*, coalesce('g' || coalesce(m.group_id, sg.group_id), 's' || s.set_no, 'x' || encode(l.sha, 'hex')) AS k
      FROM archive.meme_links_since(p_since, p_exclude) l
      LEFT JOIN archive.memes m ON m.sha256 = l.sha
      LEFT JOIN pg_temp.meme_set s ON s.sha = l.sha
      LEFT JOIN (SELECT s2.set_no, min(m2.group_id) AS group_id FROM pg_temp.meme_set s2 JOIN archive.memes m2 ON m2.sha256 = s2.sha GROUP BY s2.set_no) sg
             ON sg.set_no = s.set_no;
    ANALYZE pg_temp.meme_l;

    CREATE TEMP TABLE meme_new ON COMMIT DROP AS
    WITH c AS (
        SELECT k FROM pg_temp.meme_l GROUP BY k HAVING left(k, 1) = 'g' OR count(DISTINCT article_id) >= p_min_articles
    )
    SELECT DISTINCT ON (l.sha, l.article_id, lower(p.user_id))
           l.k, l.sha, l.article_id, p.push_hash, p.occurrence, l.shown, lower(p.user_id) AS who
      FROM pg_temp.meme_l l JOIN c ON c.k = l.k
      JOIN archive.articles x ON x.id = l.article_id
      JOIN archive.pushes p ON p.article_id = l.article_id AND strpos(p.content, l.url) > 0
     WHERE p.masked_at IS NULL AND NOT p.forwarded AND p.last_seen_at >= x.last_fetched_at
     ORDER BY l.sha, l.article_id, lower(p.user_id), p.ord, l.shown;
    DELETE FROM pg_temp.meme_new WHERE left(k, 1) <> 'g' AND k NOT IN (
        SELECT k FROM pg_temp.meme_new GROUP BY k HAVING count(DISTINCT article_id) >= p_min_articles AND count(DISTINCT who) >= p_min_users);

    FOR r IN SELECT DISTINCT k FROM pg_temp.meme_new WHERE left(k, 1) <> 'g' ORDER BY k LOOP
        INSERT INTO archive.meme_groups DEFAULT VALUES RETURNING id INTO g;
        UPDATE pg_temp.meme_new SET k = 'g' || g WHERE k = r.k;
    END LOOP;
    INSERT INTO archive.memes (sha256, group_id) SELECT DISTINCT sha, substr(k, 2)::integer FROM pg_temp.meme_new ON CONFLICT DO NOTHING;

    -- 期間內的使用紀錄以這次為準；更早的留著（文章下架、推文遮蔽時 pub.* 當下就查不到）
    DELETE FROM archive.meme_uses u USING archive.articles a
     WHERE a.id = u.article_id AND a.posted_ts > p_since AND NOT EXISTS (
        SELECT 1 FROM pg_temp.meme_new t WHERE t.sha = u.sha256 AND t.article_id = u.article_id
                                   AND t.push_hash = u.push_hash AND t.occurrence = u.occurrence);
    INSERT INTO archive.meme_uses (sha256, article_id, push_hash, occurrence, url)
    SELECT sha, article_id, push_hash, occurrence, shown FROM pg_temp.meme_new
    ON CONFLICT (sha256, article_id, push_hash, occurrence) DO UPDATE SET url = EXCLUDED.url WHERE meme_uses.url <> EXCLUDED.url;
    SELECT count(*) INTO n FROM archive.meme_groups WHERE merged_into IS NULL;
    RETURN n;
END $$;
REVOKE ALL ON FUNCTION archive.refresh_memes(timestamptz, text[], integer, integer, bytea[], integer[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION archive.refresh_memes(timestamptz, text[], integer, integer, bytea[], integer[]) TO pintt_imager;

-- ===== 二、公開站 =====
-- 拿掉一張就拿掉整組
CREATE FUNCTION archive.meme_group_hidden(p_group integer) RETURNS boolean LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT 1 FROM archive.meme_hidden h JOIN archive.memes m ON m.sha256 = h.sha256 WHERE m.group_id = p_group);
$$;
REVOKE ALL ON FUNCTION archive.meme_group_hidden(integer) FROM PUBLIC;

DROP VIEW pub.memes, pub.meme_uses;
CREATE VIEW pub.meme_groups WITH (security_barrier = true) AS
SELECT g.id, g.created_at, g.ocr_text, g.title, g.description, g.tags, g.flag, g.read_at IS NOT NULL AS read
  FROM archive.meme_groups g
 WHERE g.merged_into IS NULL
   AND g.id NOT IN (SELECT m.group_id FROM archive.meme_hidden h JOIN archive.memes m ON m.sha256 = h.sha256);
CREATE VIEW pub.meme_moved AS SELECT id, merged_into FROM archive.meme_groups WHERE merged_into IS NOT NULL;
CREATE VIEW pub.memes WITH (security_barrier = true) AS
SELECT m.sha256, m.group_id, im.width, im.height, coalesce(im.fp_animated, im.mime = 'image/gif') AS animated, t.sha256 IS NOT NULL AS has_thumb
  FROM archive.memes m
  JOIN pub.meme_groups g ON g.id = m.group_id
  JOIN archive.images im ON im.sha256 = m.sha256
  LEFT JOIN archive.image_thumbs t ON t.sha256 = m.sha256;
CREATE VIEW pub.meme_uses WITH (security_barrier = true) AS
SELECT u.sha256, m.group_id, u.url, a.id AS article_id, a.board, a.board_title, a.ptt_id, a.title, a.posted_ts,
       btrim(p.tag) AS tag, p.user_id, p.content
  FROM archive.meme_uses u
  JOIN archive.memes m ON m.sha256 = u.sha256
  JOIN pub.meme_groups g ON g.id = m.group_id
  JOIN archive.pushes p ON p.article_id = u.article_id AND p.push_hash = u.push_hash AND p.occurrence = u.occurrence
  JOIN pub.articles a ON a.id = u.article_id
  JOIN archive.articles x ON x.id = u.article_id
 WHERE p.masked_at IS NULL AND NOT p.forwarded AND p.last_seen_at >= x.last_fetched_at;
-- 文章裡的圖片網址屬於哪一組（網址後面的「梗圖」標籤）
CREATE VIEW pub.meme_links WITH (security_barrier = true) AS
SELECT l.article_id, l.url, m.group_id
  FROM archive.article_links l
  JOIN archive.image_sources s ON s.url = l.url AND s.variant = 'std' AND s.status = 'stored'
  JOIN archive.memes m ON m.sha256 = s.image_sha256
  JOIN pub.meme_groups g ON g.id = m.group_id
  JOIN pub.articles a ON a.id = l.article_id;
GRANT SELECT ON pub.meme_groups, pub.meme_moved, pub.memes, pub.meme_uses, pub.meme_links TO pintt_public;

-- ===== 三、AI（pintt-seo）=====
-- 只看公開站看得到的圖；用本站縮圖（sha 是檔名）。靜態的優先、用最多的優先
CREATE VIEW seo.meme_images AS
SELECT m.group_id, encode(m.sha256, 'hex') AS sha, im.fp_dhash AS dhash, im.fp_thumb AS fp, g.ocr_text, g.read_at IS NOT NULL AS read, g.read_fails,
       bool_or(m.detached) OVER (PARTITION BY m.group_id) AS detached,
       row_number() OVER (PARTITION BY m.group_id ORDER BY coalesce(im.fp_animated, false),
                          (SELECT count(*) FROM archive.meme_uses u WHERE u.sha256 = m.sha256) DESC, m.sha256) AS n
  FROM archive.memes m
  JOIN archive.meme_groups g ON g.id = m.group_id AND g.merged_into IS NULL
  JOIN archive.images im ON im.sha256 = m.sha256
  JOIN archive.image_thumbs t ON t.sha256 = m.sha256
 WHERE NOT archive.meme_group_hidden(m.group_id)
   AND EXISTS (SELECT 1 FROM pub.meme_uses u WHERE u.group_id = m.group_id);
CREATE VIEW seo.meme_pairs AS SELECT a, b, same FROM archive.meme_pairs;
GRANT SELECT ON seo.meme_images, seo.meme_pairs TO pintt_seo;

CREATE FUNCTION seo.save_meme(p_id integer, p_text text, p_title text, p_description text, p_tags text[], p_flag text, p_model text)
RETURNS void LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog AS $$
    UPDATE archive.meme_groups SET ocr_text = p_text, title = p_title, description = p_description, tags = p_tags, flag = p_flag,
           model = p_model, read_at = now(), read_error = NULL WHERE id = p_id AND read_at IS NULL;
$$;
CREATE FUNCTION seo.fail_meme(p_id integer, p_error text) RETURNS void LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog AS $$
    UPDATE archive.meme_groups SET read_fails = read_fails + 1, read_error = left(p_error, 300) WHERE id = p_id;
$$;
CREATE FUNCTION seo.save_meme_pair(p_a integer, p_b integer, p_same boolean) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
BEGIN
    INSERT INTO archive.meme_pairs (a, b, same) VALUES (least(p_a, p_b), greatest(p_a, p_b), p_same) ON CONFLICT DO NOTHING;
    IF p_same THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('archive.memes', 0));
        PERFORM archive.merge_memes(p_a, p_b);
    END IF;
END $$;
REVOKE ALL ON FUNCTION seo.save_meme(integer, text, text, text, text[], text, text), seo.fail_meme(integer, text), seo.save_meme_pair(integer, integer, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION seo.save_meme(integer, text, text, text, text[], text, text), seo.fail_meme(integer, text), seo.save_meme_pair(integer, integer, boolean) TO pintt_seo;
GRANT EXECUTE ON FUNCTION archive.meme_group_hidden(integer) TO pintt_seo;

-- ===== 四、後台 =====
GRANT SELECT, UPDATE (ocr_text, title, description, flag, read_at) ON archive.meme_groups TO pintt_admin;
-- 併錯了：把一張圖拆成自己一組，之後不再自動併
CREATE FUNCTION archive.detach_meme(p_sha bytea) RETURNS integer LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE old integer; g integer;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('archive.memes', 0));
    SELECT group_id INTO old FROM archive.memes WHERE sha256 = p_sha;
    IF old IS NULL OR (SELECT count(*) FROM archive.memes WHERE group_id = old) < 2 THEN RETURN NULL; END IF;
    INSERT INTO archive.meme_groups DEFAULT VALUES RETURNING id INTO g;
    UPDATE archive.memes SET group_id = g, detached = true WHERE sha256 = p_sha;
    RETURN g;
END $$;
REVOKE ALL ON FUNCTION archive.detach_meme(bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION archive.detach_meme(bytea) TO pintt_admin;
