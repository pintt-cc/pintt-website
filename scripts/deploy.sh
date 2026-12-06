#!/bin/sh
# 部署：帶入版本資訊後重建並啟動。用 root 執行。
set -eu
cd "$(dirname "$0")/.."
GIT_COMMIT="$(git rev-parse --short HEAD)$(git diff --quiet HEAD -- . ':!secrets' || echo -dirty)"
BUILD_TIME="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
export GIT_COMMIT BUILD_TIME
docker compose up -d --build "$@"
docker compose ps
