# syntax=docker/dockerfile:1
# 後台前端：建置成靜態檔，由 Caddy 提供並反向代理 /api 到 admin-api
FROM node:26.14.0-bookworm-slim AS build
WORKDIR /app
COPY package.json package-lock.json ./
# 不執行套件的安裝腳本（供應鏈防護）
RUN npm ci --ignore-scripts --no-audit --no-fund
COPY . .
RUN npm run typecheck && npm run build

FROM caddy:2.11.8-alpine
COPY --from=build /app/out /srv/admin
COPY Caddyfile /etc/caddy/Caddyfile
# Caddy 以非 root 執行；設定與資料目錄放 tmpfs（不使用 ACME／內建 CA）
USER 65532:65532
ENV XDG_CONFIG_HOME=/tmp/config XDG_DATA_HOME=/tmp/data
EXPOSE 9443
