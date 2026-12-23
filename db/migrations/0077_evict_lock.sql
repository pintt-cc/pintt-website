-- 0077：搬到冷儲存前鎖住文章再確認（審查第 4 輪 B，P1-09）
--
-- 文章打包上傳要幾十秒到幾分鐘，這段時間不鎖；提交前 backup 用這個函式鎖住這一批（FOR UPDATE），
-- 重讀內容比對，確定和打包時一樣才整筆刪除。鎖住之後別人改不了文章本身，也加不了推文、版本等子資料列
-- （外鍵檢查要對文章取 KEY SHARE，會等這個鎖）。
-- pintt_backup 對 archive.articles 沒有 UPDATE 權限，不能自己下 FOR UPDATE，所以用 SECURITY DEFINER 函式。
CREATE FUNCTION archive.evict_lock(p_ids bigint[]) RETURNS SETOF bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
    SELECT id FROM archive.articles WHERE id = ANY(p_ids) ORDER BY id FOR UPDATE
$$;
REVOKE ALL ON FUNCTION archive.evict_lock(bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION archive.evict_lock(bigint[]) TO pintt_backup;
