-- 公式排程用：平滑後的新推文速度（則／小時），每次擷取更新
ALTER TABLE archive.articles ADD COLUMN push_rate real CHECK (push_rate >= 0);
GRANT UPDATE (push_rate) ON archive.articles TO pintt_crawler;
