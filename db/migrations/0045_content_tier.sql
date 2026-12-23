-- 0045：封存層第二階段——內容和網站資料分開備份
--
-- - 封存包連內文一起放（archive.push_packs.body）；封存時 articles.latest_body 清成 NULL，還原時放回。
--   公開站／會員的檢視表在表裡沒有內文時改讀封存包。
-- - 封存包改成「只追加」的增量備份：備份服務每幾小時把新封存的包（packed_at 在上次之後）加密上傳冷儲存，
--   每包只傳一次；包被還原（遮蔽、刪除申請、複查）時記一筆刪除紀錄（archive.pack_tombstones），也隨增量上傳。
--   還原 = 依時間順序重放所有增量（新的取代舊的、刪除紀錄拿掉該篇）。
-- - 每天的完整備份不含封存包（增量最近有成功時；失敗就照舊全部備份），直接上傳冷儲存。
-- - 本機只留一份「網站資料」備份（會員、設定、後台、通知、客服信、申請、遮蔽規則、看板…），不含文章與推文。

-- ---------- 內文放進封存包 ----------
ALTER TABLE archive.push_packs ADD COLUMN body text COMPRESSION lz4;

CREATE TABLE archive.pack_tombstones (
    article_id bigint NOT NULL,
    at         timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX pack_tombstones_at ON archive.pack_tombstones (at);

CREATE FUNCTION archive.pack_tombstone() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
BEGIN
    INSERT INTO archive.pack_tombstones (article_id) VALUES (OLD.article_id);
    RETURN OLD;
END $$;
REVOKE ALL ON FUNCTION archive.pack_tombstone() FROM PUBLIC;
CREATE TRIGGER push_packs_tombstone AFTER DELETE ON archive.push_packs
    FOR EACH ROW EXECUTE FUNCTION archive.pack_tombstone();

-- 增量備份靠 packed_at 找「上次之後新封存的」：用 clock_timestamp()（實際寫入時間），不用交易開始時間
ALTER TABLE archive.push_packs ALTER COLUMN packed_at SET DEFAULT clock_timestamp();
CREATE INDEX push_packs_packed_at ON archive.push_packs (packed_at);

-- 封存一篇：推文與內文 → 一包。回傳封存的推文數（沒有推文、只有內文的也會封存，回傳 0）；-1 = 沒有可封存的。
CREATE OR REPLACE FUNCTION archive.pack_pushes(p_article bigint) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
DECLARE
    n integer;
    made integer;
BEGIN
    PERFORM 1 FROM archive.articles WHERE id = p_article FOR UPDATE;
    -- 已經有一包（不該發生）：先合併回去，再整篇重新封存
    PERFORM archive.unpack_pushes(p_article);
    INSERT INTO archive.push_packs (article_id, pushes, ips, users, n, body)
    SELECT p_article,
           coalesce(g.pushes, '[]'::jsonb), g.ips, coalesce(g.users, '{}'::text[]), coalesce(g.n, 0), a.latest_body
      FROM archive.articles a
      CROSS JOIN LATERAL (
          SELECT jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
                     'o', ord, 'n', occurrence, 't', tag, 'u', user_id, 'c', content, 'tt', time_text,
                     'f', archive.ts_micros(first_seen_at), 'l', archive.ts_micros(last_seen_at),
                     'fw', CASE WHEN forwarded THEN true END,
                     'ma', archive.ts_micros(masked_at), 'mn', mask_note, 'mb', masked_by, 'mr', mask_rule_id))
                     ORDER BY ord, occurrence, push_hash) AS pushes,
                 CASE WHEN count(ip_enc) > 0 THEN array_agg(ip_enc ORDER BY ord, occurrence, push_hash) END AS ips,
                 array_agg(DISTINCT lower(user_id)) AS users,
                 count(*)::integer AS n
            FROM archive.pushes WHERE article_id = p_article) g
     WHERE a.id = p_article AND (g.n > 0 OR a.latest_body IS NOT NULL);
    GET DIAGNOSTICS made = ROW_COUNT;
    IF made = 0 THEN
        RETURN -1;
    END IF;
    DELETE FROM archive.pushes WHERE article_id = p_article;
    GET DIAGNOSTICS n = ROW_COUNT;
    UPDATE archive.articles SET latest_body = NULL WHERE id = p_article;
    RETURN n;
END $$;

-- 還原一篇：封存包 → 推文表與內文。回傳還原的推文數（0 = 這篇沒有封存，或封存包裡沒有推文）。
CREATE OR REPLACE FUNCTION archive.unpack_pushes(p_article bigint) RETURNS integer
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
    IF k.body IS NOT NULL THEN
        UPDATE archive.articles SET latest_body = coalesce(latest_body, k.body) WHERE id = p_article;
    END IF;
    RETURN n;
END $$;

-- 背景封存：推文或內文還在表裡的停止觀察文章
CREATE OR REPLACE FUNCTION archive.pack_frozen(p_limit integer) RETURNS TABLE (articles integer, pushes integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
DECLARE
    a bigint;
    r integer;
BEGIN
    articles := 0;
    pushes := 0;
    FOR a IN
        SELECT x.id FROM archive.articles x
         WHERE x.captured_at IS NOT NULL
           AND (x.next_check_at IS NULL OR x.next_check_at > now() + interval '3 days')
           AND coalesce(x.last_fetched_at, x.captured_at) < now() - interval '1 hour'
           AND (x.latest_body IS NOT NULL OR EXISTS (SELECT 1 FROM archive.pushes p WHERE p.article_id = x.id))
         ORDER BY x.id
         LIMIT least(greatest(p_limit, 1), 1000)
    LOOP
        r := archive.pack_pushes(a);
        IF r >= 0 THEN
            pushes := pushes + r;
            articles := articles + 1;
        END IF;
    END LOOP;
    RETURN NEXT;
END $$;

-- 公開站／會員：表裡沒有內文（已封存）時讀封存包（欄位不變，相依視圖不受影響）
CREATE OR REPLACE VIEW pub.articles WITH (security_barrier = true) AS
SELECT a.id,
       b.name AS board,
       coalesce(b.title, b.name) AS board_title,
       a.ptt_id,
       'https://www.ptt.cc/bbs/' || b.name || '/' || a.ptt_id || '.html' AS source_url,
       coalesce(a.author, a.index_author) AS author,
       coalesce(a.title, a.index_title) AS title,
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
       regexp_replace(coalesce(a.latest_body, (SELECT k.body FROM archive.push_packs k WHERE k.article_id = a.id)),
                      '⟦ip:\d+⟧', '(隱藏)', 'g') AS body
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE a.hot_at IS NOT NULL AND NOT a.public_hidden
   AND a.backfill_at IS NULL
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
       coalesce(a.title, a.index_title) AS title,
       a.posted_ts,
       a.hot_at,
       a.net_push,
       a.push_up,
       a.push_down,
       a.push_arrow,
       a.ptt_deleted_at IS NOT NULL AS deleted_on_ptt,
       a.last_fetched_at,
       a.state = 'public' AS published,
       -- 和 pub.articles 的條件一致：公開站本來就看得到的爆文，任何人（含會員）都能看
       (a.hot_at IS NOT NULL AND NOT a.public_hidden
        AND (a.state = 'public' OR (a.state = 'watching' AND a.ptt_deleted_at IS NULL))) AS is_public_hot,
       CASE
           WHEN a.ptt_deleted_at IS NULL AND a.state = 'watching' THEN 'alive_new'
           WHEN a.ptt_deleted_at IS NULL THEN 'alive_old'
           WHEN a.ptt_delete_reason = 'expired' THEN 'del_expired'
           WHEN a.ptt_delete_reason = 'self' THEN 'del_self'
           WHEN a.ptt_delete_reason = 'moderator' THEN 'del_mod'
           ELSE 'del_unknown'
       END AS category,
       regexp_replace(coalesce(a.latest_body, (SELECT k.body FROM archive.push_packs k WHERE k.article_id = a.id)),
                      '⟦ip:\d+⟧', '(隱藏)', 'g') AS body
  FROM archive.articles a
  JOIN archive.boards b ON b.id = a.board_id
 WHERE a.state IN ('watching', 'public', 'deleted')
   AND a.captured_at IS NOT NULL
   AND NOT EXISTS (SELECT 1 FROM archive.mask_rules r
                    WHERE r.article_id IS NULL AND r.hide_articles
                      AND lower(r.user_id) = lower(a.index_author));

-- 後台讀內文（文章頁、舊版本還原）也要能讀封存包
GRANT SELECT ON archive.pack_tombstones TO pintt_admin;

-- ---------- 備份紀錄：種類、存放位置 ----------
ALTER TABLE ops.backups ADD COLUMN kind text NOT NULL DEFAULT 'full' CHECK (kind IN ('full', 'site'));
ALTER TABLE ops.backups DROP CONSTRAINT backups_target_check;
ALTER TABLE ops.backups ADD CONSTRAINT backups_target_check CHECK (target IN ('local', 'r2', 'offsite'));
ALTER TABLE ops.backups DROP CONSTRAINT backups_name_check;
ALTER TABLE ops.backups ADD CONSTRAINT backups_name_check CHECK (name ~ '^pintt-(site-)?[0-9]{8}-[0-9]{6}$');
ALTER TABLE ops.backups ADD COLUMN content_excluded boolean NOT NULL DEFAULT false;  -- 這份不含封存包（在內容增量裡）

-- ---------- 內容增量 ----------
CREATE TABLE ops.content_exports (
    id          bigserial PRIMARY KEY,
    name        text NOT NULL UNIQUE CHECK (name ~ '^content-[0-9]{8}-[0-9]{6}$'),
    from_ts     timestamptz,                  -- NULL = 從頭（第一份）
    to_ts       timestamptz NOT NULL,
    started_at  timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    packs       bigint,
    tombstones  bigint,
    bytes       bigint,
    parts       integer,
    error       text CHECK (char_length(error) <= 1000)
);
CREATE INDEX content_exports_to ON ops.content_exports (to_ts DESC) WHERE finished_at IS NOT NULL AND error IS NULL;
GRANT SELECT, INSERT, UPDATE ON ops.content_exports TO pintt_backup;
GRANT USAGE ON SEQUENCE ops.content_exports_id_seq TO pintt_backup;
GRANT SELECT ON ops.content_exports TO pintt_admin;
