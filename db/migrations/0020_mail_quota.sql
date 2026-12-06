-- 0020：寄信額度。Resend 免費方案每天 100 封、每月 3000 封，超過會被拒。
-- 會員服務每寄出一封記一筆（不記收件人），額度用完就暫停註冊與「立即處理」（兩者都要寄信）。
CREATE TABLE members.mail_sent (
    id      bigserial PRIMARY KEY,
    sent_at timestamptz NOT NULL DEFAULT now(),
    kind    text NOT NULL CHECK (kind ~ '^[a-z_]{1,30}$')
);
CREATE INDEX mail_sent_at ON members.mail_sent (sent_at);
GRANT SELECT, INSERT, DELETE ON members.mail_sent TO pintt_member;
GRANT USAGE ON SEQUENCE members.mail_sent_id_seq TO pintt_member;
GRANT SELECT ON members.mail_sent TO pintt_admin;
