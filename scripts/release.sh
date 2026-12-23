#!/bin/sh
# 正式機上的版本管理：每次部署把映像檔另外標上 commit 編號，保留最近幾版，出問題時一行切回舊版。
# 執行中的永遠是 :dev 標籤（compose.yaml 寫的）；其他標籤只是留著備用。服務 <svc> 的映像檔一律叫 pintt-<svc>。
#
# 用法（在正式機的專案目錄執行，需要能用 docker）：
#   scripts/release.sh tag <版本> <映像檔…>    # 部署後呼叫：把 :dev 另外標成 :<版本>，再清掉太舊的版本（ship.sh 會自動呼叫）
#   scripts/release.sh list                    # 列出每個服務留著哪些版本（★ = 目前執行中）
#   scripts/release.sh rollback <版本> [服務…] # 把這些服務切回指定版本並重啟；沒寫服務 = 所有有這個版本的服務
#
# 環境變數：KEEP 每個映像檔保留幾個版本（預設 3，不含 :dev）
#
# 注意：資料庫遷移只會往前。回退到加入某個遷移之前的版本，通常仍可運作（新欄位舊版不會用到），
# 但若遷移刪除或改名了欄位，舊版會出錯；這種情況請修正後重新部署，不要回退。
set -eu
cd "$(dirname "$0")/.."
KEEP=${KEEP:-3}

valid_tag() { printf '%s' "$1" | grep -Eq '^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$'; }

# 某個映像檔的版本標籤，新的在前（依建置時間）
versions() {
  docker image ls "$1" --format '{{.CreatedAt}}|{{.Tag}}' | sort -r | cut -d'|' -f2 | grep -v '^dev$' | grep -v '^<none>$' || true
}

cmd=${1:-}
case "$cmd" in
  tag)
    [ $# -ge 3 ] || { sed -n '5,8p' "$0"; exit 1; }
    ver=$2; shift 2
    valid_tag "$ver" || { echo "版本名稱不合法：$ver"; exit 1; }
    for img in "$@"; do
      repo=${img%%:*}
      docker tag "$repo:dev" "$repo:$ver"
      versions "$repo" | tail -n +"$((KEEP + 1))" | while read -r old; do
        [ "$old" = "$ver" ] && continue
        if docker rmi "$repo:$old" >/dev/null 2>&1; then echo "清掉舊版 $repo:$old"; fi
      done
    done
    printf '%s %s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$ver" "$*" >> .releases
    # 沒有任何標籤的映像層（被新版取代的）
    docker image prune -f >/dev/null
    ;;
  list)
    for svc in $(docker compose config --services); do
      repo=pintt-$svc
      docker image inspect "$repo:dev" >/dev/null 2>&1 || continue
      cur=$(docker image inspect -f '{{.Id}}' "$repo:dev" 2>/dev/null || true)
      line=""
      for v in $(versions "$repo"); do
        id=$(docker image inspect -f '{{.Id}}' "$repo:$v")
        [ "$id" = "$cur" ] && line="$line ★$v" || line="$line $v"
      done
      printf '%-12s%s\n' "$svc" "${line:- （沒有留舊版）}"
    done
    [ -f .releases ] && { echo; echo "最近的部署："; tail -n 10 .releases; }
    ;;
  rollback)
    [ $# -ge 2 ] || { sed -n '5,8p' "$0"; exit 1; }
    ver=$2; shift 2
    valid_tag "$ver" || { echo "版本名稱不合法：$ver"; exit 1; }
    svcs=""
    for svc in ${*:-$(docker compose config --services)}; do
      repo=pintt-$svc
      if ! docker image inspect "$repo:dev" >/dev/null 2>&1; then
        [ $# -gt 0 ] && { echo "$svc 不是本專案建置的服務"; exit 1; }
        continue
      fi
      if docker image inspect "$repo:$ver" >/dev/null 2>&1; then
        docker tag "$repo:$ver" "$repo:dev"
        svcs="$svcs $svc"
      elif [ $# -gt 0 ]; then
        echo "$svc 沒有留 $ver 這個版本（用 list 查看）"; exit 1
      fi
    done
    [ -n "$svcs" ] || { echo "沒有任何服務留著 $ver"; exit 1; }
    echo "切回 $ver：$svcs"
    docker compose up -d --no-build $svcs
    printf '%s rollback→%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$ver" "$svcs" >> .releases
    ;;
  *)
    sed -n '2,13p' "$0"; exit 1 ;;
esac
