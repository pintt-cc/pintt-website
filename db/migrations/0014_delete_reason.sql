-- 0014：刪除原因（作者自刪／板主刪除／過期／原因不明）與看板的過期線

ALTER TABLE archive.articles
    ADD COLUMN ptt_delete_reason text CHECK (ptt_delete_reason IN ('self', 'moderator', 'expired', 'vanished')),
    ADD COLUMN ptt_delete_detail text CHECK (char_length(ptt_delete_detail) <= 64);   -- 板主刪除時是誰刪的
CREATE INDEX articles_reason_pending ON archive.articles (ptt_deleted_at) WHERE ptt_deleted_at IS NOT NULL AND ptt_delete_reason IS NULL;

-- 看板目前最舊的未標記文章時間：比它舊的（我們有備份的）文章已被 PTT 依文章數上限清掉
ALTER TABLE archive.boards
    ADD COLUMN expire_floor      timestamptz,
    ADD COLUMN expire_checked_at timestamptz;

GRANT UPDATE (ptt_delete_reason, ptt_delete_detail) ON archive.articles TO pintt_crawler;
GRANT UPDATE (expire_floor, expire_checked_at) ON archive.boards TO pintt_crawler;
