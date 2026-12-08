//! 爬蟲的資料庫操作。連線角色 `pintt_crawler` 只能讀寫 archive 結構裡的擷取資料，
//! 碰不到已撤下／已清除的文章（由 Row-Level Security 擋下）。

use crate::crypto::Cipher;
use crate::ptt::{Article, IndexEntry};
use crate::schedule;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Row};
use std::collections::HashMap;

/// 每隔幾個版本存一份完整快照，避免差異鏈太長。
const SNAPSHOT_EVERY: i32 = 10;

pub struct DbConfig {
    pub host: String,
    pub name: String,
    pub user: String,
    pub password_file: String,
}

pub async fn connect(cfg: &DbConfig) -> Result<PgPool> {
    let pw = std::fs::read_to_string(&cfg.password_file)
        .with_context(|| format!("無法讀取 {}", cfg.password_file))?;
    let opts = PgConnectOptions::new()
        .host(&cfg.host)
        .database(&cfg.name)
        .username(&cfg.user)
        .password(pw.trim())
        .application_name("pintt-crawler");
    Ok(PgPoolOptions::new().max_connections(4).connect_with(opts).await?)
}

pub struct Board {
    pub id: i16,
    pub name: String,
    pub started_at: DateTime<Utc>,
}

pub async fn enabled_boards(pool: &PgPool) -> Result<Vec<Board>> {
    let rows = sqlx::query("SELECT id, name, started_at FROM archive.boards WHERE enabled ORDER BY id")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| Board { id: r.get("id"), name: r.get("name"), started_at: r.get("started_at") })
        .collect())
}

/// ALLPOST 裡出現的看板：沒有就新增（從現在開始備份）。回傳（id, 是否啟用, 開始時間）。
pub async fn ensure_board(pool: &PgPool, name: &str) -> Result<(i16, bool, DateTime<Utc>)> {
    let r = sqlx::query(
        "WITH ins AS (INSERT INTO archive.boards (name) VALUES ($1) ON CONFLICT (name) DO NOTHING RETURNING id, enabled, started_at)
         SELECT id, enabled, started_at FROM ins
         UNION ALL SELECT id, enabled, started_at FROM archive.boards WHERE name = $1 LIMIT 1",
    )
    .bind(name)
    .fetch_one(pool)
    .await?;
    Ok((r.get("id"), r.get("enabled"), r.get("started_at")))
}

/// 替還沒有名稱的看板填上中文名稱（對照表見 pintt_common::board_names；已有名稱的不覆蓋）
pub async fn fill_board_names(pool: &PgPool) -> Result<u64> {
    let mut n = 0;
    for (name, title) in pintt_common::board_names::BOARD_NAMES {
        // 固定對照表優先：沒有名稱，或名稱是從 PTT 目錄來的，都換成對照表的
        n += sqlx::query(
            "UPDATE archive.boards SET title = $2, title_source = 'table'
              WHERE lower(name) = lower($1) AND (title IS NULL OR title_source = 'ptt') AND title IS DISTINCT FROM $2",
        )
            .bind(name)
            .bind(title)
            .execute(pool)
            .await?
            .rows_affected();
    }
    Ok(n)
}

/// 還沒有中文名（或名稱來自 PTT 目錄）的看板，用看板目錄的中文名補上／更新。回傳更新幾個。
pub async fn apply_board_directory(pool: &PgPool) -> Result<u64> {
    Ok(sqlx::query(
        "UPDATE archive.boards b SET title = d.title, title_source = 'ptt'
           FROM archive.board_directory d
          WHERE lower(b.name) = lower(d.name) AND d.title IS NOT NULL
            AND (b.title IS NULL OR b.title_source = 'ptt') AND b.title IS DISTINCT FROM d.title",
    )
    .execute(pool)
    .await?
    .rows_affected())
}

/// ALLPOST 掃描成功 = 所有啟用的看板都算掃過（給「爬蟲停擺」偵測用）
pub async fn touch_all_boards(pool: &PgPool) -> Result<()> {
    sqlx::query("UPDATE archive.boards SET last_scan_at = now() WHERE enabled").execute(pool).await?;
    Ok(())
}

pub async fn touch_board(pool: &PgPool, id: i16) -> Result<()> {
    sqlx::query("UPDATE archive.boards SET last_scan_at = now() WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// 新文章 → 立即排入擷取。回傳 true 代表是新發現的。
pub async fn insert_discovered(pool: &PgPool, board_id: i16, e: &IndexEntry, posted: DateTime<Utc>) -> Result<bool> {
    let r = sqlx::query(
        "INSERT INTO archive.articles (board_id, ptt_id, index_title, index_author, posted_ts, next_check_at)
         VALUES ($1, $2, $3, $4, $5, now())
         ON CONFLICT (board_id, ptt_id) DO NOTHING",
    )
    .bind(board_id)
    .bind(&e.ptt_id)
    .bind(&e.title)
    .bind(&e.author)
    .bind(posted)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

pub struct Job {
    pub id: i64,
    pub board: String,
    pub ptt_id: String,
}

/// 領取到期的工作。先把 next_check_at 往後推 15 分鐘當租約：程式中途掛掉，工作會自動重來。
pub async fn claim_due(pool: &PgPool, limit: i64) -> Result<Vec<Job>> {
    let rows = sqlx::query(
        "UPDATE archive.articles a
            SET next_check_at = now() + interval '15 minutes'
           FROM (SELECT id FROM archive.articles
                  WHERE next_check_at <= now() AND state IN ('watching', 'public')
                    AND watch_stopped_at IS NULL
                  -- 還沒擷取過的新文章優先（立即備份），其他依到期時間
                  ORDER BY captured_at IS NULL DESC, next_check_at
                  LIMIT $1
                  FOR UPDATE SKIP LOCKED) d,
                archive.boards b
          WHERE a.id = d.id AND b.id = a.board_id
      RETURNING a.id, b.name AS board, a.ptt_id",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Job { id: r.get("id"), board: r.get("board"), ptt_id: r.get("ptt_id") })
        .collect())
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Captured,
    Checked { changed: bool, published: bool, frozen: bool },
    Skipped,
}

pub async fn record_fetch(
    pool: &PgPool,
    cipher: &Cipher,
    policy: &schedule::Policy,
    job: &Job,
    art: &Article,
) -> Result<Outcome> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT captured_at, checks_done, state::text AS state, first_seen_at, latest_seq,
                latest_body, latest_sha256, last_checked_at, last_fetched_at, posted_ts,
                watch_stopped_at IS NOT NULL AS stopped
           FROM archive.articles WHERE id = $1 FOR UPDATE",
    )
    .bind(job.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else { return Ok(Outcome::Skipped) };

    let state: String = row.get("state");
    // 後台手動停止觀察：不再記錄任何東西
    if (state != "watching" && state != "public") || row.get::<bool, _>("stopped") {
        return Ok(Outcome::Skipped);
    }
    let captured: Option<DateTime<Utc>> = row.get("captured_at");
    let first_seen: DateTime<Utc> = row.get("first_seen_at");
    let last_checked: Option<DateTime<Utc>> = row.get("last_checked_at");
    let last_fetched: Option<DateTime<Utc>> = row.get("last_fetched_at");
    let posted: DateTime<Utc> = row.get("posted_ts");
    let old_body: Option<String> = row.get("latest_body");
    let old_sha: Option<Vec<u8>> = row.get("latest_sha256");
    let mut checks: i16 = row.get("checks_done");
    let mut seq: i32 = row.get("latest_seq");

    let sha = Sha256::digest(art.body.as_bytes()).to_vec();
    let ip_enc = if art.ips.is_empty() { None } else { Some(cipher.seal(art.ips.join("\n").as_bytes())?) };

    let now = Utc::now();
    let net = schedule::net_push(art.pushes.iter().map(|p| p.tag.as_str()));
    let count = |t: &str| art.pushes.iter().filter(|p| p.tag.trim() == t).count() as i32;
    let (up, down) = (count("推"), count("噓"));
    let arrow = art.pushes.len() as i32 - up - down;
    let mut changed = false;
    let mut published = false;
    let mut new_state = state.clone();

    if captured.is_none() {
        checks = 0;
    } else {
        if let (Some(old), true) = (old_body.as_deref(), old_sha.as_deref() != Some(sha.as_slice())) {
            // 舊版改存「反向差異」（從新版還原回舊版），每 SNAPSHOT_EVERY 版存一份完整快照。
            let snapshot = seq % SNAPSHOT_EVERY == 0;
            let data = if snapshot { old.to_string() } else { diffy::create_patch(&art.body, old).to_string() };
            sqlx::query(
                "INSERT INTO archive.article_versions (article_id, seq, captured_at, is_snapshot, data)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(job.id)
            .bind(seq)
            .bind(last_checked.unwrap_or_else(Utc::now))
            .bind(snapshot)
            .bind(data)
            .execute(&mut *tx)
            .await?;
            seq += 1;
            changed = true;
        }
        checks += 1;
        if state == "watching" && policy.old_enough_to_publish(first_seen, now) {
            new_state = "public".into();
            published = true;
        }
    }
    let next = policy.next_check(first_seen, now);

    sqlx::query(
        "UPDATE archive.articles
            SET author = $2, title = $3, posted_at_text = $4,
                captured_at = COALESCE(captured_at, now()),
                checks_done = $5, state = $6::archive.article_state,
                published_at = CASE WHEN $7 THEN now() ELSE published_at END,
                next_check_at = $8, last_checked_at = now(), miss_count = 0,
                latest_seq = $9, latest_body = $10, latest_sha256 = $11, ip_enc = $12,
                last_fetched_at = now(), net_push = $13,
                hot_at = CASE WHEN hot_at IS NULL AND $13 >= $14 THEN now() ELSE hot_at END,
                push_up = $15, push_down = $16, push_arrow = $17
          WHERE id = $1",
    )
    .bind(job.id)
    .bind(&art.author)
    .bind(&art.title)
    .bind(&art.time_text)
    .bind(checks)
    .bind(&new_state)
    .bind(published)
    .bind(next)
    .bind(seq)
    .bind(&art.body)
    .bind(&sha)
    .bind(ip_enc)
    .bind(net)
    .bind(policy.hot_threshold)
    .bind(up)
    .bind(down)
    .bind(arrow)
    .execute(&mut *tx)
    .await?;

    let added = insert_pushes(&mut tx, cipher, job.id, art).await?;
    // 上次還在、這次沒看到的推文（這次看到的 last_seen_at 已經是 now()）
    let removed: i64 = match last_fetched {
        Some(prev) => sqlx::query_scalar(
            "SELECT count(*) FROM archive.pushes WHERE article_id = $1 AND last_seen_at >= $2 AND last_seen_at < now()",
        )
        .bind(job.id)
        .bind(prev)
        .fetch_one(&mut *tx)
        .await?,
        None => 0,
    };
    // 快照：第一次擷取，或內文／推文有變化才記
    if captured.is_none() || changed || added > 0 || removed > 0 {
        sqlx::query(
            "INSERT INTO archive.snapshots (article_id, taken_at, body_seq, body_changed, push_count, pushes_added, pushes_removed, net_push)
             VALUES ($1, now(), $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
        )
        .bind(job.id)
        .bind(seq)
        .bind(changed)
        .bind(i32::try_from(art.pushes.len()).unwrap_or(i32::MAX))
        .bind(i32::try_from(added).unwrap_or(i32::MAX))
        .bind(i32::try_from(removed).unwrap_or(i32::MAX))
        .bind(net)
        .execute(&mut *tx)
        .await?;
    }

    // 簽名檔：依作者 PTT ID 存（同一份只存一次），並記錄這篇用了哪一份
    if let (Some(sig), Some(uid)) = (art.signature.as_deref(), pintt_common::ptt_text::author_id(&art.author)) {
        let sha = Sha256::digest(sig.as_bytes()).to_vec();
        sqlx::query(
            "INSERT INTO archive.signatures (user_id, sha256, body) VALUES ($1, $2, $3)
             ON CONFLICT (user_id, sha256) DO UPDATE SET last_seen_at = now()",
        )
        .bind(uid)
        .bind(&sha)
        .bind(sig)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO archive.article_signatures (article_id, user_id, sha256) VALUES ($1, $2, $3)
             ON CONFLICT (article_id) DO UPDATE SET user_id = EXCLUDED.user_id, sha256 = EXCLUDED.sha256",
        )
        .bind(job.id)
        .bind(uid)
        .bind(&sha)
        .execute(&mut *tx)
        .await?;
    }

    if !art.links.is_empty() {
        sqlx::query(
            "INSERT INTO archive.article_links (article_id, url)
             SELECT $1, u FROM unnest($2::text[]) AS u
             ON CONFLICT DO NOTHING",
        )
        .bind(job.id)
        .bind(&art.links)
        .execute(&mut *tx)
        .await?;
    }

    // 依熱度分級：用這次與上次之間的新推文速度決定觀察等級與下次複查（覆寫固定時程算出的時間）
    let mut next = next;
    if policy.tiered {
        let since = match last_fetched {
            Some(t) => t,
            // 第一次擷取：從發文時間算（至少 10 分鐘，避免剛發文的雜訊）
            None => posted,
        };
        let hours = ((now - since).num_seconds().max(600)) as f64 / 3600.0;
        let new_pushes = if captured.is_none() { art.pushes.len() as i64 } else { added };
        let level = policy.level(new_pushes as f64 / hours, changed);
        let tiered = policy.next_tiered(first_seen, now, level);
        // 剛發文的試探複查：比分級算出的時間早就先查
        next = tiered.map(|(t, _)| match policy.next_probe(posted, now) {
            Some(p) => t.min(p),
            None => t,
        });
        sqlx::query("UPDATE archive.articles SET next_check_at = $2, watch_level = $3 WHERE id = $1")
            .bind(job.id)
            .bind(next)
            .bind(tiered.map(|(_, l)| i16::from(l)))
            .execute(&mut *tx)
            .await?;
    }

    tx.commit().await?;
    Ok(if captured.is_none() {
        Outcome::Captured
    } else {
        Outcome::Checked { changed, published, frozen: next.is_none() }
    })
}

/// 推文只新增不修改內容。以（標籤、ID、內容、時間）的雜湊加上重複次數當鍵；
/// 每次擷取更新 last_seen_at，之後就能還原任一時間點有哪些推文（被刪的推文也留著）。
/// 回傳新出現的推文數。
async fn insert_pushes(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cipher: &Cipher,
    article_id: i64,
    art: &Article,
) -> Result<i64> {
    if art.pushes.is_empty() {
        return Ok(0);
    }
    let mut seen: HashMap<Vec<u8>, i32> = HashMap::new();
    let (mut hashes, mut occ, mut ord) = (Vec::new(), Vec::new(), Vec::new());
    let (mut tags, mut users, mut contents, mut times, mut ips) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (i, p) in art.pushes.iter().enumerate() {
        let h = Sha256::digest(format!("{}\u{1f}{}\u{1f}{}\u{1f}{}", p.tag, p.user_id, p.content, p.time_text)).to_vec();
        let n = seen.entry(h.clone()).or_insert(0);
        *n += 1;
        hashes.push(h);
        occ.push(*n);
        ord.push(i32::try_from(i).unwrap_or(i32::MAX));
        tags.push(p.tag.clone());
        users.push(p.user_id.clone());
        contents.push(p.content.clone());
        times.push(p.time_text.clone());
        ips.push(match &p.ip {
            Some(ip) => Some(cipher.seal(ip.as_bytes())?),
            None => None,
        });
    }
    let added: i64 = sqlx::query_scalar(
        "WITH up AS (
           INSERT INTO archive.pushes (article_id, push_hash, occurrence, ord, tag, user_id, content, time_text, ip_enc)
           SELECT $1, * FROM unnest($2::bytea[], $3::int[], $4::int[], $5::text[], $6::text[], $7::text[], $8::text[], $9::bytea[])
           ON CONFLICT (article_id, push_hash, occurrence) DO UPDATE SET last_seen_at = now()
           RETURNING (xmax = 0) AS inserted)
         SELECT count(*) FILTER (WHERE inserted) FROM up",
    )
    .bind(article_id)
    .bind(&hashes)
    .bind(&occ)
    .bind(&ord)
    .bind(&tags)
    .bind(&users)
    .bind(&contents)
    .bind(&times)
    .bind(&ips)
    .fetch_one(&mut **tx)
    .await?;
    Ok(added)
}

/// 抓到 404：連續兩次才算被刪除（避免偶發錯誤），第一次先 10 分鐘後重試。
/// 觀察期內被刪 → 已刪除（私有）。公開後才被刪 → 維持公開，只記錄刪除時間。
pub async fn mark_missing(pool: &PgPool, id: i64) -> Result<Option<String>> {
    let row = sqlx::query(
        "UPDATE archive.articles
            SET miss_count = miss_count + 1,
                last_checked_at = now(),
                state = CASE WHEN miss_count + 1 >= 2 AND state = 'watching'
                             THEN 'deleted'::archive.article_state ELSE state END,
                ptt_deleted_at = CASE WHEN miss_count + 1 >= 2 THEN now() ELSE ptt_deleted_at END,
                next_check_at = CASE WHEN miss_count + 1 >= 2 THEN NULL
                                     ELSE now() + interval '10 minutes' END
          WHERE id = $1 AND state IN ('watching', 'public') AND watch_stopped_at IS NULL
      RETURNING state::text AS state, miss_count",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|r| {
        let misses: i16 = r.get("miss_count");
        (misses >= 2).then(|| r.get("state"))
    }))
}

// ---------- 刪除原因與過期 ----------

pub struct Pending {
    pub id: i64,
    pub board: String,
    pub ptt_id: String,
    pub author: String,
}

/// 下一篇已確認刪除、還沒查原因的文章
pub async fn pending_reason(pool: &PgPool) -> Result<Option<Pending>> {
    let r = sqlx::query(
        r"SELECT a.id, b.name AS board, a.ptt_id, coalesce(a.author, a.index_author) AS author
            FROM archive.articles a JOIN archive.boards b ON b.id = a.board_id
           WHERE a.ptt_deleted_at IS NOT NULL AND a.ptt_delete_reason IS NULL
           ORDER BY a.ptt_deleted_at LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(r.map(|r| Pending { id: r.get("id"), board: r.get("board"), ptt_id: r.get("ptt_id"), author: r.get("author") }))
}

pub async fn set_reason(pool: &PgPool, id: i64, code: &str, detail: Option<&str>) -> Result<()> {
    let n = sqlx::query("UPDATE archive.articles SET ptt_delete_reason = $2, ptt_delete_detail = $3 WHERE id = $1")
        .bind(id)
        .bind(code)
        .bind(detail.map(|d| d.chars().take(64).collect::<String>()))
        .execute(pool)
        .await?
        .rows_affected();
    // 寫不進去就報錯（避免同一篇一直被重查）
    anyhow::ensure!(n == 1, "無法記錄刪除原因（文章 {id}）");
    Ok(())
}

/// 該檢查過期線的看板：有我們備份的文章、且超過一天沒檢查
pub async fn boards_due_expire_check(pool: &PgPool, limit: i64) -> Result<Vec<(i16, String)>> {
    Ok(sqlx::query(
        r"SELECT b.id, b.name FROM archive.boards b
           WHERE b.enabled AND (b.expire_checked_at IS NULL OR b.expire_checked_at < now() - interval '24 hours')
             AND EXISTS (SELECT 1 FROM archive.articles a WHERE a.board_id = b.id)
           ORDER BY b.expire_checked_at NULLS FIRST LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| (r.get("id"), r.get("name")))
    .collect())
}

/// 記錄過期線，並把比它舊、還沒標記刪除的文章標成「過期」。回傳標記了幾篇。
pub async fn apply_expire_floor(pool: &PgPool, board_id: i16, floor: Option<DateTime<Utc>>) -> Result<u64> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE archive.boards SET expire_floor = $2, expire_checked_at = now() WHERE id = $1")
        .bind(board_id)
        .bind(floor)
        .execute(&mut *tx)
        .await?;
    let n = match floor {
        Some(f) => sqlx::query(
            r"UPDATE archive.articles
                 SET ptt_deleted_at = now(), ptt_delete_reason = 'expired', next_check_at = NULL
               WHERE board_id = $1 AND posted_ts < $2 AND ptt_deleted_at IS NULL AND state IN ('watching', 'public')",
        )
        .bind(board_id)
        .bind(f)
        .execute(&mut *tx)
        .await?
        .rows_affected(),
        None => 0,
    };
    tx.commit().await?;
    Ok(n)
}
