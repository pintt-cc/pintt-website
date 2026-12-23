-- 所有變更案件效果的交易先拿同一把鎖，才可鎖案件列。
CREATE FUNCTION requests.lock_effects() RETURNS void
LANGUAGE sql SET search_path = pg_catalog AS $$
    SELECT pg_advisory_xact_lock(684532015, 1)
$$;
REVOKE ALL ON FUNCTION requests.lock_effects() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION requests.lock_effects() TO pintt_admin, pintt_member;

CREATE OR REPLACE FUNCTION requests.apply(p_case bigint, p_actor integer) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive, requests AS $$
DECLARE
    c       requests.cases%ROWTYPE;
    rid     bigint;
    created boolean := false;
    hid     boolean := false;
    hide    boolean := false;
    n       integer;
    note    text := '線上申請 #' || p_case;
BEGIN
    PERFORM requests.lock_effects();
    SELECT * INTO c FROM requests.cases WHERE id = p_case FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'request % not found', p_case; END IF;
    IF c.applied_at IS NOT NULL THEN RETURN; END IF;
    IF session_user = 'pintt_member' AND (c.mode <> 'instant' OR c.email_verified_at IS NULL OR p_actor IS NOT NULL) THEN
        RAISE EXCEPTION 'request % cannot be applied by member service', p_case;
    END IF;

    IF c.kind = 'article' THEN
        UPDATE archive.articles SET public_hidden = true
         WHERE id = c.article_id AND NOT public_hidden AND state <> 'purged';
        GET DIAGNOSTICS n = ROW_COUNT;
        hid := n > 0;
    ELSE
        SELECT id INTO rid FROM archive.mask_rules
         WHERE user_id = c.ptt_user
           AND article_id IS NOT DISTINCT FROM (CASE WHEN c.kind = 'pushes' THEN c.article_id END);
        IF rid IS NULL THEN
            INSERT INTO archive.mask_rules (user_id, article_id, note, created_by, hide_articles)
            VALUES (c.ptt_user, CASE WHEN c.kind = 'pushes' THEN c.article_id END, note, p_actor, c.kind = 'user')
            RETURNING id INTO rid;
            created := true;
        ELSIF c.kind = 'user' THEN
            UPDATE archive.mask_rules SET hide_articles = true WHERE id = rid AND NOT hide_articles;
            GET DIAGNOSTICS n = ROW_COUNT;
            hide := n > 0;
        END IF;
        UPDATE archive.pushes
           SET masked_at = now(), mask_note = note, masked_by = p_actor, mask_rule_id = rid
         WHERE user_id = c.ptt_user AND (c.kind = 'user' OR article_id = c.article_id) AND masked_at IS NULL;
    END IF;

    UPDATE requests.cases
       SET applied_at = now(), applied_hidden = hid, applied_rule_id = rid,
           applied_rule_created = created, applied_hide_articles = hide OR (created AND c.kind = 'user')
     WHERE id = p_case;
END $$;

CREATE OR REPLACE FUNCTION requests.revert(p_case bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive, requests AS $$
DECLARE
    c requests.cases%ROWTYPE;
    r archive.mask_rules%ROWTYPE;
    successor bigint;
BEGIN
    PERFORM requests.lock_effects();
    SELECT * INTO c FROM requests.cases WHERE id = p_case FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'request % not found', p_case; END IF;
    IF c.applied_at IS NULL THEN RETURN; END IF;

    IF c.applied_hidden THEN
        SELECT id INTO successor FROM requests.cases
         WHERE kind = 'article' AND article_id = c.article_id AND applied_at IS NOT NULL AND id <> c.id
         ORDER BY id LIMIT 1;
        IF successor IS NULL THEN
            UPDATE archive.articles SET public_hidden = false WHERE id = c.article_id;
        ELSE
            UPDATE requests.cases SET applied_hidden = true WHERE id = successor;
        END IF;
    END IF;
    IF c.applied_rule_id IS NOT NULL THEN
        SELECT * INTO r FROM archive.mask_rules WHERE id = c.applied_rule_id;
        IF FOUND THEN
            SELECT id INTO successor FROM requests.cases
             WHERE applied_rule_id = r.id AND applied_at IS NOT NULL AND id <> c.id
             ORDER BY id LIMIT 1;
        ELSE
            successor := NULL;
        END IF;
        IF successor IS NOT NULL THEN
            UPDATE requests.cases
               SET applied_rule_created = applied_rule_created OR c.applied_rule_created,
                   applied_hide_articles = applied_hide_articles OR c.applied_hide_articles
             WHERE id = successor;
        ELSIF r.id IS NOT NULL AND c.applied_rule_created THEN
            -- 跟後台刪除規則相同：解除這條規則遮的推文，其他仍有效的規則重新套用
            UPDATE archive.pushes SET masked_at = NULL, mask_note = NULL, masked_by = NULL, mask_rule_id = NULL
             WHERE mask_rule_id = r.id;
            DELETE FROM archive.mask_rules WHERE id = r.id;
            UPDATE archive.pushes p
               SET masked_at = now(), mask_note = o.note, masked_by = o.created_by, mask_rule_id = o.id
              FROM archive.mask_rules o
             WHERE p.masked_at IS NULL AND p.user_id = r.user_id AND o.user_id = r.user_id
               AND (o.article_id IS NULL OR o.article_id = p.article_id);
        ELSIF r.id IS NOT NULL AND c.applied_hide_articles THEN
            UPDATE archive.mask_rules SET hide_articles = false WHERE id = r.id;
        END IF;
    END IF;

    UPDATE requests.cases
       SET applied_at = NULL, applied_hidden = false, applied_rule_id = NULL,
           applied_rule_created = false, applied_hide_articles = false
     WHERE id = p_case;
END $$;

-- 後台可接手案件設定的隱藏；有生效中的案件時，取消手動隱藏仍保留案件效果。
CREATE FUNCTION requests.set_manual_hidden(p_article bigint, p_hidden boolean) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE
    active_case bigint;
BEGIN
    PERFORM requests.lock_effects();
    SELECT id INTO active_case FROM requests.cases
     WHERE kind = 'article' AND article_id = p_article AND applied_at IS NOT NULL
     ORDER BY id LIMIT 1;
    UPDATE archive.articles SET public_hidden = p_hidden OR active_case IS NOT NULL
     WHERE id = p_article AND state <> 'purged';
    IF NOT FOUND THEN RETURN false; END IF;
    UPDATE requests.cases SET applied_hidden = NOT p_hidden AND id = active_case
     WHERE kind = 'article' AND article_id = p_article AND applied_at IS NOT NULL;
    RETURN true;
END $$;
REVOKE ALL ON FUNCTION requests.set_manual_hidden(bigint, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION requests.set_manual_hidden(bigint, boolean) TO pintt_admin;
