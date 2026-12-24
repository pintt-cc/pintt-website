#!/bin/sh
# 後台「社群」頁與頻道推播的端對端測試：獨立的暫時環境（新的資料庫與密鑰），容器都在沒有對外連線的 Docker 網路裡，
# 所以不可能真的連到 Telegram、Discord 或 Anthropic。只有 admin-web 另外接一個網路，把後台入口開在本機 127.0.0.1:56443。
# 需要先建好映像檔（預設 :dev，可用環境變數換）：ADMIN_API_IMG、ADMIN_WEB_IMG、NOTIFIER_IMG、SEO_IMG、PUBLIC_API_IMG、PUBLIC_WEB_IMG。
#   scripts/e2e-social.sh          起環境、跑 scripts/e2e_social.py、收掉
#   scripts/e2e-social.sh keep     跑完不收（看畫面用；之後 scripts/e2e-social.sh down）
set -eu
cd "$(dirname "$0")/.."
ID=pintt-e2e-social
TMP="${TMPDIR:-/tmp}/$ID"
down() {
  for c in db public-api public-web admin-api admin-web notifier seo; do docker rm -f -v "$ID-$c" >/dev/null 2>&1 || true; done
  docker network rm "$ID" "$ID-edge" >/dev/null 2>&1 || true
  rm -rf "$TMP"
}
[ "${1:-}" = down ] && { down; exit 0; }
down
mkdir -p "$TMP/secrets"
for s in db_owner_pw db_crawler_pw db_public_pw db_imager_pw db_admin_pw db_notifier_pw db_member_pw db_backup_pw db_seo_pw ip_key totp_key secrets_key member_key; do
  openssl rand -hex 32 > "$TMP/secrets/$s"
done
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=127.0.0.1 -keyout "$TMP/secrets/admin_tls_key" -out "$TMP/secrets/admin_tls_crt" 2>/dev/null
chmod 755 "$TMP" "$TMP/secrets"; chmod 644 "$TMP/secrets"/*
# internal：這個網路上的容器連不到外面
docker network create --internal "$ID" >/dev/null
docker network create "$ID-edge" >/dev/null
run() { name="$1"; shift; docker run -d --name "$ID-$name" --network "$ID" --network-alias "$name" -v "$TMP/secrets:/run/secrets:ro" "$@" >/dev/null; }
run db -e POSTGRES_USER=pintt_owner -e POSTGRES_DB=pintt -e POSTGRES_PASSWORD_FILE=/run/secrets/db_owner_pw \
  -v "$PWD/db/init:/docker-entrypoint-initdb.d:ro" --tmpfs /var/lib/postgresql/data postgres:17.12-bookworm
i=0; until docker exec "$ID-db" psql -U pintt_owner -d pintt -h 127.0.0.1 -qtAc 'SELECT 1' >/dev/null 2>&1; do
  i=$((i+1)); [ $i -lt 60 ] || { echo "資料庫沒有起來"; exit 1; }; sleep 1; done
docker run --rm --network "container:$ID-db" -e PGHOST=127.0.0.1 -v "$TMP/secrets:/run/secrets:ro" \
  -v "$PWD/db/migrate.sh:/migrate.sh:ro" -v "$PWD/db/migrations:/migrations:ro" --entrypoint sh postgres:17.12-bookworm /migrate.sh | tail -1
docker exec -i "$ID-db" psql -U pintt_owner -d pintt -h 127.0.0.1 -v ON_ERROR_STOP=1 -q < scripts/e2e-social-seed.sql

DB="-e DB_HOST=db -e DB_NAME=pintt -e SECRETS_KEY_FILE=/run/secrets/secrets_key -e RUST_LOG=info"
# shellcheck disable=SC2086
run public-api $DB -e DB_USER=pintt_public -e DB_PASSWORD_FILE=/run/secrets/db_public_pw -e IP_KEY_FILE=/run/secrets/ip_key \
  -e TRUST_PROXY=true -e LISTEN=0.0.0.0:8082 -e THUMB_DIR=/data/thumbs "${PUBLIC_API_IMG:-pintt-public-api:dev}"
run public-web -e PUBLIC_API=http://public-api:8082 "${PUBLIC_WEB_IMG:-pintt-public-web:dev}"
ADMIN="$DB -e DB_USER=pintt_admin -e DB_PASSWORD_FILE=/run/secrets/db_admin_pw -e IP_KEY_FILE=/run/secrets/ip_key -e TOTP_KEY_FILE=/run/secrets/totp_key"
# shellcheck disable=SC2086
PW="$(docker run --rm --network "$ID" -v "$TMP/secrets:/run/secrets:ro" $ADMIN "${ADMIN_API_IMG:-pintt-admin-api:dev}" bootstrap e2e_admin \
      | sed -n 's/^初始密碼（只顯示這一次）：//p')"
[ -n "$PW" ] || { echo "bootstrap 失敗"; exit 1; }
# shellcheck disable=SC2086
run admin-api $ADMIN --read-only --cap-drop ALL "${ADMIN_API_IMG:-pintt-admin-api:dev}"
# shellcheck disable=SC2086
run notifier $DB -e DB_USER=pintt_notifier -e DB_PASSWORD_FILE=/run/secrets/db_notifier_pw -e AGENT_SOCKET=/nonexistent "${NOTIFIER_IMG:-pintt-notifier:dev}"
# shellcheck disable=SC2086
run seo $DB -e DB_USER=pintt_seo -e DB_PASSWORD_FILE=/run/secrets/db_seo_pw "${SEO_IMG:-pintt-seo:dev}"
docker run -d --name "$ID-admin-web" --network "$ID-edge" -p 127.0.0.1:56443:9443 -v "$TMP/secrets:/run/secrets:ro" \
  --read-only --tmpfs /tmp --user 65532:65532 "${ADMIN_WEB_IMG:-pintt-admin-web:dev}" >/dev/null
docker network connect "$ID" "$ID-admin-web"
i=0; until [ "$(curl -sk -o /dev/null -w "%{http_code}" https://127.0.0.1:56443/api/me 2>/dev/null)" = 401 ]; do
  i=$((i+1)); [ $i -lt 40 ] || { docker logs "$ID-admin-api" 2>&1 | tail -20; docker logs "$ID-admin-web" 2>&1 | tail -20; exit 1; }; sleep 1; done
st=0
python3 -I scripts/e2e_social.py https://127.0.0.1:56443 "$PW" "$ID" || st=$?
[ "${1:-}" = keep ] || down
exit $st
