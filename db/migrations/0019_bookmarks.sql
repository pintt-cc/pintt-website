-- 0019：會員收藏文章
-- 會員服務沒有直接讀 archive 的權限，收藏與列表都透過 SECURITY DEFINER 函式，
-- 只能收藏公開站看得到的文章；應要求移除（下架、清除、整個使用者隱藏）的文章在列表裡只留「已移除」，不回傳標題。

CREATE TABLE members.bookmarks (
    member_id  bigint NOT NULL REFERENCES members.accounts (id) ON DELETE CASCADE,
    article_id bigint NOT NULL REFERENCES archive.articles (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (member_id, article_id)
);
CREATE INDEX bookmarks_member_created ON members.bookmarks (member_id, created_at DESC);

-- 收藏：文章必須在公開站看得到；每人上限 p_limit 篇。回傳 'ok'、'exists'、'not_found'、'full'
CREATE FUNCTION members.bookmark_add(p_member bigint, p_article bigint, p_limit integer) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pub.articles WHERE id = p_article) THEN
        RETURN 'not_found';
    END IF;
    IF EXISTS (SELECT 1 FROM members.bookmarks WHERE member_id = p_member AND article_id = p_article) THEN
        RETURN 'exists';
    END IF;
    IF (SELECT count(*) FROM members.bookmarks WHERE member_id = p_member) >= p_limit THEN
        RETURN 'full';
    END IF;
    INSERT INTO members.bookmarks (member_id, article_id) VALUES (p_member, p_article) ON CONFLICT DO NOTHING;
    RETURN 'ok';
END $$;

CREATE FUNCTION members.bookmark_list(p_member bigint)
RETURNS TABLE (article_id bigint, saved_at timestamptz, board text, board_title text, ptt_id text,
               title text, posted_ts timestamptz, net_push integer, available boolean)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH x AS (
        SELECT k.article_id, k.created_at, a, b,
               a.state NOT IN ('taken_down', 'purged') AND NOT a.public_hidden
               AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                                WHERE r.article_id IS NULL AND r.hide_articles AND lower(r.user_id) = lower(a.index_author)) AS ok
          FROM members.bookmarks k
          JOIN archive.articles a ON a.id = k.article_id
          JOIN archive.boards b ON b.id = a.board_id
         WHERE k.member_id = p_member
    )
    SELECT article_id, created_at,
           CASE WHEN ok THEN (b).name END,
           CASE WHEN ok THEN coalesce((b).title, (b).name) END,
           CASE WHEN ok THEN (a).ptt_id END,
           CASE WHEN ok THEN coalesce((a).title, (a).index_title) END,
           CASE WHEN ok THEN (a).posted_ts END,
           CASE WHEN ok THEN (a).net_push END,
           ok
      FROM x
     ORDER BY created_at DESC
$$;

REVOKE ALL ON FUNCTION members.bookmark_add(bigint, bigint, integer), members.bookmark_list(bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION members.bookmark_add(bigint, bigint, integer), members.bookmark_list(bigint) TO pintt_member;
GRANT SELECT (member_id, article_id, created_at), DELETE ON members.bookmarks TO pintt_member;
