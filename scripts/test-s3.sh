#!/bin/sh
# 用 SeaweedFS（S3 相容）測試圖片物件儲存的用戶端：簽章、上傳、下載、回收區、列表。不碰正式資料。
set -eu
cd "$(dirname "$0")/.."
ID="pintt-s3test-$$"
TMP="$(mktemp -d)"
cleanup() { docker rm -f -v "$ID-s3" >/dev/null 2>&1 || true; docker network rm "$ID" >/dev/null 2>&1 || true; rm -rf "$TMP"; }
trap cleanup EXIT
KEY="testkey$$"; SECRET="$(openssl rand -hex 20)"
cat > "$TMP/s3.json" <<JSON
{"identities":[{"name":"test","credentials":[{"accessKey":"$KEY","secretKey":"$SECRET"}],"actions":["Admin","Read","Write","List","Tagging"]}]}
JSON
chmod 644 "$TMP/s3.json"; chmod 755 "$TMP"
docker network create --subnet "10.253.$(( $$ % 250 )).0/24" "$ID" >/dev/null
docker run -d --name "$ID-s3" --network "$ID" --network-alias s3 -v "$TMP/s3.json:/s3.json:ro" \
  chrislusf/seaweedfs:3.80 server -dir=/tmp -s3 -s3.config=/s3.json >/dev/null
docker run --rm --network "$ID" -v "$PWD":/src -v pintt-build-cargo:/usr/local/cargo/registry -v pintt-build-target:/src/target \
  -e S3_TEST_ENDPOINT=http://s3:8333 -e S3_TEST_BUCKET=pintt-test -e S3_TEST_KEY="$KEY" -e S3_TEST_SECRET="$SECRET" \
  -w /src rust:1.100.1-bookworm cargo test --locked -p pintt-imager s3_roundtrip -- --ignored 2>&1 | grep -E "test |test result|panicked|error|失敗"
