-- 只釋放與本次註冊衝突、已過驗證期限且沒有有效驗證信的待驗證帳號。
CREATE FUNCTION members.release_expired_signup(p_name text, p_hash bytea) RETURNS void
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    DELETE FROM members.accounts a
     WHERE (a.username = p_name OR a.email_hash = p_hash)
       AND a.status = 'pending' AND a.email_verified_at IS NULL AND a.totp_enc IS NULL
       AND a.created_at <= now() - interval '24 hours'
       AND NOT EXISTS (SELECT 1 FROM members.email_tokens t WHERE t.member_id = a.id
                       AND t.used_at IS NULL AND t.expires_at > now())
$$;
REVOKE ALL ON FUNCTION members.release_expired_signup(text, bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION members.release_expired_signup(text, bytea) TO pintt_member;
