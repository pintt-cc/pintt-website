#!/bin/sh
# 啟用 Cloudflare Tunnel（選用）：存好 tunnel token、在 .env 打開 tunnel profile，然後啟動。
# token 從 Cloudflare 後台 Zero Trust → Networks → Tunnels → 你的 tunnel 取得。
# 輸入時不會顯示在畫面上，也不會留在 shell 歷史紀錄裡。
set -eu
cd "$(dirname "$0")/.."
umask 077
mkdir -p secrets
chmod 700 secrets
[ -f .env ] || { echo "找不到 .env，請先照 README 完成部署" >&2; exit 1; }

if [ -s secrets/tunnel_token ] && [ "${1:-}" != "--replace" ]; then
  echo "secrets/tunnel_token 已存在（要換 token 請加 --replace）"
else
  printf "貼上 tunnel token 後按 Enter："
  stty -echo 2>/dev/null || true
  IFS= read -r token
  stty echo 2>/dev/null || true
  echo
  # token 是 base64 字串；擋掉明顯貼錯的內容（例如整段 cloudflared 指令）
  case "$token" in
    ""|*" "*) echo "token 格式不對：只要貼 token 本身（一長串英數字，不含空白）" >&2; exit 1 ;;
  esac
  printf '%s\n' "$token" > secrets/tunnel_token
  # 和其他 secrets 一樣：目錄 700 擋其他使用者，檔案讓容器內的非 root 使用者讀得到
  chmod 644 secrets/tunnel_token
  echo "已存到 secrets/tunnel_token"
fi

if grep -q '^COMPOSE_PROFILES=' .env; then
  grep -q '^COMPOSE_PROFILES=.*tunnel' .env || sed -i 's/^COMPOSE_PROFILES=\(.*\)$/COMPOSE_PROFILES=\1,tunnel/; s/^COMPOSE_PROFILES=,/COMPOSE_PROFILES=/' .env
else
  printf '\n# 啟用 Cloudflare Tunnel（scripts/setup-tunnel.sh）\nCOMPOSE_PROFILES=tunnel\n' >> .env
fi

docker compose up -d tunnel
echo "已啟動。在 Cloudflare 後台設定 Public Hostname：公開網域 → http://admin-web:8080"
echo "並把網址加進 .env 的 PUBLIC_ORIGINS，再 docker compose up -d member-api admin-api"
