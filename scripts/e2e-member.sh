#!/bin/sh
# 會員 API 端對端測試：獨立的暫時資料庫與服務，不碰正式資料。信件寫成檔案（MAIL_OUTBOX）。
# 需要先 `docker compose build member-api`。用 root 執行。
set -eu
cd "$(dirname "$0")/.."
ID="pintt-e2em-$$"
TMP="$(mktemp -d)"
cleanup() { docker rm -f -v "$ID-db" "$ID-api" >/dev/null 2>&1 || true; docker network rm "$ID" >/dev/null 2>&1 || true; rm -rf "$TMP"; }
trap cleanup EXIT
mkdir -p "$TMP/secrets" "$TMP/mail"
for s in db_owner_pw db_crawler_pw db_public_pw db_imager_pw db_admin_pw db_notifier_pw db_member_pw db_backup_pw ip_key totp_key secrets_key member_key; do
  openssl rand -hex 32 > "$TMP/secrets/$s"
done
chmod 755 "$TMP" "$TMP/secrets"; chmod 644 "$TMP/secrets"/*; chmod 777 "$TMP/mail"
docker network create --subnet "10.252.$(( $$ % 250 )).0/24" "$ID" >/dev/null
docker run -d --name "$ID-db" --network "$ID" --network-alias db \
  -e POSTGRES_USER=pintt_owner -e POSTGRES_DB=pintt -e POSTGRES_PASSWORD_FILE=/run/secrets/db_owner_pw \
  -v "$TMP/secrets:/run/secrets:ro" -v "$PWD/db/init:/docker-entrypoint-initdb.d:ro" postgres:17.12-bookworm >/dev/null
i=0; until docker exec "$ID-db" pg_isready -U pintt_owner -d pintt -h 127.0.0.1 >/dev/null 2>&1; do
  i=$((i+1)); [ $i -lt 60 ] || { echo "資料庫沒有起來"; exit 1; }; sleep 1; done
sleep 2
docker run --rm --network "$ID" -u 65532:65532 -v "$TMP/secrets:/run/secrets:ro" \
  -v "$PWD/db/migrate.sh:/migrate.sh:ro" -v "$PWD/db/migrations:/migrations:ro" --entrypoint sh postgres:17.12-bookworm /migrate.sh >/dev/null
docker exec "$ID-db" psql -U pintt_owner -d pintt -qc \
  "INSERT INTO config.settings (key, value) VALUES ('member.base_url', '\"https://test.invalid\"')"
docker run -d --name "$ID-api" --network "$ID" -v "$TMP/secrets:/run/secrets:ro" -v "$TMP/mail:/mail" \
  -e DB_HOST=db -e DB_USER=pintt_member -e DB_PASSWORD_FILE=/run/secrets/db_member_pw \
  -e MEMBER_KEY_FILE=/run/secrets/member_key -e SECRETS_KEY_FILE=/run/secrets/secrets_key \
  -e MAIL_OUTBOX=/mail -e COOKIE_SECURE=false -e TRUST_PROXY=true -e ALLOWED_ORIGIN=https://test.invalid \
  --read-only --cap-drop ALL pintt-member-api:dev >/dev/null
IP="$(docker inspect -f "{{(index .NetworkSettings.Networks \"$ID\").IPAddress}}" "$ID-api")"
i=0; until curl -sf "http://$IP:8083/healthz" >/dev/null; do i=$((i+1)); [ $i -lt 30 ] || { docker logs "$ID-api"; exit 1; }; sleep 1; done
python3 -I scripts/e2e_member.py "http://$IP:8083" "$TMP/mail" "$ID-db"
