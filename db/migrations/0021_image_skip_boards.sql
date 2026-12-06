-- 0021：不備份圖片的看板（網站設定 imager.skip_boards）
-- 抓圖服務排入抓取時要知道文章在哪個看板；清除這些看板已存的圖片要能刪除圖片來源紀錄
GRANT SELECT (board_id) ON archive.articles TO pintt_imager;
GRANT SELECT (id, name) ON archive.boards TO pintt_imager;
GRANT DELETE ON archive.image_sources TO pintt_imager;
