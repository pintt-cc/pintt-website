-- 0011：簽名檔依 PTT ID 另外存放（公開文章頁不顯示、裡面的圖片不抓）

CREATE TABLE archive.signatures (
    user_id       text NOT NULL CHECK (user_id ~ '^[A-Za-z0-9]{1,16}$'),
    sha256        bytea NOT NULL,
    body          text NOT NULL CHECK (char_length(body) <= 20000),
    first_seen_at timestamptz NOT NULL DEFAULT now(),
    last_seen_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, sha256)
);

-- 每篇文章用的是哪一份簽名檔
CREATE TABLE archive.article_signatures (
    article_id bigint PRIMARY KEY REFERENCES archive.articles (id) ON DELETE CASCADE,
    user_id    text NOT NULL,
    sha256     bytea NOT NULL,
    FOREIGN KEY (user_id, sha256) REFERENCES archive.signatures (user_id, sha256)
);
CREATE INDEX article_signatures_sig ON archive.article_signatures (user_id, sha256);

GRANT SELECT, INSERT ON archive.signatures, archive.article_signatures TO pintt_crawler;
GRANT UPDATE (last_seen_at) ON archive.signatures TO pintt_crawler;
GRANT UPDATE (user_id, sha256) ON archive.article_signatures TO pintt_crawler;
GRANT SELECT ON archive.signatures, archive.article_signatures TO pintt_admin;
GRANT DELETE ON archive.article_signatures TO pintt_admin;
