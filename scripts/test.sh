#!/bin/sh
# 跑所有單元測試（快取放在具名 volume，第二次之後只編譯有變動的部分）。用 root 執行。
set -eu
cd "$(dirname "$0")/.."
docker run --rm -v "$PWD":/src -v pintt-build-cargo:/usr/local/cargo/registry -v pintt-build-target:/src/target \
  -w /src rust:1.100.1-bookworm cargo test --workspace --locked "$@"
