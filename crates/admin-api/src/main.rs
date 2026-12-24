//! pintt-admin-api：後台 API。
//!
//! 用法：
//!   pintt-admin-api                      啟動服務
//!   pintt-admin-api bootstrap <帳號>      建立第一位超級管理員（印出一次性初始密碼）

mod account;
mod admins;
mod articles;
mod audit;
mod auth;
mod error;
mod limiter;
mod mail;
mod members;
mod memes;
mod requests;
mod seo_topics;
mod ops;
mod password;
mod settings_api;
mod social;
mod stats;
mod totp;

use anyhow::{bail, Context, Result};
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use pintt_common::crypto::Cipher;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::signal::unix::{signal, SignalKind};
use tracing::info;

pub struct Config {
    pub cookie_name: String,
    pub cookie_secure: bool,
    pub trust_proxy: bool,
    /// 允許的 Origin（逗號分隔，例如 https://admin.pintt.cc）；有 Origin 標頭時必須是其中之一
    pub allowed_origins: Vec<String>,
    /// 維運代理的 Unix socket
    pub agent_socket: String,
}

#[derive(Clone)]
pub struct AppState {
    pub pool: sqlx::PgPool,
    pub totp_cipher: Arc<Cipher>,
    pub ip_cipher: Arc<Cipher>,
    /// 第三方憑證（ntfy token 等）
    pub secrets_cipher: Arc<Cipher>,
    pub limiter: Arc<limiter::Limiter>,
    pub cfg: Arc<Config>,
    pub live: pintt_common::settings::Live,
}

fn env(key: &str, default: Option<&str>) -> Result<String> {
    match (std::env::var(key), default) {
        (Ok(v), _) => Ok(v),
        (Err(_), Some(d)) => Ok(d.to_string()),
        (Err(_), None) => bail!("缺少環境變數 {key}"),
    }
}

fn flag(key: &str, default: bool) -> Result<bool> {
    match env(key, Some(if default { "true" } else { "false" }))?.as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        v => bail!("{key} 必須是 true/false，收到 {v}"),
    }
}

async fn connect() -> Result<sqlx::PgPool> {
    let pw_file = env("DB_PASSWORD_FILE", None)?;
    let pw = std::fs::read_to_string(&pw_file).with_context(|| format!("無法讀取 {pw_file}"))?;
    let opts = PgConnectOptions::new()
        .host(&env("DB_HOST", Some("db"))?)
        .database(&env("DB_NAME", Some("pintt"))?)
        .username(&env("DB_USER", Some("pintt_admin"))?)
        .password(pw.trim())
        .application_name("pintt-admin-api");
    Ok(PgPoolOptions::new().max_connections(6).connect_with(opts).await?)
}

/// 防 CSRF：改變狀態的請求必須帶自訂標頭（跨站表單送不出這種標頭，跨站 fetch 會被 CORS 預檢擋下，
/// 而這個 API 不回任何 CORS 標頭）。另外 Cookie 是 SameSite=Strict，Origin 若有也必須相符。
async fn csrf_guard(cfg: Arc<Config>, req: Request, next: Next) -> Response {
    let m = req.method();
    if m != Method::GET && m != Method::HEAD {
        let has_header = req.headers().get("x-pintt-csrf").is_some_and(|v| v == "1");
        let origin_ok = match req.headers().get(header::ORIGIN) {
            Some(o) if !cfg.allowed_origins.is_empty() => cfg.allowed_origins.iter().any(|a| a.as_bytes() == o.as_bytes()),
            _ => true,
        };
        if !has_header || !origin_ok {
            return (StatusCode::FORBIDDEN, "csrf").into_response();
        }
    }
    next.run(req).await
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"));
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    res
}

fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/auth/login", post(auth::login))
        .route("/auth/totp/enroll", get(auth::enroll_start).post(auth::enroll_finish))
        .route("/auth/totp", post(auth::verify_totp))
        .route("/auth/reauth", post(auth::reauth))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/password", post(auth::change_password))
        .route("/me", get(auth::me))
        .route("/articles", get(articles::search))
        .route("/articles/{id}", get(articles::get))
        .route("/articles/{id}/versions/{seq}", get(articles::version))
        .route("/articles/{id}/takedown", post(articles::takedown))
        .route("/articles/{id}/restore", post(articles::restore))
        .route("/articles/{id}/public-hidden", post(articles::set_public_hidden))
        .route("/articles/{id}/purge", post(articles::purge))
        .route("/articles/{id}/pushes/mask", post(articles::mask_push))
        .route("/articles/{id}/pushes/masked", get(articles::masked_pushes))
        .route("/articles/{id}/snapshot", get(articles::snapshot))
        .route("/articles/{id}/watch", post(articles::set_watch))
        .route("/articles/{id}/pageviews", get(articles::pageviews))
        .route("/mask-rules", get(articles::rules).post(articles::create_rule))
        .route("/mask-rules/{id}", axum::routing::delete(articles::delete_rule))
        .route("/account", get(account::get).patch(account::update))
        .route("/account/recovery-codes", post(account::regenerate_codes))
        .route("/account/logout-others", post(account::logout_others))
        .route("/admins", get(admins::list).post(admins::create))
        .route("/admins/{id}", axum::routing::patch(admins::update))
        .route("/admins/{id}/reset", post(admins::reset))
        .route("/audit", get(audit::list))
        .route("/audit/verify", get(audit::verify))
        .route("/settings", get(settings_api::list))
        .route("/settings/history", get(settings_api::history))
        .route("/settings/{key}", axum::routing::put(settings_api::set).delete(settings_api::reset))
        .route("/version", get(settings_api::version))
        .route("/stats", get(stats::overview))
        .route("/ops/status", get(ops::status))
        .route("/ops/restart", post(ops::restart))
        .route("/ops/logs", get(ops::logs))
        .route("/ops/notifications", get(ops::notifications))
        .route("/ops/notifications/test", post(ops::test_notification))
        .route("/ops/ntfy-token", axum::routing::put(ops::set_ntfy_token))
        .route("/ops/secrets/{key}", axum::routing::put(ops::set_secret))
        .route("/mail", get(mail::list))
        .route("/mail/{id}", get(mail::get))
        .route("/mail/{id}/seen", post(mail::set_seen))
        .route("/mail/{id}/reply", post(mail::reply))
        .route("/mail/{id}/replies/{reply}/retry", post(mail::retry_reply))
        .route("/ops/storage", get(ops::storage))
        .route("/ops/storage/r2-test", post(ops::r2_test))
        .route("/ops/storage/offsite-test", post(ops::offsite_test))
        .route("/ops/storage/backup-now", post(ops::backup_now))
        .route("/ops/storage/archive-purge", post(ops::archive_purge))
        .route("/members", get(members::list))
        .route("/members/{id}", get(members::get).patch(members::update))
        .route("/requests", get(requests::list))
        .route("/requests/{id}/decide", post(requests::decide))
        .route("/requests/{id}/proofs/{n}", get(requests::proof))
        .route("/memes", get(memes::list))
        .route("/memes/{id}/decide", post(memes::decide))
        .route("/memes/{id}/thumb", get(memes::thumb))
        .route("/social", get(social::list))
        .route("/social/generate", post(social::generate))
        .route("/social/items/{id}", post(social::act))
        .route("/feed", get(social::feed))
        .route("/feed/test", post(social::feed_test))
        .route("/seo/overview", get(seo_topics::overview))
        .route("/seo/batches/{id}/abandon", post(seo_topics::abandon_batch))
        .route("/seo/topics", get(seo_topics::list))
        .route("/seo/topics/{id}/decide", post(seo_topics::decide));
    let cfg = state.cfg.clone();
    Router::new()
        .nest("/api", api)
        .route("/healthz", get(|| async {
            axum::Json(serde_json::json!({
                "ok": true,
                "service": "admin-api",
                "version": env!("CARGO_PKG_VERSION"),
                "commit": option_env!("GIT_COMMIT").unwrap_or("dev"),
            }))
        }))
        .layer(middleware::from_fn(move |req, next| csrf_guard(cfg.clone(), req, next)))
        .layer(middleware::from_fn(security_headers))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let pool = connect().await?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => {}
        Some("bootstrap") => {
            let user = args.get(1).context("用法：pintt-admin-api bootstrap <帳號>")?;
            let pw = admins::bootstrap(&pool, user).await?;
            println!("已建立超級管理員 {user}");
            println!("初始密碼（只顯示這一次）：{pw}");
            println!("第一次登入時必須設定 TOTP，並改掉這組密碼。");
            return Ok(());
        }
        Some(other) => bail!("未知的指令：{other}"),
    }

    let cookie_secure = flag("COOKIE_SECURE", true)?;
    let live = pintt_common::settings::Live::start(pool.clone()).await?;
    let state = AppState {
        live: live.clone(),
        pool,
        totp_cipher: Arc::new(Cipher::from_file(&env("TOTP_KEY_FILE", None)?)?),
        ip_cipher: Arc::new(Cipher::from_file(&env("IP_KEY_FILE", None)?)?),
        secrets_cipher: Arc::new(Cipher::from_file(&env("SECRETS_KEY_FILE", None)?)?),
        limiter: Arc::new(limiter::Limiter::default()),
        cfg: Arc::new(Config {
            // __Host- 前綴要求 Secure；只有明確關閉 Secure（本機開發）才改用一般名稱
            cookie_name: if cookie_secure { "__Host-pintt_admin".into() } else { "pintt_admin".into() },
            cookie_secure,
            trust_proxy: flag("TRUST_PROXY", false)?,
            allowed_origins: std::env::var("ALLOWED_ORIGIN")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            agent_socket: env("AGENT_SOCKET", Some("/run/pintt-ops/agent.sock"))?,
        }),
    };
    // 定期清掉過期的 Session
    let pool = state.pool.clone();
    tokio::spawn(async move {
        loop {
            let s = live.get();
            let _ = sqlx::query(
                r"DELETE FROM admin.sessions
                   WHERE (stage = 'full' AND (last_seen_at < now() - make_interval(mins => $1)
                                              OR created_at < now() - make_interval(hours => $2)))
                      OR (stage <> 'full' AND created_at < now() - interval '10 minutes')",
            )
            .bind(s.int("auth.session_idle_minutes") as i32)
            .bind(s.int("auth.session_absolute_hours") as i32)
            .execute(&pool)
            .await;
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
        }
    });

    let addr: SocketAddr = env("LISTEN", Some("0.0.0.0:8081"))?.parse().context("LISTEN")?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(%addr, version = env!("CARGO_PKG_VERSION"), commit = option_env!("GIT_COMMIT").unwrap_or("dev"), "pintt-admin-api 啟動");
    let mut term = signal(SignalKind::terminate())?;
    axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = term.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
        })
        .await?;
    Ok(())
}
