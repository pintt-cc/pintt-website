-- 0006：網站設定。只存「改過的值」，預設值與範圍登記在程式（pintt-common::settings）。
-- 每次變更由觸發器寫入歷史表（誰、何時、舊值、新值）；歷史表不可修改。

CREATE SCHEMA config;
REVOKE ALL ON SCHEMA config FROM PUBLIC;

CREATE TABLE config.settings (
    key        text PRIMARY KEY CHECK (key ~ '^[a-z0-9_.]{1,100}$'),
    value      jsonb NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by integer REFERENCES admin.users (id)
);

CREATE TABLE config.settings_history (
    id         bigserial PRIMARY KEY,
    key        text NOT NULL,
    old_value  jsonb,              -- NULL = 原本是預設值
    new_value  jsonb,              -- NULL = 還原成預設值
    changed_at timestamptz NOT NULL DEFAULT now(),
    changed_by integer REFERENCES admin.users (id)
);

CREATE FUNCTION config.settings_track() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, config AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        INSERT INTO config.settings_history (key, old_value, new_value, changed_by)
        VALUES (OLD.key, OLD.value, NULL, nullif(current_setting('pintt.actor_id', true), '')::integer);
        RETURN OLD;
    END IF;
    INSERT INTO config.settings_history (key, old_value, new_value, changed_by)
    VALUES (NEW.key, CASE WHEN TG_OP = 'UPDATE' THEN OLD.value END, NEW.value, NEW.updated_by);
    RETURN NEW;
END $$;
CREATE TRIGGER settings_track AFTER INSERT OR UPDATE OR DELETE ON config.settings
    FOR EACH ROW EXECUTE FUNCTION config.settings_track();

CREATE FUNCTION config.history_forbid() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '設定歷史不可修改或刪除';
END $$;
CREATE TRIGGER history_no_update BEFORE UPDATE OR DELETE OR TRUNCATE ON config.settings_history
    FOR EACH STATEMENT EXECUTE FUNCTION config.history_forbid();

GRANT USAGE ON SCHEMA config TO pintt_crawler, pintt_imager, pintt_admin, pintt_public;
GRANT SELECT ON config.settings TO pintt_crawler, pintt_imager, pintt_admin, pintt_public;
GRANT INSERT, UPDATE, DELETE ON config.settings TO pintt_admin;
GRANT SELECT ON config.settings_history TO pintt_admin;

-- 後台顯示資料庫結構版本
GRANT USAGE ON SCHEMA meta TO pintt_admin;
GRANT SELECT ON meta.schema_migrations TO pintt_admin;
