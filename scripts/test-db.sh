#!/bin/sh
# 隔離的測試資料庫：資料放在記憶體（容器刪掉就沒了），套用 db/init 與全部 db/migrations，各角色密碼都是 test。
# 需要資料庫的測試（冷儲存重寫、圖片搬移）看環境變數 PINTT_TEST_DB，沒設定就自動略過。
#
#   scripts/test-db.sh up      起資料庫、套用 migrations，印出要設定的 PINTT_TEST_DB
#   scripts/test-db.sh down    刪掉
#
# 測試會清空文章、冷儲存與圖片相關的表，所以只接受 127.0.0.1／localhost、而且有 meta.test_database 這張記號表的資料庫
# （這個腳本建的才有）。
set -eu
cd "$(dirname "$0")/.."
NAME="${PINTT_TEST_DB_NAME:-pintt-testdb}"
PORT="${PINTT_TEST_DB_PORT:-55432}"
IMAGE=postgres:17.12-bookworm

case "${1:-}" in
  up)
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    S="$(mktemp -d)"
    for r in owner crawler public imager admin notifier member backup seo; do printf test > "$S/db_${r}_pw"; done
    chmod 755 "$S"; chmod 644 "$S"/*
    docker run -d --name "$NAME" -p "127.0.0.1:$PORT:5432" --tmpfs /var/lib/postgresql/data \
      -e POSTGRES_USER=pintt_owner -e POSTGRES_DB=pintt -e POSTGRES_PASSWORD_FILE=/run/secrets/db_owner_pw \
      -v "$S":/run/secrets:ro -v "$PWD/db/init":/docker-entrypoint-initdb.d:ro "$IMAGE" >/dev/null
    i=0
    until docker exec "$NAME" psql -U pintt_owner -d pintt -h 127.0.0.1 -qtAc 'SELECT 1' >/dev/null 2>&1; do
      i=$((i + 1)); [ "$i" -lt 60 ] || { echo "資料庫沒有起來" >&2; docker logs "$NAME" | tail -20 >&2; exit 1; }
      sleep 1
    done
    docker run --rm --network "container:$NAME" -e PGHOST=127.0.0.1 \
      -v "$S":/run/secrets:ro -v "$PWD/db/migrate.sh":/migrate.sh:ro -v "$PWD/db/migrations":/migrations:ro \
      --entrypoint sh "$IMAGE" /migrate.sh | tail -1
    rm -rf "$S"
    # 記號：測試只在有這張表的資料庫上執行（會清空資料）
    docker exec "$NAME" psql -U pintt_owner -d pintt -h 127.0.0.1 -qc 'CREATE TABLE meta.test_database (created_at timestamptz DEFAULT now())'
    echo "export PINTT_TEST_DB=postgres://pintt_owner:test@127.0.0.1:$PORT/pintt"
    ;;
  down)
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    ;;
  *)
    echo "用法：$0 up|down" >&2; exit 2
    ;;
esac
