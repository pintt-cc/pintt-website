-- 0013：全部看板（ALLPOST 發現新文章）＋依熱度分級觀察

-- 觀察等級 1～5（依推文速度；後台顯示用）
ALTER TABLE archive.articles ADD COLUMN watch_level smallint CHECK (watch_level BETWEEN 1 AND 5);
GRANT UPDATE (watch_level) ON archive.articles TO pintt_crawler;

-- 爬蟲在 ALLPOST 看到新看板時自動加入（從加入時間開始備份）
GRANT INSERT (name) ON archive.boards TO pintt_crawler;
GRANT USAGE ON SEQUENCE archive.boards_id_seq TO pintt_crawler;
