-- 0025：客服信箱。notifier 用 IMAP 收信、SMTP 寄出回覆；後台檢視與回覆。
-- 信件內容（寄件人、收件人、主旨、內文）整包加密存放（secrets_key，AAD 綁定用途），資料庫只看得到時間與狀態。

CREATE SCHEMA mail;
REVOKE ALL ON SCHEMA mail FROM PUBLIC;

CREATE TABLE mail.messages (
    id          bigserial PRIMARY KEY,
    uidvalidity bigint NOT NULL,
    uid         bigint NOT NULL,
    received_at timestamptz NOT NULL,
    data_enc    bytea NOT NULL,          -- JSON：from、reply_to、to、cc、subject、date、message_id、references、text
    seen        boolean NOT NULL DEFAULT false,
    replied_at  timestamptz,
    created_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (uidvalidity, uid)
);
CREATE INDEX messages_received ON mail.messages (received_at DESC);

-- 要寄出的信（後台按「回覆」後排入，notifier 寄出）
CREATE TABLE mail.outbox (
    id         bigserial PRIMARY KEY,
    reply_to   bigint REFERENCES mail.messages (id) ON DELETE SET NULL,
    data_enc   bytea NOT NULL,           -- JSON：to、subject、text、in_reply_to、references
    created_by integer REFERENCES admin.users (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at    timestamptz,
    attempts   integer NOT NULL DEFAULT 0,
    last_error text CHECK (char_length(last_error) <= 500),
    gave_up    boolean NOT NULL DEFAULT false
);
CREATE INDEX outbox_pending ON mail.outbox (created_at) WHERE sent_at IS NULL AND NOT gave_up;

GRANT USAGE ON SCHEMA mail TO pintt_notifier, pintt_admin;
GRANT SELECT, INSERT ON mail.messages TO pintt_notifier;
GRANT UPDATE (replied_at) ON mail.messages TO pintt_notifier;
GRANT USAGE ON SEQUENCE mail.messages_id_seq TO pintt_notifier;
GRANT SELECT, UPDATE (sent_at, attempts, last_error, gave_up) ON mail.outbox TO pintt_notifier;

GRANT SELECT ON mail.messages TO pintt_admin;
GRANT UPDATE (seen) ON mail.messages TO pintt_admin;
GRANT SELECT, INSERT ON mail.outbox TO pintt_admin;
GRANT USAGE ON SEQUENCE mail.outbox_id_seq TO pintt_admin;

-- notifier 讀得到信箱密碼（只有 mail.*）
CREATE POLICY notifier_mail ON config.secrets FOR SELECT TO pintt_notifier USING (key LIKE 'mail.%');
