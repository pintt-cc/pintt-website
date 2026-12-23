-- 0039 漏了：articles 的 UPDATE 權限是逐欄給的（0003 起），爬蟲領補檔工作要更新 backfill_retry_at
GRANT UPDATE (backfill_retry_at) ON archive.articles TO pintt_crawler;
