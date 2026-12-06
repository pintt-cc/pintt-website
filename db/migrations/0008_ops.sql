-- 0008：維運——通知佇列、異常警報狀態、加密存放的第三方憑證、通知服務的資料庫角色

CREATE ROLE pintt_notifier LOGIN PASSWORD :'notifier_pw' NOINHERIT CONNECTION LIMIT 4;
GRANT CONNECT ON DATABASE pintt TO pintt_notifier;

CREATE SCHEMA ops;
REVOKE ALL ON SCHEMA ops FROM PUBLIC;

-- 要送出的通知（事件、警報、測試）。由 notifier 送到 ntfy，送出後保留一段時間供後台查看。
CREATE TABLE ops.notifications (
    id         bigserial PRIMARY KEY,
    created_at timestamptz NOT NULL DEFAULT now(),
    source     text NOT NULL CHECK (source IN ('event', 'alert', 'test')),
    kind       text NOT NULL CHECK (kind ~ '^[a-z0-9_.]{1,64}$'),
    title      text NOT NULL CHECK (char_length(title) <= 200),
    message    text NOT NULL CHECK (char_length(message) <= 4000),
    priority   smallint NOT NULL DEFAULT 3 CHECK (priority BETWEEN 1 AND 5),
    tags       text[] NOT NULL DEFAULT '{}',
    sent_at    timestamptz,
    attempts   smallint NOT NULL DEFAULT 0,
    last_error text,
    gave_up    boolean NOT NULL DEFAULT false
);
CREATE INDEX notifications_pending ON ops.notifications (id) WHERE sent_at IS NULL AND NOT gave_up;
CREATE INDEX notifications_created ON ops.notifications (created_at DESC);

-- 每種異常一列：是否正在發生、何時開始、上次通知時間
CREATE TABLE ops.alerts (
    key          text PRIMARY KEY,
    firing       boolean NOT NULL,
    since        timestamptz NOT NULL DEFAULT now(),
    last_sent_at timestamptz,
    detail       text,
    checked_at   timestamptz NOT NULL DEFAULT now()
);

-- 第三方憑證：應用層加密（AAD 綁定 key）。後台只能寫、不能讀回明文。
CREATE TABLE config.secrets (
    key        text PRIMARY KEY CHECK (key ~ '^[a-z0-9_.]{1,64}$'),
    value_enc  bytea NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by integer REFERENCES admin.users (id)
);

-- ---------- 權限：後台 ----------
GRANT USAGE ON SCHEMA ops TO pintt_admin;
GRANT SELECT, INSERT ON ops.notifications TO pintt_admin;
GRANT USAGE ON SEQUENCE ops.notifications_id_seq TO pintt_admin;
GRANT SELECT ON ops.alerts TO pintt_admin;
GRANT SELECT (key, updated_at, updated_by), INSERT, DELETE ON config.secrets TO pintt_admin;

-- ---------- 權限：通知服務（只讀得到偵測需要的欄位）----------
GRANT USAGE ON SCHEMA ops, config, archive, admin TO pintt_notifier;
GRANT SELECT, INSERT, DELETE ON ops.notifications TO pintt_notifier;
GRANT UPDATE (sent_at, attempts, last_error, gave_up) ON ops.notifications TO pintt_notifier;
GRANT USAGE ON SEQUENCE ops.notifications_id_seq TO pintt_notifier;
GRANT SELECT, INSERT, UPDATE ON ops.alerts TO pintt_notifier;
GRANT SELECT ON config.settings, config.secrets TO pintt_notifier;
GRANT SELECT (id, name, enabled, last_scan_at) ON archive.boards TO pintt_notifier;
GRANT SELECT (id, state, next_check_at) ON archive.articles TO pintt_notifier;
CREATE POLICY notifier_read ON archive.articles FOR SELECT TO pintt_notifier USING (true);
GRANT SELECT (action, at) ON admin.audit_log TO pintt_notifier;
GRANT EXECUTE ON FUNCTION admin.audit_verify() TO pintt_notifier;
