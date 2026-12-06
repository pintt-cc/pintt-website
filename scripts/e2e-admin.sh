#!/bin/sh
# 後台 API 端對端測試：在獨立的暫時環境（新的資料庫、新的密鑰、獨立 Docker 網路）裡跑，
# 不碰正式資料。需要先 `docker compose build admin-api`。用 root 執行。
set -eu
cd "$(dirname "$0")/.."

ID="pintt-e2e-$$"
TMP="$(mktemp -d)"
cleanup() {
  docker rm -f -v "$ID-db" "$ID-api" >/dev/null 2>&1 || true
  docker network rm "$ID" >/dev/null 2>&1 || true
  rm -rf "$TMP"
}
trap cleanup EXIT

mkdir -p "$TMP/secrets"
for s in db_owner_pw db_crawler_pw db_public_pw db_imager_pw db_admin_pw db_notifier_pw db_member_pw db_backup_pw ip_key totp_key secrets_key member_key; do
  openssl rand -hex 32 > "$TMP/secrets/$s"
done
chmod 755 "$TMP" "$TMP/secrets"; chmod 644 "$TMP/secrets"/*

# 主機上 Docker 預設位址池已用完，測試網路指定一個不常用的私有網段
SUBNET="10.254.$(( $$ % 250 )).0/24"
docker network create --subnet "$SUBNET" "$ID" >/dev/null
docker run -d --name "$ID-db" --network "$ID" --network-alias db \
  -e POSTGRES_USER=pintt_owner -e POSTGRES_DB=pintt -e POSTGRES_PASSWORD_FILE=/run/secrets/db_owner_pw \
  -v "$TMP/secrets:/run/secrets:ro" -v "$PWD/db/init:/docker-entrypoint-initdb.d:ro" \
  postgres:17.12-bookworm >/dev/null
i=0; until docker exec "$ID-db" pg_isready -U pintt_owner -d pintt -h 127.0.0.1 >/dev/null 2>&1; do
  i=$((i+1)); [ $i -lt 60 ] || { echo "資料庫沒有起來"; exit 1; }; sleep 1; done
sleep 2

docker run --rm --network "$ID" -u 65532:65532 -v "$TMP/secrets:/run/secrets:ro" \
  -v "$PWD/db/migrate.sh:/migrate.sh:ro" -v "$PWD/db/migrations:/migrations:ro" \
  --entrypoint sh postgres:17.12-bookworm /migrate.sh

API_ENV="-e DB_HOST=db -e DB_USER=pintt_admin -e DB_PASSWORD_FILE=/run/secrets/db_admin_pw
 -e IP_KEY_FILE=/run/secrets/ip_key -e TOTP_KEY_FILE=/run/secrets/totp_key
 -e SECRETS_KEY_FILE=/run/secrets/secrets_key"
# shellcheck disable=SC2086
PW="$(docker run --rm --network "$ID" -v "$TMP/secrets:/run/secrets:ro" $API_ENV pintt-admin-api:dev bootstrap e2e_admin \
      | sed -n 's/^初始密碼（只顯示這一次）：//p')"
[ -n "$PW" ] || { echo "bootstrap 失敗"; exit 1; }

# 測試環境沒有 HTTPS，所以關掉 Secure（正式環境預設開啟）
# shellcheck disable=SC2086
docker run -d --name "$ID-api" --network "$ID" -v "$TMP/secrets:/run/secrets:ro" $API_ENV \
  -e COOKIE_SECURE=false --read-only --cap-drop ALL pintt-admin-api:dev >/dev/null
IP="$(docker inspect -f "{{(index .NetworkSettings.Networks \"$ID\").IPAddress}}" "$ID-api")"
i=0; until curl -sf "http://$IP:8081/healthz" >/dev/null; do
  i=$((i+1)); [ $i -lt 30 ] || { docker logs "$ID-api"; exit 1; }; sleep 1; done

python3 -I scripts/e2e_admin.py "http://$IP:8081" "$PW" "$ID-db"
