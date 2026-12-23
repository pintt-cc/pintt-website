# syntax=docker/dockerfile:1
# 每個服務一個建置階段：部署單一服務時只編譯那一個。
# 相依套件與編譯結果放在 BuildKit 快取（跨建置保留），只改程式碼時只重編有變動的部分。
FROM rust:1.100.1-bookworm AS base
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# 版本資訊寫進執行檔（/healthz 與後台顯示）
ARG GIT_COMMIT=dev
ARG BUILD_TIME=dev
ENV GIT_COMMIT=$GIT_COMMIT BUILD_TIME=$BUILD_TIME

FROM base AS build-crawler
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p pintt-crawler && cp target/release/pintt-crawler /out-bin

FROM base AS build-imager
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p pintt-imager && cp target/release/pintt-imager /out-bin \
 && mkdir -p /out/data/images /out/data/thumbs

FROM base AS build-admin-api
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p pintt-admin-api && cp target/release/pintt-admin-api /out-bin

FROM base AS build-ops-agent
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p pintt-ops-agent && cp target/release/pintt-ops-agent /out-bin \
 && mkdir -p /out/run/pintt-ops

FROM base AS build-notifier
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p pintt-notifier && cp target/release/pintt-notifier /out-bin

FROM base AS build-public-api
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p pintt-public-api && cp target/release/pintt-public-api /out-bin

FROM base AS build-member-api
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p pintt-member-api && cp target/release/pintt-member-api /out-bin \
 && mkdir -p /out/data/image-cache

FROM base AS build-backup
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p pintt-backup && cp target/release/pintt-backup /out-bin \
 && mkdir -p /out/backups /out/data/image-cache

FROM base AS build-seo
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p pintt-seo && cp target/release/pintt-seo /out-bin

FROM gcr.io/distroless/cc-debian12:nonroot AS crawler
COPY --from=build-crawler /out-bin /usr/local/bin/pintt-crawler
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/pintt-crawler"]

FROM gcr.io/distroless/cc-debian12:nonroot AS imager
COPY --from=build-imager /out-bin /usr/local/bin/pintt-imager
# 具名 volume 第一次掛載時會沿用這個目錄的擁有者
COPY --from=build-imager --chown=65532:65532 /out/data /data
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/pintt-imager"]

FROM gcr.io/distroless/cc-debian12:nonroot AS admin-api
COPY --from=build-admin-api /out-bin /usr/local/bin/pintt-admin-api
USER 65532:65532
EXPOSE 8081
ENTRYPOINT ["/usr/local/bin/pintt-admin-api"]

FROM gcr.io/distroless/cc-debian12:nonroot AS ops-agent
COPY --from=build-ops-agent /out-bin /usr/local/bin/pintt-ops-agent
# socket 所在的具名 volume 第一次掛載時沿用這個目錄的擁有者
COPY --from=build-ops-agent --chown=65532:65532 /out/run /run
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/pintt-ops-agent"]

FROM gcr.io/distroless/cc-debian12:nonroot AS notifier
COPY --from=build-notifier /out-bin /usr/local/bin/pintt-notifier
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/pintt-notifier"]

FROM gcr.io/distroless/cc-debian12:nonroot AS public-api
COPY --from=build-public-api /out-bin /usr/local/bin/pintt-public-api
# 唯讀掛載的卡片縮圖 volume：不論誰先建立，目錄擁有者都是 65532（imager 才寫得進去）
COPY --from=build-imager --chown=65532:65532 /out/data/thumbs /data/thumbs
USER 65532:65532
EXPOSE 8082
ENTRYPOINT ["/usr/local/bin/pintt-public-api"]

FROM gcr.io/distroless/cc-debian12:nonroot AS member-api
COPY --from=build-member-api /out-bin /usr/local/bin/pintt-member-api
# 唯讀掛載的圖片快取 volume：不論誰先建立，目錄擁有者都是 65532（備份服務才寫得進去）
COPY --from=build-member-api --chown=65532:65532 /out/data /data
USER 65532:65532
EXPOSE 8083
ENTRYPOINT ["/usr/local/bin/pintt-member-api"]

# 備份需要 pg_dump（版本須與資料庫相同），所以用 postgres 映像
FROM gcr.io/distroless/cc-debian12:nonroot AS seo
COPY --from=build-seo /out-bin /usr/local/bin/pintt-seo
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/pintt-seo"]

FROM postgres:17.12-bookworm AS backup
COPY --from=build-backup /out-bin /usr/local/bin/pintt-backup
COPY --from=build-backup --chown=65532:65532 /out/backups /backups
# 冷備份取回的圖片快取（具名 volume 第一次建立時沿用這個目錄的擁有者）
COPY --from=build-backup --chown=65532:65532 /out/data /data
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/pintt-backup"]
