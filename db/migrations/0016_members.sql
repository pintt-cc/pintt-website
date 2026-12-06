-- 0016：會員
-- - 帳號＋密碼（Argon2id）＋強制 TOTP＋復原碼；註冊時驗證一次 Email，資料庫只存 Email 的帶金鑰雜湊（防重複註冊用）
-- - 每位會員 8 個權限開關（新會員的預設值在網站設定 member.default.*），後台可逐人調整、封鎖
-- - 登入／註冊事件記錄（防濫用），保留天數由網站設定決定

CREATE ROLE pintt_member LOGIN PASSWORD :'member_pw' NOINHERIT CONNECTION LIMIT 8;
GRANT CONNECT ON DATABASE pintt TO pintt_member;

CREATE SCHEMA members;
REVOKE ALL ON SCHEMA members FROM PUBLIC;

CREATE TABLE members.accounts (
    id                bigserial PRIMARY KEY,
    username          text NOT NULL UNIQUE CHECK (username ~ '^[a-z0-9_]{3,20}$'),
    password_hash     text NOT NULL,
    email_hash        bytea NOT NULL UNIQUE,           -- HMAC(金鑰, 小寫 Email)；原文不存
    email_verified_at timestamptz,
    totp_enc          bytea,
    totp_last_step    bigint NOT NULL DEFAULT 0,
    status            text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'active', 'blocked')),
    blocked_reason    text CHECK (char_length(blocked_reason) <= 500),
    blocked_at        timestamptz,
    blocked_by        integer REFERENCES admin.users (id),
    -- 瀏覽權限
    perm_alive_new    boolean NOT NULL,   -- 還在 PTT 上、未滿 3 天
    perm_alive_old    boolean NOT NULL,   -- 還在 PTT 上、滿 3 天
    perm_del_expired  boolean NOT NULL,   -- 已刪除：過期（PTT 文章數上限）
    perm_del_self     boolean NOT NULL,   -- 已刪除：作者自刪
    perm_del_mod      boolean NOT NULL,   -- 已刪除：板主刪除
    perm_del_unknown  boolean NOT NULL,   -- 已刪除：原因不明
    perm_images       boolean NOT NULL,   -- 看我們備份的圖片
    perm_board        boolean NOT NULL,   -- 看整個看板（不只爆文）
    failed_logins     smallint NOT NULL DEFAULT 0,
    locked_until      timestamptz,
    created_at        timestamptz NOT NULL DEFAULT now(),
    last_login_at     timestamptz,
    signup_ip_hash    bytea
);
CREATE INDEX accounts_created ON members.accounts (created_at DESC);

CREATE TABLE members.recovery_codes (
    member_id bigint NOT NULL REFERENCES members.accounts (id) ON DELETE CASCADE,
    code_hash bytea NOT NULL,
    used_at   timestamptz,
    PRIMARY KEY (member_id, code_hash)
);

CREATE TABLE members.sessions (
    token_hash       bytea PRIMARY KEY,
    member_id        bigint NOT NULL REFERENCES members.accounts (id) ON DELETE CASCADE,
    stage            text NOT NULL CHECK (stage IN ('password', 'enroll', 'full')),
    created_at       timestamptz NOT NULL DEFAULT now(),
    last_seen_at     timestamptz NOT NULL DEFAULT now(),
    pending_totp_enc bytea,
    ip_hash          bytea,
    user_agent       text CHECK (char_length(user_agent) <= 300)
);
CREATE INDEX member_sessions_member ON members.sessions (member_id);

-- Email 驗證：信裡的連結帶一次性 token，資料庫只存雜湊
CREATE TABLE members.email_tokens (
    token_hash bytea PRIMARY KEY,
    member_id  bigint NOT NULL REFERENCES members.accounts (id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL,
    used_at    timestamptz
);

-- 事件（註冊、登入成功／失敗、驗證、封鎖）：給後台監看與防濫用
CREATE TABLE members.events (
    id        bigserial PRIMARY KEY,
    at        timestamptz NOT NULL DEFAULT now(),
    member_id bigint REFERENCES members.accounts (id) ON DELETE SET NULL,
    kind      text NOT NULL CHECK (kind ~ '^[a-z_]{1,40}$'),
    ip_hash   bytea,
    detail    jsonb NOT NULL DEFAULT '{}'
);
CREATE INDEX member_events_member ON members.events (member_id, at DESC);
CREATE INDEX member_events_at ON members.events (at);
CREATE INDEX member_events_ip ON members.events (ip_hash, at DESC);

-- ---------- 權限：會員服務 ----------
GRANT USAGE ON SCHEMA members, config TO pintt_member;
GRANT SELECT, INSERT, UPDATE ON members.accounts TO pintt_member;
GRANT USAGE ON SEQUENCE members.accounts_id_seq, members.events_id_seq TO pintt_member;
GRANT SELECT, INSERT, UPDATE, DELETE ON members.recovery_codes, members.sessions, members.email_tokens TO pintt_member;
GRANT SELECT, INSERT, DELETE ON members.events TO pintt_member;
GRANT SELECT ON config.settings TO pintt_member;
GRANT SELECT (key, value_enc) ON config.secrets TO pintt_member;
CREATE POLICY member_keys ON config.secrets FOR SELECT TO pintt_member USING (key LIKE 'resend.%' OR key LIKE 'turnstile.%');

-- ---------- 權限：後台 ----------
GRANT USAGE ON SCHEMA members TO pintt_admin;
-- 讀不到密碼雜湊與 TOTP 金鑰
GRANT SELECT (id, username, email_verified_at, status, blocked_reason, blocked_at, blocked_by,
              perm_alive_new, perm_alive_old, perm_del_expired, perm_del_self, perm_del_mod, perm_del_unknown,
              perm_images, perm_board, failed_logins, locked_until, created_at, last_login_at, signup_ip_hash,
              totp_last_step)
    ON members.accounts TO pintt_admin;
GRANT UPDATE (status, blocked_reason, blocked_at, blocked_by,
              perm_alive_new, perm_alive_old, perm_del_expired, perm_del_self, perm_del_mod, perm_del_unknown,
              perm_images, perm_board, failed_logins, locked_until)
    ON members.accounts TO pintt_admin;
GRANT SELECT, DELETE ON members.sessions TO pintt_admin;
GRANT SELECT ON members.events TO pintt_admin;
GRANT INSERT ON members.events TO pintt_admin;
GRANT USAGE ON SEQUENCE members.events_id_seq TO pintt_admin;
