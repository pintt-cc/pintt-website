-- 索引重建把暫存列放在僅此連線可見的表。
DO $$
BEGIN
    EXECUTE format('GRANT TEMPORARY ON DATABASE %I TO pintt_backup', current_database());
END $$;
