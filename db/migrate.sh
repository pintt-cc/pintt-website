#!/bin/sh
# 依序套用 db/migrations/*.sql（每個檔案一個交易）。由 compose 的 migrate 服務執行。
# 已套用的版本記錄在 meta.schema_migrations。各角色密碼由 Docker secrets 以 psql 變數傳入，
# 不會出現在環境變數、指令列參數或記錄裡。
set -eu

export PGHOST="${PGHOST:-db}" PGDATABASE="${PGDATABASE:-pintt}" PGUSER="${PGUSER:-pintt_owner}"
PGPASSWORD="$(cat /run/secrets/db_owner_pw)"
export PGPASSWORD

q() { psql -X -v ON_ERROR_STOP=1 -qtA "$@"; }

q <<'EOSQL'
CREATE SCHEMA IF NOT EXISTS meta;
REVOKE ALL ON SCHEMA meta FROM PUBLIC;
CREATE TABLE IF NOT EXISTS meta.schema_migrations (
    version    text PRIMARY KEY,
    applied_at timestamptz NOT NULL DEFAULT now()
);
-- 舊版（v1 由 docker-entrypoint-initdb.d 建立）的資料庫：把 0001 標記為已套用
INSERT INTO meta.schema_migrations (version)
SELECT '0001_schema' WHERE to_regnamespace('archive') IS NOT NULL
ON CONFLICT DO NOTHING;
EOSQL

for f in /migrations/*.sql; do
  v="$(basename "$f" .sql)"
  case "$v" in *[!A-Za-z0-9_]*) echo "不合法的檔名：$f" >&2; exit 1;; esac
  done_already="$(q -c "SELECT 1 FROM meta.schema_migrations WHERE version = '$v'")"
  [ -n "$done_already" ] && continue
  echo "套用 $v"
  {
    cat "$f"
    printf "\nINSERT INTO meta.schema_migrations (version) VALUES ('%s');\n" "$v"
  } | q -1 \
      -v crawler_pw="$(cat /run/secrets/db_crawler_pw)" \
      -v public_pw="$(cat /run/secrets/db_public_pw)" \
      -v imager_pw="$(cat /run/secrets/db_imager_pw)" \
      -v admin_pw="$(cat /run/secrets/db_admin_pw)" \
      -v notifier_pw="$(cat /run/secrets/db_notifier_pw)" \
      -v member_pw="$(cat /run/secrets/db_member_pw)" \
      -v backup_pw="$(cat /run/secrets/db_backup_pw)" \
      -v seo_pw="$(cat /run/secrets/db_seo_pw)"
done
echo "資料庫結構已是最新"
