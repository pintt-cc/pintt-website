-- 0103：會員收藏梗圖；AI 讀動圖時看好幾格（動圖每一格的字幕可能不同）

-- ===== 一、收藏 =====
CREATE TABLE members.meme_bookmarks (
    member_id  bigint  NOT NULL REFERENCES members.accounts (id) ON DELETE CASCADE,
    group_id   integer NOT NULL REFERENCES archive.meme_groups (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (member_id, group_id)
);
-- 收藏後兩組併成一組：讀取時換成留下的那組，不用搬資料
CREATE FUNCTION members.meme_bookmark_ids(p_member bigint) RETURNS SETOF integer
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT DISTINCT coalesce(g.merged_into, g.id) FROM members.meme_bookmarks k JOIN archive.meme_groups g ON g.id = k.group_id WHERE k.member_id = p_member
$$;
-- 回傳 'ok'、'exists'、'not_found'、'full'
CREATE FUNCTION members.meme_bookmark_add(p_member bigint, p_group integer, p_limit integer) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE g integer;
BEGIN
    SELECT coalesce(merged_into, id) INTO g FROM archive.meme_groups WHERE id = p_group;
    IF g IS NULL OR NOT EXISTS (SELECT 1 FROM pub.meme_groups WHERE id = g) OR NOT EXISTS (SELECT 1 FROM pub.meme_uses WHERE group_id = g) THEN
        RETURN 'not_found';
    END IF;
    IF g IN (SELECT members.meme_bookmark_ids(p_member)) THEN RETURN 'exists'; END IF;
    IF (SELECT count(*) FROM members.meme_bookmarks WHERE member_id = p_member) >= p_limit THEN RETURN 'full'; END IF;
    INSERT INTO members.meme_bookmarks (member_id, group_id) VALUES (p_member, g) ON CONFLICT DO NOTHING;
    RETURN 'ok';
END $$;
CREATE FUNCTION members.meme_bookmark_remove(p_member bigint, p_group integer) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM members.meme_bookmarks k USING archive.meme_groups g
     WHERE k.member_id = p_member AND g.id = k.group_id AND (g.id = p_group OR g.merged_into = p_group)
$$;
-- 拿掉的、出處都下架的只留「已移除」，不回傳標題與圖片
CREATE FUNCTION members.meme_bookmark_list(p_member bigint)
RETURNS TABLE (group_id integer, saved_at timestamptz, available boolean, title text, ocr_text text, description text,
               sha text, width integer, height integer, animated boolean, has_thumb boolean, url text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH x AS (
        SELECT coalesce(g.merged_into, g.id) AS id, max(k.created_at) AS at
          FROM members.meme_bookmarks k JOIN archive.meme_groups g ON g.id = k.group_id WHERE k.member_id = p_member GROUP BY 1
    )
    SELECT x.id, x.at, i.sha256 IS NOT NULL, i.title, i.ocr_text, i.description, encode(i.sha256, 'hex'), i.width, i.height, i.animated, i.has_thumb, i.url
      FROM x LEFT JOIN LATERAL (
        SELECT p.title, p.ocr_text, p.description, m.sha256, m.width, m.height, m.animated, m.has_thumb, u.url
          FROM pub.meme_groups p JOIN pub.memes m ON m.group_id = p.id
          JOIN LATERAL (SELECT max(v.url) AS url, count(*) AS n FROM pub.meme_uses v WHERE v.sha256 = m.sha256) u ON u.n > 0
         WHERE p.id = x.id ORDER BY m.has_thumb DESC, u.n DESC, m.sha256 LIMIT 1) i ON true
     ORDER BY x.at DESC, x.id
$$;
REVOKE ALL ON FUNCTION members.meme_bookmark_ids(bigint), members.meme_bookmark_add(bigint, integer, integer),
    members.meme_bookmark_remove(bigint, integer), members.meme_bookmark_list(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION members.meme_bookmark_ids(bigint), members.meme_bookmark_add(bigint, integer, integer),
    members.meme_bookmark_remove(bigint, integer), members.meme_bookmark_list(bigint) TO pintt_member;

-- ===== 二、動圖抽格 =====
-- imager 把動圖抽幾格拼成一張（縮圖目錄的 <雜湊>.f.webp），只給 AI 讀字用
CREATE TABLE archive.meme_frames (
    sha256  bytea PRIMARY KEY REFERENCES archive.memes(sha256) ON DELETE CASCADE,
    frames  integer NOT NULL,
    made_at timestamptz NOT NULL DEFAULT now()
);
GRANT SELECT, INSERT ON archive.meme_frames TO pintt_imager;
-- 讀過第一格的，拼圖做好後再讀一次；後台改過文字的不再讀
ALTER TABLE archive.meme_groups ADD COLUMN read_frames boolean NOT NULL DEFAULT false;
GRANT UPDATE (read_frames) ON archive.meme_groups TO pintt_admin;

CREATE OR REPLACE VIEW seo.meme_images AS
SELECT m.group_id, encode(m.sha256, 'hex') AS sha, im.fp_dhash AS dhash, im.fp_thumb AS fp, g.ocr_text, g.read_at IS NOT NULL AS read, g.read_fails,
       bool_or(m.detached) OVER (PARTITION BY m.group_id) AS detached,
       row_number() OVER (PARTITION BY m.group_id ORDER BY f.sha256 IS NULL, coalesce(im.fp_animated, false),
                          (SELECT count(*) FROM archive.meme_uses u WHERE u.sha256 = m.sha256) DESC, m.sha256) AS n,
       f.sha256 IS NOT NULL AS frames,
       g.read_at IS NULL OR (f.sha256 IS NOT NULL AND NOT g.read_frames) AS todo
  FROM archive.memes m
  JOIN archive.meme_groups g ON g.id = m.group_id AND g.merged_into IS NULL
  JOIN archive.images im ON im.sha256 = m.sha256
  JOIN archive.image_thumbs t ON t.sha256 = m.sha256
  LEFT JOIN archive.meme_frames f ON f.sha256 = m.sha256
 WHERE NOT archive.meme_group_hidden(m.group_id)
   AND EXISTS (SELECT 1 FROM pub.meme_uses u WHERE u.group_id = m.group_id);

DROP FUNCTION seo.save_meme(integer, text, text, text, text[], text, text);
CREATE FUNCTION seo.save_meme(p_id integer, p_text text, p_title text, p_description text, p_tags text[], p_flag text, p_model text, p_frames boolean)
RETURNS void LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog AS $$
    UPDATE archive.meme_groups SET ocr_text = p_text, title = p_title, description = p_description, tags = p_tags, flag = p_flag,
           model = p_model, read_at = now(), read_error = NULL, read_fails = 0, read_frames = read_frames OR p_frames
     WHERE id = p_id AND (read_at IS NULL OR (p_frames AND NOT read_frames));
$$;
REVOKE ALL ON FUNCTION seo.save_meme(integer, text, text, text, text[], text, text, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION seo.save_meme(integer, text, text, text, text[], text, text, boolean) TO pintt_seo;
