-- 0041 漏了：pub.pushes／mem.pushes 透過 archive.all_pushes 呼叫 archive.unpacked() 等函式，
-- 函式的執行權限以查詢者身分檢查，公開站與會員服務需要 archive schema 的 USAGE。
-- 只開放 schema 的使用權；archive 裡的資料表沒有授權給它們，能執行的只有 unpacked／ts_micros／micros_ts 三個純計算函式
-- （其餘函式都已 REVOKE FROM PUBLIC）。
GRANT USAGE ON SCHEMA archive TO pintt_public, pintt_member;
