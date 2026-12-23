-- 0079：SEO 批次的完整性、記帳去重與預算預留（審查第 4 輪 C，P2-23、P2-24、P2-25）
--
-- - seo.batches.reserved_usd：送出時預留的估計費用。還沒匯入的批次，預留額算在已用額度裡，
--   後一批不能再用同一筆餘額；匯入（或失敗結案）後改以 seo.usage 的實際用量計算，預留自動釋放。
-- - seo.batches.import_fails／import_error：結果下載不完整（中斷、缺行、壞行、重複）時不標匯入，記在這裡，之後重試。
-- - seo.usage.batch_id：批次的用量一個批次只記一筆（唯一索引），和標記匯入在同一個交易。
ALTER TABLE seo.batches
    ADD COLUMN reserved_usd numeric(12, 6) NOT NULL DEFAULT 0,
    ADD COLUMN import_fails integer NOT NULL DEFAULT 0,
    ADD COLUMN import_error text CHECK (char_length(import_error) <= 300);
ALTER TABLE seo.usage ADD COLUMN batch_id text;
CREATE UNIQUE INDEX usage_batch ON seo.usage (batch_id) WHERE batch_id IS NOT NULL;
