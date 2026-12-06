-- 0023：爬蟲替還沒有名稱的看板填上中文名稱（對照表在 pintt-common::board_names，只填空的，不覆蓋）
GRANT UPDATE (title) ON archive.boards TO pintt_crawler;
