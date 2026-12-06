#!/bin/sh
# 產生後台 HTTPS 憑證：自有 CA（10 年）＋伺服器憑證（397 天，涵蓋下列 IP／名稱）。
# CA 只產生一次；重跑會用同一個 CA 換發新的伺服器憑證（到期前重跑即可）。
# 用法：scripts/gen-admin-cert.sh <區網 IP> [其他 IP…]
set -eu
cd "$(dirname "$0")/.."
[ $# -ge 1 ] || { echo "用法：$0 <IP 或主機名稱>..."; exit 1; }
umask 077
mkdir -p secrets
D=secrets
if [ ! -e "$D/admin_ca.key" ]; then
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$D/admin_ca.key"
  openssl req -x509 -new -key "$D/admin_ca.key" -sha256 -days 3650 -subj "/CN=pintt admin local CA" \
    -addext "basicConstraints=critical,CA:TRUE,pathlen:0" -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -out "$D/admin_ca.crt"
  echo "已產生 CA：$D/admin_ca.crt（請匯入到要使用後台的裝置）"
fi
SAN=""
for h in "$@"; do
  case "$h" in *[!0-9.:a-fA-F]*) SAN="$SAN,DNS:$h";; *) SAN="$SAN,IP:$h";; esac
done
SAN="${SAN#,}"
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$D/admin_tls_key"
openssl req -new -key "$D/admin_tls_key" -subj "/CN=pintt admin" -out "$D/admin_tls.csr"
printf "subjectAltName=%s\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n" "$SAN" > "$D/admin_tls.ext"
openssl x509 -req -in "$D/admin_tls.csr" -CA "$D/admin_ca.crt" -CAkey "$D/admin_ca.key" -CAcreateserial \
  -days 397 -sha256 -extfile "$D/admin_tls.ext" -out "$D/admin_tls_crt"
rm -f "$D/admin_tls.csr" "$D/admin_tls.ext"
# 容器內非 root 使用者要讀得到（secrets 目錄本身是 700）；CA 私鑰不給任何容器
chmod 644 "$D/admin_tls_crt" "$D/admin_tls_key" "$D/admin_ca.crt"
chmod 600 "$D/admin_ca.key"
echo "已產生伺服器憑證（$SAN），有效 397 天"
openssl x509 -in "$D/admin_tls_crt" -noout -enddate
