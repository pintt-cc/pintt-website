-- 拒絕含有歧義的舊規則。需先確認哪一條屬手動遮蔽，避免自動合併抹去案件來源。
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM archive.mask_rules GROUP BY lower(user_id), article_id HAVING count(*) > 1) THEN
        RAISE EXCEPTION '遮蔽規則有大小寫重複，請先釐清各條規則來源再套用此遷移';
    END IF;
END $$;
DROP INDEX archive.mask_rules_global, archive.mask_rules_article;
CREATE UNIQUE INDEX mask_rules_global ON archive.mask_rules (lower(user_id)) WHERE article_id IS NULL;
CREATE UNIQUE INDEX mask_rules_article ON archive.mask_rules (lower(user_id), article_id) WHERE article_id IS NOT NULL;

CREATE OR REPLACE FUNCTION archive.apply_mask_rules() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
DECLARE
    r archive.mask_rules%ROWTYPE;
BEGIN
    IF NEW.masked_at IS NULL THEN
        SELECT * INTO r FROM archive.mask_rules
         WHERE lower(user_id) = lower(NEW.user_id) AND (article_id IS NULL OR article_id = NEW.article_id)
         ORDER BY article_id NULLS LAST LIMIT 1;
        IF FOUND THEN
            NEW.masked_at := now();
            NEW.mask_note := r.note;
            NEW.masked_by := r.created_by;
            NEW.mask_rule_id := r.id;
        END IF;
    END IF;
    RETURN NEW;
END $$;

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
         WHERE lower(user_id) = lower(c.ptt_user)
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
         WHERE lower(user_id) = lower(c.ptt_user) AND (c.kind = 'user' OR article_id = c.article_id) AND masked_at IS NULL;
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
             WHERE p.masked_at IS NULL AND lower(p.user_id) = lower(r.user_id) AND lower(o.user_id) = lower(r.user_id)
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


-- 遷移前因大小寫不同而漏掉的推文補上遮蔽；手動遮蔽的推文照舊。
WITH matched AS (
    SELECT DISTINCT ON (p.article_id,p.push_hash,p.occurrence)
           p.article_id,p.push_hash,p.occurrence,r.id,r.note,r.created_by
      FROM archive.mask_rules r JOIN archive.pushes p ON lower(p.user_id)=lower(r.user_id)
     WHERE p.masked_at IS NULL AND (r.article_id IS NULL OR r.article_id = p.article_id)
     ORDER BY p.article_id,p.push_hash,p.occurrence,r.article_id NULLS LAST,r.id
)
UPDATE archive.pushes p SET masked_at=now(), mask_note=m.note, masked_by=m.created_by, mask_rule_id=m.id
  FROM matched m WHERE p.article_id=m.article_id AND p.push_hash=m.push_hash
    AND p.occurrence=m.occurrence AND p.masked_at IS NULL;
