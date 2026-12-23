-- 0075：客服信箱第一次匯入的日期條件（審查 P1-03 複查）
-- 第一次匯入分好幾批時，第二批起原本只看 UID，會把上界以內、日期不在匯入範圍的舊信也收進來
-- （例如很久以前的信後來才被搬進這個資料夾）。import_since 記下第一次匯入當時的起始日期，上界以內一律照它篩。
ALTER TABLE mail.cursors ADD COLUMN import_since timestamptz;
