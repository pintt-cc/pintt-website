-- 重新抓取後可同步仍存在的推文順位，不授權變更推文內容。
GRANT UPDATE (ord) ON archive.pushes TO pintt_crawler;
