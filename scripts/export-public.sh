#!/bin/sh
# 匯出可公開的版本：只取目前 HEAD 的檔案（不帶內部的 git 歷史：commit 時間、內部連結），
# 並用「不進版本控制的黑名單」檢查不該公開的字串（內網 IP 等；黑名單本身也不公開）。
#
# 第一次：  PUBLIC_AUTHOR="名字 <id+帳號@users.noreply.github.com>" scripts/export-public.sh <新目錄>
#           → 建立全新的 git repo（一個 commit，UTC 時間）
# 之後更新：PUBLIC_AUTHOR=... scripts/export-public.sh <已存在的公開 repo 目錄> "更新說明"
#           → 用目前的檔案覆蓋該 repo 的內容，新增一個 commit（不會推送，請自己檢查後 push）
#
# 黑名單：secrets/public-blocklist.txt（一行一個字串，不分大小寫）
set -eu
cd "$(dirname "$0")/.."
DEST="${1:?用法：scripts/export-public.sh <目錄> [更新說明]}"
MSG="${2:-PinTT}"
AUTHOR="${PUBLIC_AUTHOR:?請設定 PUBLIC_AUTHOR，例如 \"名字 <id+帳號@users.noreply.github.com>\"}"
BLOCK="${PINTT_BLOCKLIST:-secrets/public-blocklist.txt}"
[ -s "$BLOCK" ] || { echo "找不到黑名單 $BLOCK"; exit 1; }
if [ -n "$(git status --porcelain)" ]; then echo "工作目錄有未提交的修改，請先 commit"; exit 1; fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
git archive HEAD | tar -x -C "$STAGE"
if grep -rIniF -f "$BLOCK" "$STAGE"; then
  echo "↑ 發現黑名單字串，已中止（沒有寫入 $DEST）"; exit 1
fi

if [ -d "$DEST/.git" ]; then
  # 更新：清掉舊的追蹤檔案，換成目前的版本
  (cd "$DEST" && git ls-files -z | xargs -0 rm -f)
  cp -a "$STAGE/." "$DEST/"
else
  [ ! -e "$DEST" ] || { echo "$DEST 已存在但不是 git repo"; exit 1; }
  mkdir -p "$DEST"
  cp -a "$STAGE/." "$DEST/"
  (cd "$DEST" && git init -q -b main)
fi

NAME="$(echo "$AUTHOR" | sed 's/ *<.*//')"; MAIL="$(echo "$AUTHOR" | sed 's/.*<\(.*\)>.*/\1/')"
NOW="$(date -u +%Y-%m-%dT%H:%M:%S+0000)"
cd "$DEST"
git add -A
if git diff --cached --quiet; then echo "沒有變更"; exit 0; fi
GIT_AUTHOR_NAME="$NAME" GIT_AUTHOR_EMAIL="$MAIL" GIT_COMMITTER_NAME="$NAME" GIT_COMMITTER_EMAIL="$MAIL" \
GIT_AUTHOR_DATE="$NOW" GIT_COMMITTER_DATE="$NOW" TZ=UTC \
  git -c commit.gpgsign=false commit -q -m "$MSG"
git log -1 --format="%h %an <%ae> %ad %s" --date=iso
git show --stat --format= HEAD | tail -1
echo "已匯出到 $DEST（檢查過黑名單）。推送前請再自己看一次：cd $DEST && git show --stat"
