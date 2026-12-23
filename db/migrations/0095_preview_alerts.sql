-- 預覽服務持續遭拒時透過既有異常通知佇列回報。
GRANT INSERT ON ops.notifications TO pintt_imager;
GRANT USAGE ON SEQUENCE ops.notifications_id_seq TO pintt_imager;
