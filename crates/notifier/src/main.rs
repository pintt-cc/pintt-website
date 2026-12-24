//! pintt-notifier：送 ntfy 通知、偵測異常。
//!
//! - 每 15 秒把 ops.notifications 裡待送的通知送到 ntfy（JSON 格式，支援中文標題）。
//! - 每 60 秒檢查：爬蟲停擺、複查落後、磁碟／記憶體／負載、容器異常、登入失敗暴增；每小時驗證稽核雜湊鏈。
//!   問題開始時通知一次，持續時依設定間隔再提醒，恢復時再通知一次。
//! - 門檻全部來自網站設定。
//! - 客服信箱：IMAP 收信、SMTP 寄出後台排入的回覆（見 mail.rs）。
//! - 頻道推播：文章變爆時發到 Telegram／Discord 頻道（見 feed.rs，設定 feed.*，預設關閉）。

#[path = "../../ops-agent/src/proto.rs"]
#[allow(dead_code)]
mod proto;
#[path = "../../ops-agent/src/client.rs"]
mod client;
mod feed;
mod mail;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use pintt_common::crypto::Cipher;
use pintt_common::notify::{enqueue, secret_aad, NTFY_TOKEN_KEY};
use pintt_common::settings::{Live, Settings};
use proto::{Request, Response};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Row};
use std::time::Duration;
use tracing::{info, warn};

struct Ctx {
    pool: PgPool,
    live: Live,
    cipher: Cipher,
    http: reqwest::Client,
    agent: String,
}

fn env(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

// ---------- 送出 ----------

async fn ntfy_token(ctx: &Ctx) -> Result<Option<String>> {
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT value_enc FROM config.secrets WHERE key = $1")
        .bind(NTFY_TOKEN_KEY)
        .fetch_optional(&ctx.pool)
        .await?;
    match enc {
        Some(e) => Ok(Some(String::from_utf8(ctx.cipher.open_aad(&e, &secret_aad(NTFY_TOKEN_KEY))?)?)),
        None => Ok(None),
    }
}

/// ntfy 會把 tags 裡的表情符號代碼（例如 email、warning）顯示成表情符號放在標題前面；
/// 標題本身又以表情符號開頭時會重複出現兩次，所以有 tags 時拿掉標題開頭的表情符號。
fn title_for_ntfy(title: &str, has_tags: bool) -> String {
    if !has_tags {
        return title.to_string();
    }
    let emoji = |c: char| {
        matches!(c as u32, 0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2300..=0x23FF | 0x2B00..=0x2BFF | 0xFE0F | 0x200D | 0x20E3)
    };
    let t = title.trim_start_matches(|c: char| emoji(c) || c == ' ');
    if t.is_empty() { title.to_string() } else { t.to_string() }
}

async fn send_one(ctx: &Ctx, s: &Settings, token: Option<&str>, row: &sqlx::postgres::PgRow) -> Result<()> {
    let base = s.text("notify.ntfy.url").trim_end_matches('/');
    if !base.starts_with("https://") {
        bail!("ntfy 伺服器網址必須是 https://");
    }
    let tags = row.get::<Vec<String>, _>("tags");
    let body = serde_json::json!({
        "topic": s.text("notify.ntfy.topic"),
        "title": title_for_ntfy(&row.get::<String, _>("title"), !tags.is_empty()),
        "message": row.get::<String, _>("message"),
        "priority": row.get::<i16, _>("priority"),
        "tags": tags,
    });
    let mut req = ctx.http.post(base).header("Content-Type", "application/json").body(serde_json::to_vec(&body)?);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let res = req.send().await.context("連不到 ntfy")?;
    if !res.status().is_success() {
        let st = res.status();
        let text: String = res.text().await.unwrap_or_default().chars().take(200).collect();
        bail!("ntfy 回應 {st}：{text}");
    }
    Ok(())
}

async fn drain(ctx: &Ctx) -> Result<()> {
    let s = ctx.live.get();
    let topic = s.text("notify.ntfy.topic");
    if !s.bool("notify.ntfy.enabled") || topic.is_empty() {
        // 通知關閉：不累積（之後開啟時不會一次湧出舊通知）
        sqlx::query("UPDATE ops.notifications SET gave_up = true, last_error = '通知未啟用' WHERE sent_at IS NULL AND NOT gave_up")
            .execute(&ctx.pool)
            .await?;
        return Ok(());
    }
    let rows = sqlx::query(
        r"SELECT id, title, message, priority, tags, attempts FROM ops.notifications
           WHERE sent_at IS NULL AND NOT gave_up
             AND (attempts = 0 OR created_at + make_interval(mins => attempts * attempts) < now())
           ORDER BY id LIMIT 20",
    )
    .fetch_all(&ctx.pool)
    .await?;
    if rows.is_empty() {
        return Ok(());
    }
    let token = ntfy_token(ctx).await?;
    for r in rows {
        let id: i64 = r.get("id");
        match send_one(ctx, &s, token.as_deref(), &r).await {
            Ok(()) => {
                sqlx::query("UPDATE ops.notifications SET sent_at = now(), attempts = attempts + 1, last_error = NULL WHERE id = $1")
                    .bind(id)
                    .execute(&ctx.pool)
                    .await?;
            }
            Err(e) => {
                warn!(id, "通知送出失敗：{e:#}");
                sqlx::query(
                    "UPDATE ops.notifications SET attempts = attempts + 1, last_error = $2, gave_up = attempts + 1 >= 6 WHERE id = $1",
                )
                .bind(id)
                .bind(format!("{e:#}").chars().take(500).collect::<String>())
                .execute(&ctx.pool)
                .await?;
            }
        }
        // ntfy.sh 免費額度有速率限制
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}

// ---------- 異常偵測 ----------

struct Check {
    key: &'static str,
    label: &'static str,
    firing: bool,
    detail: String,
}

fn gb(b: u64) -> f64 {
    b as f64 / 1024f64.powi(3)
}

async fn run_checks(ctx: &Ctx, s: &Settings, verify_audit: bool) -> Result<Vec<Check>> {
    let mut out = Vec::new();
    let p = &ctx.pool;

    let stale_min = s.int("ops.alert.scan_stale_minutes");
    let last_scan: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT min(last_scan_at) FROM archive.boards WHERE enabled").fetch_one(p).await?;
    let age = last_scan.map(|t| (Utc::now() - t).num_minutes());
    out.push(Check {
        key: "crawler_stale",
        label: "爬蟲停擺",
        firing: age.is_none_or(|a| a > stale_min),
        detail: match age {
            Some(a) => format!("最久沒掃描的看板已經 {a} 分鐘沒掃（門檻 {stale_min} 分鐘）"),
            None => "看板從未掃描".into(),
        },
    });

    let discovery_lag: Option<i64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM now() - covered_until)::bigint / 60
           FROM archive.discovery_cursor WHERE source = 'ALLPOST'",
    ).fetch_optional(p).await?;
    out.push(Check {
        key: "allpost_coverage",
        label: "ALLPOST 掃描落後",
        firing: s.bool("crawler.use_allpost") && discovery_lag.is_some_and(|m| m > 30),
        detail: format!("最近連續掃完的範圍距今 {} 分鐘", discovery_lag.unwrap_or(0)),
    });

    let (full_age, site_age): (Option<i64>, Option<i64>) = sqlx::query_as(
        r"SELECT extract(epoch FROM now() - max(finished_at) FILTER (WHERE kind = 'full'))::bigint / 60,
                 extract(epoch FROM now() - max(finished_at) FILTER (WHERE kind = 'site' AND target = 'offsite'))::bigint / 60
             FROM ops.backups WHERE error IS NULL AND finished_at IS NOT NULL",
    ).fetch_one(p).await?;
    for (key, label, enabled, age, limit) in [
        ("backup_full_stale", "完整備份逾期", s.bool("backup.enabled"), full_age, 28 * 60),
        ("backup_site_stale", "冷儲存網站資料備份逾期", s.bool("offsite.enabled"), site_age, 3 * 60),
    ] {
        out.push(Check {
            key, label, firing: enabled && age.is_none_or(|m| m > limit),
            detail: age.map_or_else(|| "尚無成功備份".into(), |m| format!("最近成功備份距今 {m} 分鐘")),
        });
    }
    let archive_errors: i64 = sqlx::query_scalar(
        r"SELECT count(*) FROM ops.archive_requests
           WHERE (done_at IS NULL AND requested_at < now() - interval '10 minutes')
              OR (done_at >= now() - interval '10 minutes' AND error IS NOT NULL
                  AND error NOT LIKE 'not_found%' AND error NOT LIKE 'too_large%')",
    ).fetch_one(p).await?;
    out.push(Check {
        key: "archive_restore_failed", label: "冷儲存取回異常", firing: archive_errors > 0,
        detail: format!("{archive_errors} 筆取回請求逾時或近期失敗"),
    });

    let overdue: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM archive.articles WHERE next_check_at < now() - interval '10 minutes' AND state IN ('watching', 'public')",
    )
    .fetch_one(p)
    .await?;
    let max = s.int("ops.alert.overdue_max");
    out.push(Check {
        key: "crawl_backlog",
        label: "複查落後",
        firing: overdue > max,
        detail: format!("逾期超過 10 分鐘未複查的文章 {overdue} 篇（門檻 {max}）"),
    });

    let fails: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin.audit_log WHERE action IN ('login_failed', 'reauth_failed') AND at > now() - interval '10 minutes'",
    )
    .fetch_one(p)
    .await?;
    let max = s.int("ops.alert.login_failures_10m");
    out.push(Check {
        key: "login_failures",
        label: "後台登入失敗暴增",
        firing: fails > max,
        detail: format!("10 分鐘內登入／重新驗證失敗 {fails} 次（門檻 {max}）"),
    });

    if verify_audit {
        let bad: Option<i64> = sqlx::query_scalar("SELECT admin.audit_verify()").fetch_one(p).await?;
        out.push(Check {
            key: "audit_chain",
            label: "稽核紀錄遭竄改",
            firing: bad.is_some(),
            detail: match bad {
                Some(id) => format!("雜湊鏈在第 {id} 筆斷掉"),
                None => "雜湊鏈完整".into(),
            },
        });
    }

    let wait = Duration::from_secs(20);
    let host = client::call(&ctx.agent, &Request::Host, wait).await;
    let containers = client::call(&ctx.agent, &Request::Containers, wait).await;
    out.push(Check {
        key: "agent_unreachable",
        label: "維運代理無回應",
        firing: host.is_err() || containers.is_err(),
        detail: host.as_ref().err().or(containers.as_ref().err()).map(|e| format!("{e:#}")).unwrap_or_else(|| "正常".into()),
    });
    if let Ok(Response::Host(h)) = host {
        let min_gb = s.int("ops.alert.disk_free_gb");
        out.push(Check {
            key: "disk_low",
            label: "磁碟空間不足",
            firing: gb(h.disk_free) < min_gb as f64,
            detail: format!("剩 {:.1} GB／共 {:.1} GB（門檻 {min_gb} GB）", gb(h.disk_free), gb(h.disk_total)),
        });
        let min_mb = s.int("ops.alert.mem_available_mb");
        let avail_mb = h.mem_available / 1024 / 1024;
        out.push(Check {
            key: "mem_low",
            label: "記憶體不足",
            firing: avail_mb < min_mb as u64,
            detail: format!("可用 {avail_mb} MB／共 {} MB（門檻 {min_mb} MB）", h.mem_total / 1024 / 1024),
        });
        let per = s.int("ops.alert.load_per_cpu") as f64 / 100.0;
        let limit = per * h.cpus.max(1) as f64;
        out.push(Check {
            key: "load_high",
            label: "主機負載過高",
            firing: h.load[2] > limit,
            detail: format!("15 分鐘負載 {:.2}（{} 顆 CPU，門檻 {:.2}）", h.load[2], h.cpus, limit),
        });
    }
    if let Ok(Response::Containers { items, required, incomplete }) = containers {
        // 以代理給的必要服務清單核對：容器不見了（清單是空的也一樣）也算異常，不是只看回傳的那幾個
        let bad = proto::container_problems(&items, &required);
        let note = if incomplete.is_empty() { String::new() } else { format!("（{} 的細節讀取逾時，狀態以容器清單為準）", incomplete.join("、")) };
        out.push(Check {
            key: "container_down",
            label: "服務異常",
            firing: !bad.is_empty(),
            detail: if bad.is_empty() { format!("所有服務正常{note}") } else { format!("{}{note}", bad.join("、")) },
        });
    }
    Ok(out)
}

async fn evaluate(ctx: &Ctx, verify_audit: bool) -> Result<()> {
    let s = ctx.live.get();
    let repeat = s.int("ops.alert.repeat_minutes");
    for c in run_checks(ctx, &s, verify_audit).await? {
        let prev = sqlx::query("SELECT firing, since, last_sent_at FROM ops.alerts WHERE key = $1")
            .bind(c.key)
            .fetch_optional(&ctx.pool)
            .await?;
        let (was, since, last_sent): (bool, Option<DateTime<Utc>>, Option<DateTime<Utc>>) = match &prev {
            Some(r) => (r.get("firing"), Some(r.get("since")), r.get("last_sent_at")),
            None => (false, None, None),
        };
        let now = Utc::now();
        let (notify, title, prio, tags): (bool, String, i16, &[&str]) = match (was, c.firing) {
            (false, true) => (true, format!("⚠️ {}", c.label), 4, &["warning"]),
            (true, true) if last_sent.is_none_or(|t| (now - t).num_minutes() >= repeat) => {
                let mins = since.map(|t| (now - t).num_minutes()).unwrap_or(0);
                (true, format!("⚠️ {}（持續 {mins} 分鐘）", c.label), 4, &["warning"])
            }
            (true, false) => (true, format!("✅ {}已恢復", c.label), 2, &["white_check_mark"]),
            _ => (false, String::new(), 3, &[]),
        };
        let mut tx = ctx.pool.begin().await?;
        sqlx::query(
            r"INSERT INTO ops.alerts (key, firing, since, last_sent_at, detail, checked_at)
              VALUES ($1, $2, now(), CASE WHEN $3 THEN now() END, $4, now())
              ON CONFLICT (key) DO UPDATE SET
                firing = EXCLUDED.firing,
                since = CASE WHEN ops.alerts.firing = EXCLUDED.firing THEN ops.alerts.since ELSE now() END,
                last_sent_at = CASE WHEN $3 THEN now() ELSE ops.alerts.last_sent_at END,
                detail = EXCLUDED.detail, checked_at = now()",
        )
        .bind(c.key)
        .bind(c.firing)
        .bind(notify)
        .bind(&c.detail)
        .execute(&mut *tx)
        .await?;
        if notify {
            info!(key = c.key, firing = c.firing, "{}", c.detail);
            enqueue(&mut *tx, "alert", &format!("alert.{}", c.key), &title, &c.detail, prio, tags).await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

async fn cleanup(ctx: &Ctx) -> Result<()> {
    let pv_days = ctx.live.get().int("privacy.pageview_retention_days");
    sqlx::query("DELETE FROM ops.pageviews WHERE at < now() - make_interval(days => $1::int)")
        .bind(pv_days as i32)
        .execute(&ctx.pool)
        .await?;
    let days = ctx.live.get().int("ops.notification_retention_days");
    sqlx::query("DELETE FROM ops.notifications WHERE created_at < now() - make_interval(days => $1::int)")
        .bind(days as i32)
        .execute(&ctx.pool)
        .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let pw_file = env("DB_PASSWORD_FILE", "/run/secrets/db_notifier_pw");
    let pw = std::fs::read_to_string(&pw_file).with_context(|| format!("無法讀取 {pw_file}"))?;
    let opts = PgConnectOptions::new()
        .host(&env("DB_HOST", "db"))
        .database(&env("DB_NAME", "pintt"))
        .username(&env("DB_USER", "pintt_notifier"))
        .password(pw.trim())
        .application_name("pintt-notifier");
    let pool = PgPoolOptions::new().max_connections(4).connect_with(opts).await?;
    let ctx = Ctx {
        live: Live::start(pool.clone()).await?,
        pool,
        cipher: Cipher::from_file(&env("SECRETS_KEY_FILE", "/run/secrets/secrets_key"))?,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("pintt-notifier/", env!("CARGO_PKG_VERSION")))
            .build()?,
        agent: env("AGENT_SOCKET", "/run/pintt-ops/agent.sock"),
    };
    info!(version = env!("CARGO_PKG_VERSION"), commit = option_env!("GIT_COMMIT").unwrap_or("dev"), "pintt-notifier 啟動");

    // 客服信箱（收信、寄出回覆）：獨立的背景迴圈
    tokio::spawn(mail::run(
        ctx.pool.clone(),
        ctx.live.clone(),
        std::sync::Arc::new(Cipher::from_file(&env("SECRETS_KEY_FILE", "/run/secrets/secrets_key"))?),
    ));

    let mut feed = feed::Feed::new(ctx.pool.clone(), Cipher::from_file(&env("SECRETS_KEY_FILE", "/run/secrets/secrets_key"))?, ctx.http.clone());
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut send_tick = tokio::time::interval(Duration::from_secs(15));
    let mut check_tick = tokio::time::interval(Duration::from_secs(60));
    // 啟動時先等一分鐘再檢查，避免和其他服務一起重啟時誤報
    check_tick.reset_after(Duration::from_secs(60));
    let mut n: u64 = 0;
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = send_tick.tick() => {
                if let Err(e) = drain(&ctx).await { warn!("送通知失敗：{e:#}"); }
                if let Err(e) = feed.tick(&ctx.live.get()).await { warn!("頻道推播失敗：{e:#}"); }
            }
            _ = check_tick.tick() => {
                if let Err(e) = evaluate(&ctx, n % 60 == 0).await { warn!("異常偵測失敗：{e:#}"); }
                if n % 60 == 0 {
                    if let Err(e) = cleanup(&ctx).await { warn!("清理失敗：{e:#}"); }
                }
                n += 1;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn strips_leading_emoji_when_tagged() {
        assert_eq!(super::title_for_ntfy("📧 客服信箱有新信", true), "客服信箱有新信");
        assert_eq!(super::title_for_ntfy("⚠️ 爬蟲停擺", true), "爬蟲停擺");
        assert_eq!(super::title_for_ntfy("📧 客服信箱有新信", false), "📧 客服信箱有新信");
        assert_eq!(super::title_for_ntfy("【測試】通知", true), "【測試】通知");
    }
}
