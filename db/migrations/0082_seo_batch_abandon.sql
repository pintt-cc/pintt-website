-- 0082：後台可以結案拿不到結果的 SEO 批次
--
-- 卡住的批次（status = 'stuck'）不會自動結案：預留的預算不釋放，同一種工作也不再送新批次，要等人處理。
-- 這個函式讓後台把它結案：以預留的估計費用入帳（批次在 Anthropic 那邊已經跑完，錢花掉了，只是結果拿不回來），
-- 標記為 abandoned 並釋放預留；這一批的文章或話題之後會照一般流程再送一次。
-- 另一種出不來的情況是批次送出超過兩天還沒匯入（Anthropic 的批次最長 24 小時就結束）：查詢批次本身一直失敗，
-- 連「卡住」都標不上，同樣可以結案。
-- pintt_admin 對 seo.batches、seo.usage 只有讀取權限，所以用 SECURITY DEFINER 函式，只做這一件事。
ALTER TABLE seo.batches ADD COLUMN closed_by text CHECK (char_length(closed_by) <= 80);

CREATE FUNCTION seo.batch_abandon(p_id text, p_by text) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, seo AS $$
DECLARE
    b seo.batches%ROWTYPE;
BEGIN
    SELECT * INTO b FROM seo.batches WHERE id = p_id FOR UPDATE;
    IF NOT FOUND THEN
        RETURN 'not_found';
    END IF;
    IF b.imported_at IS NOT NULL THEN
        RETURN 'closed';
    END IF;
    IF b.status <> 'stuck' AND b.created_at > now() - interval '2 days' THEN
        RETURN 'active';
    END IF;
    INSERT INTO seo.usage (purpose, model, requests, input_tokens, output_tokens, cost_usd, batch_id)
    VALUES (b.kind, b.model, b.requests, 0, 0, b.reserved_usd, b.id)
    ON CONFLICT (batch_id) WHERE batch_id IS NOT NULL DO NOTHING;
    UPDATE seo.batches
       SET status = 'abandoned', ended_at = coalesce(ended_at, now()), imported_at = now(), closed_by = left(p_by, 80)
     WHERE id = p_id;
    RETURN 'ok';
END
$$;
REVOKE ALL ON FUNCTION seo.batch_abandon(text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION seo.batch_abandon(text, text) TO pintt_admin;
