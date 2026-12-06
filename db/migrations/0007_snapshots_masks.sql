-- 0007：快照（內文＋推文）、以使用者為單位遮蔽推文、手動停止觀察、管理員顯示名稱

-- ---------- 快照：每次擷取「有變化」才記一筆 ----------
-- 某個時間點的樣子 = 第 body_seq 版內文 + 在那時還在的推文（first_seen_at <= taken_at <= last_seen_at）
CREATE TABLE archive.snapshots (
    article_id  bigint NOT NULL REFERENCES archive.articles (id) ON DELETE CASCADE,
    taken_at    timestamptz NOT NULL,
    body_seq    integer NOT NULL,
    body_changed boolean NOT NULL DEFAULT false,
    push_count  integer NOT NULL,
    pushes_added   integer NOT NULL DEFAULT 0,
    pushes_removed integer NOT NULL DEFAULT 0,
    estimated   boolean NOT NULL DEFAULT false,   -- 由舊資料推算（0007 之前沒有逐次紀錄）
    PRIMARY KEY (article_id, taken_at)
);

-- 回填：已知的擷取時間點 = 第一次擷取、每個舊版本最後一次被看到、每批新推文出現、最後一次擷取
WITH pts AS (
    SELECT id AS article_id, captured_at AS t FROM archive.articles WHERE captured_at IS NOT NULL
    UNION SELECT article_id, captured_at FROM archive.article_versions
    UNION SELECT article_id, first_seen_at FROM archive.pushes
    UNION SELECT id, last_fetched_at FROM archive.articles WHERE last_fetched_at IS NOT NULL
), filled AS (
    SELECT p.article_id, p.t,
           coalesce((SELECT min(v.seq) FROM archive.article_versions v
                      WHERE v.article_id = p.article_id AND v.captured_at >= p.t), a.latest_seq) AS body_seq,
           (SELECT count(*) FROM archive.pushes x
             WHERE x.article_id = p.article_id AND x.first_seen_at <= p.t AND x.last_seen_at >= p.t) AS n,
           (SELECT count(*) FROM archive.pushes x
             WHERE x.article_id = p.article_id AND x.first_seen_at = p.t) AS added
      FROM pts p JOIN archive.articles a ON a.id = p.article_id
     WHERE a.captured_at IS NOT NULL AND p.t >= a.captured_at
)
INSERT INTO archive.snapshots (article_id, taken_at, body_seq, body_changed, push_count, pushes_added, estimated)
SELECT article_id, t, body_seq,
       body_seq <> coalesce(lag(body_seq) OVER w, body_seq), n, added, true
  FROM filled
WINDOW w AS (PARTITION BY article_id ORDER BY t);

GRANT SELECT, INSERT ON archive.snapshots TO pintt_crawler;
GRANT SELECT, DELETE ON archive.snapshots TO pintt_admin;

-- ---------- 手動停止觀察 ----------
ALTER TABLE archive.articles
    ADD COLUMN watch_stopped_at timestamptz,
    ADD COLUMN watch_stopped_by integer REFERENCES admin.users (id);
GRANT UPDATE (watch_stopped_at, watch_stopped_by) ON archive.articles TO pintt_admin;

-- ---------- 以使用者為單位遮蔽 ----------
-- article_id NULL = 全站。規則存在期間，之後新抓到的推文也會自動遮蔽。
CREATE TABLE archive.mask_rules (
    id         bigserial PRIMARY KEY,
    user_id    text NOT NULL CHECK (user_id ~ '^[A-Za-z0-9]{1,16}$'),
    article_id bigint REFERENCES archive.articles (id) ON DELETE CASCADE,
    note       text CHECK (char_length(note) <= 1000),
    created_by integer REFERENCES admin.users (id),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX mask_rules_global ON archive.mask_rules (user_id) WHERE article_id IS NULL;
CREATE UNIQUE INDEX mask_rules_article ON archive.mask_rules (user_id, article_id) WHERE article_id IS NOT NULL;
CREATE INDEX mask_rules_by_article ON archive.mask_rules (article_id);

-- 推文是被哪條規則遮蔽的（NULL = 單則遮蔽）；刪掉規則時只解除它遮的
ALTER TABLE archive.pushes ADD COLUMN mask_rule_id bigint REFERENCES archive.mask_rules (id) ON DELETE SET NULL;

GRANT SELECT, INSERT, DELETE ON archive.mask_rules TO pintt_admin;
GRANT USAGE ON SEQUENCE archive.mask_rules_id_seq TO pintt_admin;
GRANT UPDATE (mask_rule_id) ON archive.pushes TO pintt_admin;

-- 爬蟲新增推文時自動套用規則（爬蟲本身讀不到規則表，由這個函式代為檢查）
CREATE FUNCTION archive.apply_mask_rules() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, archive AS $$
DECLARE
    r archive.mask_rules%ROWTYPE;
BEGIN
    IF NEW.masked_at IS NULL THEN
        SELECT * INTO r FROM archive.mask_rules
         WHERE user_id = NEW.user_id AND (article_id IS NULL OR article_id = NEW.article_id)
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
REVOKE ALL ON FUNCTION archive.apply_mask_rules() FROM PUBLIC;
CREATE TRIGGER pushes_mask_rules BEFORE INSERT ON archive.pushes
    FOR EACH ROW EXECUTE FUNCTION archive.apply_mask_rules();

-- ---------- 管理員顯示名稱 ----------
ALTER TABLE admin.users ADD COLUMN display_name text CHECK (char_length(display_name) BETWEEN 1 AND 32);
