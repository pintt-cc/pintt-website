-- 0080：第 4 輪複查退回項目的補強（P2-16、P2-23）
--
-- - ops.image_move_fails.not_found：來源儲存正常時「連續」看到檔案不存在的次數。逾時或來源儲存異常會歸零，
--   和退避用的 fails（任何失敗都累計）分開；連續三次才標成遺失。
-- - seo.batches.custom_ids：送出時每一筆的編號。匯入時核對結果裡的編號就是這一批送出的那些，
--   批外的編號不套用。
-- - seo 服務可以寫通知：批次結果一直拿不到有效內容時轉人工處理（不自動重送），需要通知管理員。
ALTER TABLE ops.image_move_fails ADD COLUMN not_found integer NOT NULL DEFAULT 0;
GRANT UPDATE (not_found) ON ops.image_move_fails TO pintt_imager;

ALTER TABLE seo.batches ADD COLUMN custom_ids bigint[];

GRANT USAGE ON SCHEMA ops TO pintt_seo;
GRANT INSERT ON ops.notifications TO pintt_seo;
GRANT USAGE ON SEQUENCE ops.notifications_id_seq TO pintt_seo;
