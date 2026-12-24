-- 0105：會員收藏連結（轉貼排行的連結）；一次匯入瀏覽器裡的收藏；後台梗圖頁少的讀取權限

-- ===== 一、後台梗圖頁 =====
-- 後台列表只列有本站縮圖的圖（archive.image_thumbs），pintt_admin 卻沒有讀取權限：整頁讀不出來
GRANT SELECT ON archive.image_thumbs TO pintt_admin;

-- ===== 二、收藏連結 =====
CREATE TABLE members.link_bookmarks (
    member_id  bigint NOT NULL REFERENCES members.accounts (id) ON DELETE CASCADE,
    link_id    bigint NOT NULL REFERENCES archive.link_previews (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (member_id, link_id)
);
CREATE INDEX link_bookmarks_link ON members.link_bookmarks (link_id);
-- 標題與圖片不在這裡給：列表只有編號，內容由公開 API 依目前看得到的回（文章都下架的連結只剩「已移除」）
GRANT SELECT (member_id, link_id, created_at), DELETE ON members.link_bookmarks TO pintt_member;

-- 只能收藏公開站現在看得到的連結。回傳 'ok'、'exists'、'not_found'、'full'
CREATE FUNCTION members.link_bookmark_add(p_member bigint, p_link bigint, p_limit integer) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM members.link_bookmarks WHERE member_id = p_member AND link_id = p_link) THEN RETURN 'exists'; END IF;
    IF NOT EXISTS (SELECT 1 FROM pub.link_previews v WHERE v.id = p_link AND btrim(coalesce(v.title, '')) <> '') THEN RETURN 'not_found'; END IF;
    IF (SELECT count(*) FROM members.link_bookmarks WHERE member_id = p_member) >= p_limit THEN RETURN 'full'; END IF;
    INSERT INTO members.link_bookmarks (member_id, link_id) VALUES (p_member, p_link) ON CONFLICT DO NOTHING;
    RETURN 'ok';
END $$;
REVOKE ALL ON FUNCTION members.link_bookmark_add(bigint, bigint, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION members.link_bookmark_add(bigint, bigint, integer) TO pintt_member;

-- ===== 三、匯入瀏覽器裡的收藏 =====
-- 沒登入時收藏存在瀏覽器；登入後一次匯進帳戶。看不到的、已經有的、超過上限的都略過，回傳各匯入幾筆。
CREATE FUNCTION members.bookmark_import(p_member bigint, p_articles bigint[], p_memes integer[], p_links bigint[], p_limit integer)
RETURNS TABLE (articles integer, memes integer, links integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE a bigint; g integer;
BEGIN
    articles := 0; memes := 0; links := 0;
    FOREACH a IN ARRAY coalesce(p_articles, '{}') LOOP
        IF members.bookmark_add(p_member, a, p_limit) = 'ok' THEN articles := articles + 1; END IF;
    END LOOP;
    FOREACH g IN ARRAY coalesce(p_memes, '{}') LOOP
        IF members.meme_bookmark_add(p_member, g, p_limit) = 'ok' THEN memes := memes + 1; END IF;
    END LOOP;
    FOREACH a IN ARRAY coalesce(p_links, '{}') LOOP
        IF members.link_bookmark_add(p_member, a, p_limit) = 'ok' THEN links := links + 1; END IF;
    END LOOP;
    RETURN NEXT;
END $$;
REVOKE ALL ON FUNCTION members.bookmark_import(bigint, bigint[], integer[], bigint[], integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION members.bookmark_import(bigint, bigint[], integer[], bigint[], integer) TO pintt_member;
