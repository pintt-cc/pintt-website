-- 備份服務多了內容增量的背景工作，加上 pg_dump 自己的連線與手動執行的指令，3 條不夠用
ALTER ROLE pintt_backup CONNECTION LIMIT 8;
