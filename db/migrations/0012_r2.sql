-- 0012：圖片可存到 Cloudflare R2（S3 相容）
-- - imager 讀得到 R2 金鑰（加密存放），但用 Row-Level Security 限制每個服務只看得到自己需要的那幾列
-- - imager 可以更新圖片所在的儲存後端（搬移用）

ALTER TABLE config.secrets ENABLE ROW LEVEL SECURITY;
CREATE POLICY admin_all ON config.secrets TO pintt_admin USING (true) WITH CHECK (true);
CREATE POLICY notifier_ntfy ON config.secrets FOR SELECT TO pintt_notifier USING (key LIKE 'notify.%');
CREATE POLICY imager_r2 ON config.secrets FOR SELECT TO pintt_imager USING (key LIKE 'r2.%');

GRANT SELECT (key, value_enc) ON config.secrets TO pintt_imager;
GRANT UPDATE (storage, storage_key, profile) ON archive.images TO pintt_imager;
