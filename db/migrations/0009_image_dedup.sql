-- 0009：近似重複圖片合併（同一張圖、不同檔案：不同圖床、重新上傳、重新編碼）
-- 內容完全相同的檔案本來就以 SHA-256 共用；這裡處理「位元組不同、畫面相同」的情況。
-- 判斷：感知雜湊（dHash）相近 → 32×32 縮圖平均差很小 → 全圖逐區塊比對（避免同模板、只差幾個字的圖被誤合併）

ALTER TABLE archive.images
    ADD COLUMN fp_dhash    bigint,      -- 64 位元 dHash
    ADD COLUMN fp_thumb    bytea,       -- 32×32 灰階縮圖
    ADD COLUMN fp_animated boolean;     -- 動圖不合併

-- 合併紀錄：哪張併進哪張、搬了幾個引用、省了多少空間、比對數值（後台可查）
CREATE TABLE archive.image_merges (
    id            bigserial PRIMARY KEY,
    at            timestamptz NOT NULL DEFAULT now(),
    from_sha256   bytea NOT NULL,
    into_sha256   bytea NOT NULL,            -- 之後 into 也可能再被合併，所以不設外鍵（保留完整紀錄）
    sources_moved integer NOT NULL,
    bytes_freed   integer NOT NULL,
    hamming       smallint NOT NULL,
    thumb_diff    real NOT NULL,
    block_diff    real NOT NULL
);
CREATE INDEX image_merges_into ON archive.image_merges (into_sha256);

GRANT UPDATE (fp_dhash, fp_thumb, fp_animated) ON archive.images TO pintt_imager;
GRANT SELECT, INSERT ON archive.image_merges TO pintt_imager;
GRANT USAGE ON SEQUENCE archive.image_merges_id_seq TO pintt_imager;
GRANT SELECT ON archive.image_merges TO pintt_admin;
