-- 既有空殼標題由同一個節流佇列更新，不把舊卡片改成 pending。
CREATE INDEX link_previews_x_refresh ON archive.link_previews (next_attempt_at)
    WHERE status = 'ok' AND title = 'X' AND attempts < 3;
