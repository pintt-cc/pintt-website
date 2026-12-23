-- 0047：冷儲存舊文庫——伺服器只留最近 archive.keep_days 天的文章，其他整篇搬到冷儲存（WebDAV），伺服器上整筆刪除
--
-- 冷儲存上（backup 服務寫入，見 crates/backup/src/archive.rs）：
-- - 文章包 `archive/packs/<年>/<月>/<時間>-<亂碼>.pack`：格式同圖片包（"PTP1" ‖ 名稱 ‖ 長度 ‖ 密文），
--   每篇一筆：JSON（含原本的文章 id、看板、文章代碼、內文、推文、熱度、版本…）→ deflate → backup_key 加密。
--   每筆自帶身分，包下載回來不靠索引也能全部解開（`decrypt-archive`）。
-- - 索引段 `archive/idx/<看板與月份的 HMAC>/<時間>-<亂碼>.seg`：同一看板同一月份的文章清單（標題、作者、時間、推文數、
--   分類、在哪一包的哪個位置），加密。每批搬移寫一段新的，讀的時候合併（同一篇以新的為準）。
--
-- 伺服器上只記這些（都很小，屬於網站資料）：哪些包、哪些索引段、要從冷儲存刪除的文章、讀取要求與快取。
-- 文章整筆刪除後，收藏、遮蔽規則、申請案件仍用原本的文章 id（id 不會重用，冷儲存的每篇也帶著 id）。

-- ---------- 文章可以整筆刪除：收藏、遮蔽規則、申請不再連帶刪除 ----------
ALTER TABLE members.bookmarks DROP CONSTRAINT bookmarks_article_id_fkey;
ALTER TABLE archive.mask_rules DROP CONSTRAINT mask_rules_article_id_fkey;
ALTER TABLE requests.cases DROP CONSTRAINT cases_article_id_fkey;
-- 搬到冷儲存時把收藏需要顯示的資料記下來
ALTER TABLE members.bookmarks
    ADD COLUMN board     text,
    ADD COLUMN ptt_id    text,
    ADD COLUMN title     text,
    ADD COLUMN author    text,
    ADD COLUMN posted_ts timestamptz,
    ADD COLUMN net_push  integer;

-- ---------- 冷儲存的紀錄 ----------
CREATE TABLE ops.archive_packs (
    id           bigserial PRIMARY KEY,
    remote       text NOT NULL UNIQUE,
    bytes        bigint NOT NULL,
    records      integer NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE ops.archive_segments (
    id         bigserial PRIMARY KEY,
    board      text NOT NULL,
    month      date NOT NULL,
    remote     text NOT NULL UNIQUE,
    entries    integer NOT NULL,
    bytes      bigint NOT NULL,
    packs      text[] NOT NULL,                 -- 這段索引指到哪些包（重寫包時要一起改）
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX archive_segments_board_month ON ops.archive_segments (board, month);
CREATE INDEX archive_segments_packs ON ops.archive_segments USING gin (packs);

-- 要從冷儲存刪除的文章（清除申請、後台清除）：立刻不再提供，14 天內重寫那一包真正刪掉
CREATE TABLE ops.archive_gone (
    board        text NOT NULL,
    ptt_id       text NOT NULL,
    article_id   bigint,                       -- 知道的話（例如從快取取回過）
    requested_by integer REFERENCES admin.users (id),
    requested_at timestamptz NOT NULL DEFAULT now(),
    done_at      timestamptz,
    PRIMARY KEY (board, ptt_id)
);

-- 讀取要求（排隊，一次處理一個）：article = 一篇（key = 文章代碼）；index = 某看板某年的索引（key = 年）
CREATE TABLE ops.archive_requests (
    kind         text NOT NULL CHECK (kind IN ('article', 'index')),
    board        text NOT NULL,
    key          text NOT NULL CHECK (char_length(key) <= 32),
    requested_at timestamptz NOT NULL DEFAULT now(),
    done_at      timestamptz,
    error        text CHECK (char_length(error) <= 300),
    PRIMARY KEY (kind, board, key)
);
CREATE INDEX archive_requests_pending ON ops.archive_requests (requested_at) WHERE done_at IS NULL;

-- 取回的內容（快取，總量有上限，最久沒用的先清）：article = 一篇（key = 文章代碼）；month = 某看板某月的索引（key = YYYY-MM）
CREATE TABLE ops.archive_cache (
    kind        text NOT NULL CHECK (kind IN ('article', 'month')),
    board       text NOT NULL,
    key         text NOT NULL,
    data        jsonb NOT NULL,
    bytes       integer NOT NULL,
    fetched_at  timestamptz NOT NULL DEFAULT now(),
    last_access timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (kind, board, key)
);
CREATE INDEX archive_cache_lru ON ops.archive_cache (last_access);

INSERT INTO ops.status (component) VALUES ('archive') ON CONFLICT DO NOTHING;

-- ---------- 搬走：記下收藏要顯示的資料，再整筆刪除（推文、版本、快照、連結…連帶刪除） ----------
CREATE FUNCTION archive.evict(p_ids bigint[]) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
DECLARE
    n integer;
BEGIN
    UPDATE members.bookmarks k
       SET board = b.name, ptt_id = a.ptt_id, title = coalesce(a.title, a.index_title),
           author = coalesce(a.author, a.index_author), posted_ts = a.posted_ts, net_push = a.net_push
      FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
     WHERE k.article_id = a.id AND a.id = ANY(p_ids);
    DELETE FROM archive.articles WHERE id = ANY(p_ids);
    GET DIAGNOSTICS n = ROW_COUNT;
    RETURN n;
END $$;
REVOKE ALL ON FUNCTION archive.evict(bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION archive.evict(bigint[]) TO pintt_backup;

-- 收藏清單：文章已搬到冷儲存時，用搬走時記下的資料（冷儲存刪除的就不可用）
CREATE OR REPLACE FUNCTION members.bookmark_list(p_member bigint)
RETURNS TABLE (article_id bigint, saved_at timestamptz, board text, board_title text, ptt_id text,
               title text, posted_ts timestamptz, net_push integer, available boolean)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    WITH x AS (
        SELECT k.article_id, k.created_at, a, b, k,
               CASE WHEN a.id IS NOT NULL THEN
                    a.state NOT IN ('taken_down', 'purged') AND NOT a.public_hidden
                    AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                                     WHERE r.article_id IS NULL AND r.hide_articles AND lower(r.user_id) = lower(a.index_author))
               ELSE
                    k.board IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM ops.archive_gone g WHERE g.board = k.board AND g.ptt_id = k.ptt_id)
                    AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                                     WHERE r.article_id IS NULL AND r.hide_articles
                                       AND lower(r.user_id) = lower(split_part(coalesce(k.author, ''), ' ', 1)))
               END AS ok
          FROM members.bookmarks k
          LEFT JOIN archive.articles a ON a.id = k.article_id
          LEFT JOIN archive.boards b ON b.id = a.board_id
         WHERE k.member_id = p_member
    )
    SELECT article_id, created_at,
           CASE WHEN ok THEN coalesce((b).name, (k).board) END,
           CASE WHEN ok THEN coalesce((b).title, (b).name, (k).board) END,
           CASE WHEN ok THEN coalesce((a).ptt_id, (k).ptt_id) END,
           CASE WHEN ok THEN coalesce((a).title, (a).index_title, (k).title) END,
           CASE WHEN ok THEN coalesce((a).posted_ts, (k).posted_ts) END,
           CASE WHEN ok THEN coalesce((a).net_push, (k).net_push) END,
           ok
      FROM x
     ORDER BY created_at DESC
$$;

-- ---------- 權限 ----------
GRANT USAGE ON SEQUENCE ops.archive_packs_id_seq, ops.archive_segments_id_seq TO pintt_backup;
GRANT SELECT, INSERT, UPDATE, DELETE ON ops.archive_packs, ops.archive_segments, ops.archive_cache TO pintt_backup;
GRANT SELECT, UPDATE ON ops.archive_gone, ops.archive_requests TO pintt_backup;
GRANT DELETE ON ops.archive_requests TO pintt_backup;

-- 會員服務：讀快取、排入讀取要求
GRANT USAGE ON SCHEMA ops TO pintt_member;
GRANT SELECT ON ops.archive_segments, ops.archive_gone, ops.archive_cache TO pintt_member;
GRANT UPDATE (last_access) ON ops.archive_cache TO pintt_member;
GRANT SELECT, INSERT ON ops.archive_requests TO pintt_member;
GRANT UPDATE (requested_at, done_at, error) ON ops.archive_requests TO pintt_member;

-- 後台：看狀態、從冷儲存刪除文章
GRANT SELECT ON ops.archive_packs, ops.archive_segments, ops.archive_gone, ops.archive_requests, ops.archive_cache TO pintt_admin;
GRANT INSERT ON ops.archive_gone, ops.archive_requests TO pintt_admin;
GRANT UPDATE (requested_at, done_at, error) ON ops.archive_requests TO pintt_admin;
GRANT DELETE ON ops.archive_cache TO pintt_admin;

-- 會員服務讀遮蔽規則（冷儲存的文章在讀取時套用）
GRANT SELECT (id, user_id, article_id, hide_articles) ON archive.mask_rules TO pintt_member;

-- ---------- 刪除申請：文章在冷儲存時，用取回的快取（會員服務先排入取回，取回後再送出） ----------
CREATE OR REPLACE FUNCTION requests.find_article(p_board text, p_pid text)
RETURNS TABLE (article_id bigint, board text, ptt_id text, title text, author_id text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
    SELECT * FROM (
        SELECT a.id, b.name, a.ptt_id, coalesce(a.title, a.index_title), a.index_author
          FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
         WHERE lower(b.name) = lower(p_board) AND a.ptt_id = p_pid AND a.state <> 'purged'
        UNION ALL
        SELECT (c.data->>'id')::bigint, c.board, c.key, coalesce(c.data->>'title', c.data->>'index_title'), c.data->>'index_author'
          FROM ops.archive_cache c
         WHERE c.kind = 'article' AND lower(c.board) = lower(p_board) AND c.key = p_pid
           AND NOT EXISTS (SELECT 1 FROM ops.archive_gone g WHERE g.board = c.board AND g.ptt_id = c.key)
    ) x LIMIT 1
$$;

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
        UNION ALL
        -- 冷儲存取回的文章
        SELECT e->>'user' FROM ops.archive_cache c CROSS JOIN LATERAL jsonb_array_elements(coalesce(c.data->'pushes', '[]'::jsonb)) e
         WHERE p_article IS NOT NULL AND c.kind = 'article' AND (c.data->>'id')::bigint = p_article
           AND lower(e->>'user') = lower(p_user)
    ), a AS (
        SELECT x.index_author FROM archive.articles x
         WHERE p_article IS NULL AND lower(x.index_author) = lower(p_user) AND x.state <> 'purged'
    )
    SELECT coalesce((SELECT user_id FROM p LIMIT 1), (SELECT index_author FROM a LIMIT 1), p_user),
           (SELECT count(*) FROM p), (SELECT count(*) FROM a)
$$;
