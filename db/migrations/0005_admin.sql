-- 0005：後台（管理員、Session、稽核紀錄）與後台用的資料庫角色

CREATE ROLE pintt_admin LOGIN PASSWORD :'admin_pw' NOINHERIT CONNECTION LIMIT 8;
GRANT CONNECT ON DATABASE pintt TO pintt_admin;

CREATE SCHEMA admin;
REVOKE ALL ON SCHEMA admin FROM PUBLIC;

CREATE TYPE admin.role AS ENUM ('super', 'reviewer', 'observer');

CREATE TABLE admin.users (
    id              serial PRIMARY KEY,
    username        text NOT NULL UNIQUE CHECK (username ~ '^[a-z0-9_]{3,32}$'),
    password_hash   text NOT NULL,                 -- Argon2id（PHC 字串）
    must_change_pw  boolean NOT NULL DEFAULT true, -- 初始密碼／重設後必須自己改
    totp_enc        bytea,                         -- 加密後的 TOTP 金鑰；NULL = 還沒設定
    totp_last_step  bigint NOT NULL DEFAULT 0,     -- 防止同一組驗證碼被重複使用
    role            admin.role NOT NULL,
    disabled        boolean NOT NULL DEFAULT false,
    failed_logins   smallint NOT NULL DEFAULT 0,
    locked_until    timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    last_login_at   timestamptz
);

CREATE TABLE admin.recovery_codes (
    user_id   integer NOT NULL REFERENCES admin.users (id) ON DELETE CASCADE,
    code_hash bytea NOT NULL,      -- SHA-256（復原碼本身是高熵亂數，不需要慢雜湊）
    used_at   timestamptz,
    PRIMARY KEY (user_id, code_hash)
);

-- Session：資料庫只存 token 的雜湊；cookie 外洩以外的情況（例如資料庫備份外流）拿不到可用的 token
CREATE TABLE admin.sessions (
    token_hash   bytea PRIMARY KEY,
    user_id      integer NOT NULL REFERENCES admin.users (id) ON DELETE CASCADE,
    stage        text NOT NULL CHECK (stage IN ('password', 'enroll', 'full')),
    created_at   timestamptz NOT NULL DEFAULT now(),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    reauth_at    timestamptz,     -- 敏感操作前再輸入一次 TOTP 的時間
    pending_totp_enc bytea,       -- 設定 TOTP 途中、尚未確認的金鑰（加密）
    ip           inet,
    user_agent   text
);
CREATE INDEX sessions_user ON admin.sessions (user_id);

-- ---------- 稽核紀錄：只能新增，每筆串連前一筆的雜湊 ----------
CREATE TABLE admin.audit_log (
    id          bigint PRIMARY KEY,
    at          timestamptz NOT NULL,
    actor_id    integer REFERENCES admin.users (id),
    actor_name  text,                 -- 帳號被刪也看得出是誰
    action      text NOT NULL,
    target_type text,
    target_id   text,
    detail      jsonb NOT NULL DEFAULT '{}',
    ip          inet,
    prev_hash   bytea NOT NULL,
    hash        bytea NOT NULL
);
CREATE SEQUENCE admin.audit_log_id_seq OWNED BY admin.audit_log.id;

CREATE FUNCTION admin.audit_row_hash(prev bytea, id bigint, at timestamptz, actor_id integer, actor_name text,
                                     action text, target_type text, target_id text, detail jsonb, ip inet)
RETURNS bytea LANGUAGE sql IMMUTABLE AS $$
    SELECT sha256(prev || convert_to(concat_ws(chr(31),
        id::text,
        to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US'),
        coalesce(actor_id::text, ''), coalesce(actor_name, ''), action,
        coalesce(target_type, ''), coalesce(target_id, ''), detail::text, coalesce(host(ip), '')), 'UTF8'))
$$;

-- 用鎖串成單一順序：編號與前一筆雜湊都在鎖內決定，併發寫入也不會亂序
CREATE FUNCTION admin.audit_chain() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, admin AS $$
DECLARE
    prev bytea;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('pintt.audit_log'));
    SELECT hash INTO prev FROM admin.audit_log ORDER BY id DESC LIMIT 1;
    NEW.id := nextval('admin.audit_log_id_seq');
    NEW.at := clock_timestamp();
    NEW.prev_hash := coalesce(prev, '\x'::bytea);
    NEW.hash := admin.audit_row_hash(NEW.prev_hash, NEW.id, NEW.at, NEW.actor_id, NEW.actor_name,
                                     NEW.action, NEW.target_type, NEW.target_id, NEW.detail, NEW.ip);
    RETURN NEW;
END $$;
CREATE TRIGGER audit_chain BEFORE INSERT ON admin.audit_log FOR EACH ROW EXECUTE FUNCTION admin.audit_chain();

CREATE FUNCTION admin.audit_forbid() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '稽核紀錄不可修改或刪除';
END $$;
CREATE TRIGGER audit_no_update BEFORE UPDATE OR DELETE OR TRUNCATE ON admin.audit_log
    FOR EACH STATEMENT EXECUTE FUNCTION admin.audit_forbid();

-- 驗證整條鏈：回傳第一筆對不上的 id（NULL = 完整）
CREATE FUNCTION admin.audit_verify() RETURNS bigint
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, admin AS $$
DECLARE
    r record;
    prev bytea := '\x';
BEGIN
    FOR r IN SELECT * FROM admin.audit_log ORDER BY id LOOP
        IF r.prev_hash <> prev OR r.hash <> admin.audit_row_hash(r.prev_hash, r.id, r.at, r.actor_id, r.actor_name,
                r.action, r.target_type, r.target_id, r.detail, r.ip) THEN
            RETURN r.id;
        END IF;
        prev := r.hash;
    END LOOP;
    RETURN NULL;
END $$;

-- ---------- 撤下：記住撤下前的狀態，恢復時還原 ----------
ALTER TABLE archive.articles
    ADD COLUMN state_before_takedown archive.article_state,
    ADD COLUMN purged_at timestamptz;
ALTER TABLE archive.pushes ADD COLUMN masked_by integer REFERENCES admin.users (id);

-- ---------- 權限：後台 ----------
GRANT USAGE ON SCHEMA admin, archive TO pintt_admin;
GRANT SELECT, INSERT, UPDATE ON admin.users TO pintt_admin;
GRANT USAGE ON SEQUENCE admin.users_id_seq TO pintt_admin;
GRANT SELECT, INSERT, UPDATE, DELETE ON admin.recovery_codes, admin.sessions TO pintt_admin;
GRANT SELECT, INSERT ON admin.audit_log TO pintt_admin;          -- 只能新增
GRANT EXECUTE ON FUNCTION admin.audit_verify() TO pintt_admin;

GRANT SELECT ON ALL TABLES IN SCHEMA archive TO pintt_admin;
GRANT UPDATE (state, state_before_takedown, public_hidden, purged_at, next_check_at,
              latest_body, latest_sha256, ip_enc, title, author, index_title)
    ON archive.articles TO pintt_admin;
GRANT UPDATE (masked_at, mask_note, masked_by) ON archive.pushes TO pintt_admin;
GRANT DELETE ON archive.article_versions, archive.pushes, archive.article_links TO pintt_admin;
GRANT UPDATE (enabled) ON archive.image_hosts TO pintt_admin;
GRANT INSERT ON archive.image_hosts TO pintt_admin;
GRANT UPDATE (enabled) ON archive.boards TO pintt_admin;

-- articles 開了 RLS：後台看得到全部
CREATE POLICY admin_all ON archive.articles TO pintt_admin USING (true) WITH CHECK (true);
