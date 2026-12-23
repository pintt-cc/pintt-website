-- 0037：頁面統計（只記數字）：每天各類頁面被看幾次、看板、來源網站、裝置。不記 IP、不用 Cookie。
-- kind：page（首頁、看板、文章、搜尋…）、board（看板頁與文章頁所在的看板）、ref（進站時的來源網站，direct = 沒有來源）、
--       device（mobile／desktop）、bot（機器的瀏覽，依頁面種類）
CREATE TABLE ops.page_counts (
    day  date   NOT NULL,
    kind text   NOT NULL CHECK (kind IN ('page', 'board', 'ref', 'device', 'bot')),
    key  text   NOT NULL CHECK (length(key) BETWEEN 1 AND 80),
    n    bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (day, kind, key)
);
GRANT SELECT, INSERT, UPDATE ON ops.page_counts TO pintt_public;
GRANT SELECT ON ops.page_counts TO pintt_admin;
