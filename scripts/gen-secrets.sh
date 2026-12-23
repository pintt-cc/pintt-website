#!/bin/sh
# 產生本機密鑰（只產生不存在的檔案，不會覆蓋）。secrets/ 不進 git。
set -eu
cd "$(dirname "$0")/.."
umask 077
mkdir -p secrets
chmod 700 secrets
gen() { [ -e "secrets/$1" ] || { openssl rand -hex "$2" > "secrets/$1"; echo "已產生 secrets/$1"; }; }
gen db_owner_pw 32
gen db_crawler_pw 32
gen db_public_pw 32
gen db_imager_pw 32
gen db_admin_pw 32
gen ip_key 32
gen totp_key 32
gen db_notifier_pw 32
# 加密存放在資料庫裡的第三方憑證（例如 ntfy token）
gen secrets_key 32
gen db_member_pw 32
# 會員 Email／IP 雜湊與 TOTP 加密
gen member_key 32
# 資料庫備份：備份服務的資料庫密碼、備份檔加密金鑰（請另外抄一份離線保存，主機壞掉時才能還原）
gen db_backup_pw 32
gen backup_key 32
# SEO 服務（IndexNow、主題標註）的資料庫密碼
gen db_seo_pw 32
# 目錄是 700，其他主機使用者進不來；檔案需讓容器內的非 root 使用者讀得到
chmod 644 secrets/*
