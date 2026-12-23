#!/bin/sh
# 在這台（建置機）編譯映像檔，傳到正式機並啟動。正式機上不需要原始碼、也不編譯。
#
# 用法：scripts/ship.sh <ssh 目標> [服務…]
#   scripts/ship.sh root@203.0.113.5                 # 全部服務
#   scripts/ship.sh root@203.0.113.5 imager backup   # 只更新這兩個
#
# 環境變數：
#   PINTT_DIR     正式機上的目錄（預設 /root/pintt/pintt-mirror）
#   PINTT_SUDO    正式機上執行 docker 前面要加的指令，例如 "sudo -n"（用一般帳號登入時）
#   SHIP_GZIP     壓縮等級 1–9（預設 1：上傳頻寬小時改 6 會小一些、但比較慢）
#
# 正式機第一次使用前要先準備好（見 docs/deploy.md）：Docker、.env、secrets/。
# 這個腳本只同步 compose.yaml、db/（資料庫遷移）與 scripts/，不會動到正式機的 .env 與 secrets/。
set -eu
cd "$(dirname "$0")/.."

[ $# -ge 1 ] || { sed -n '2,15p' "$0"; exit 1; }
TARGET=$1
shift
DIR=${PINTT_DIR:-/root/pintt/pintt-mirror}
SUDO=${PINTT_SUDO:-}
GZ=${SHIP_GZIP:-1}

GIT_COMMIT="$(git rev-parse --short HEAD)$(git diff --quiet HEAD -- . ':!secrets' || echo -dirty)"
BUILD_TIME="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
export GIT_COMMIT BUILD_TIME

echo "== 1/4 建置映像檔（$GIT_COMMIT）"
docker compose build "$@"

# 這次要傳的映像檔：只算本專案自己建置的（postgres 等公開映像檔由正式機自己拉）
IMAGES=$(docker compose config --images "$@" | grep '^pintt-' | sort -u)
[ -n "$IMAGES" ] || { echo "沒有要傳的映像檔"; exit 1; }

echo "== 2/4 同步 compose.yaml、db/、scripts/ 到 $TARGET:$DIR"
tar -cf - compose.yaml db scripts | ssh "$TARGET" "$SUDO mkdir -p '$DIR' && $SUDO tar -C '$DIR' -xf - --no-same-owner"

echo "== 3/4 傳送映像檔："$IMAGES
docker save $IMAGES | gzip -"$GZ" | ssh "$TARGET" "gunzip | $SUDO docker load"

echo "== 4/4 啟動（資料庫遷移會自動先跑），並把這版另外標成 :$GIT_COMMIT（出問題時 scripts/release.sh rollback 切回舊版）"
ssh "$TARGET" "$SUDO sh -c 'cd \"$DIR\" && docker compose up -d --no-build $* && sh scripts/release.sh tag $GIT_COMMIT $(echo $IMAGES) && docker compose ps'"
