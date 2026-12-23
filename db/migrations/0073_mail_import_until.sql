-- 0073：客服信箱第一次匯入的範圍（審查 P1-03）
-- 第一次匯入（mail.import_days > 0）原本把游標存成 0：
-- - 最近幾天沒有信時，下一輪會從第 1 封開始把全部歷史信件收進來，而且每封都發通知
-- - 最近的信超過一批（50 封）時，第二批起也被當成新信通知
-- import_until：第一次匯入時信箱裡最新一封的 UID。這個編號以內的信是「匯入的舊信」（不通知），之後的才是新信。
ALTER TABLE mail.cursors ADD COLUMN import_until bigint;
