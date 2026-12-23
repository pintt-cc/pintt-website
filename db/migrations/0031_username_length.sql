-- 0031：會員帳號改成 5～20 個字（原本 3～20；改的時候沒有少於 5 個字的帳號）
ALTER TABLE members.accounts DROP CONSTRAINT accounts_username_check;
ALTER TABLE members.accounts ADD CONSTRAINT accounts_username_check CHECK (username ~ '^[a-z0-9_]{5,20}$');
