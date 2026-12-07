-- 0026：客服信箱也收垃圾信匣（Spam/Junk），避免正常來信被誤判成垃圾信後沒人看到。
-- 每個資料夾的 UID 各自獨立，所以改用 mail.cursors 記錄每個資料夾收到哪裡；
-- 同一封信（以 Message-ID 的雜湊辨識）從垃圾信匣被移回收件匣時只更新資料夾，不重複出現。

CREATE TABLE mail.cursors (
    folder      text PRIMARY KEY CHECK (folder IN ('INBOX', 'Junk')),
    uidvalidity bigint NOT NULL,
    last_uid    bigint NOT NULL
);
INSERT INTO mail.cursors (folder, uidvalidity, last_uid)
SELECT 'INBOX', uidvalidity, max(uid) FROM mail.messages
GROUP BY uidvalidity ORDER BY uidvalidity DESC LIMIT 1;

ALTER TABLE mail.messages
    ADD COLUMN folder text NOT NULL DEFAULT 'INBOX' CHECK (folder IN ('INBOX', 'Junk')),
    ADD COLUMN msg_hash bytea;
ALTER TABLE mail.messages DROP CONSTRAINT messages_uidvalidity_uid_key;
CREATE UNIQUE INDEX messages_msg_hash ON mail.messages (msg_hash);

GRANT SELECT, INSERT, UPDATE ON mail.cursors TO pintt_notifier;
GRANT UPDATE (folder, msg_hash) ON mail.messages TO pintt_notifier;
