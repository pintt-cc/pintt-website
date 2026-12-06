#!/bin/sh
# 建立各服務專用的資料庫角色。只在資料庫第一次初始化時執行。
# 密碼由 Docker secrets 提供，不出現在環境變數或程式碼裡。
set -eu

psql -v ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname "$POSTGRES_DB" \
  -v crawler_pw="$(cat /run/secrets/db_crawler_pw)" \
  -v public_pw="$(cat /run/secrets/db_public_pw)" <<'EOSQL'
CREATE ROLE pintt_crawler LOGIN PASSWORD :'crawler_pw' NOINHERIT CONNECTION LIMIT 8;
CREATE ROLE pintt_public  LOGIN PASSWORD :'public_pw'  NOINHERIT CONNECTION LIMIT 16;
EOSQL
