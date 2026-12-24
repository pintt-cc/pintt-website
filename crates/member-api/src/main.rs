//! pintt-member-api：會員帳號（註冊、Email 驗證、密碼＋TOTP 登入、復原碼）。
//! 會員閱讀（所有看板、看板文章列表、單篇文章，依每位會員的權限開關）見 reading.rs。
//!
//! 另外負責公開的線上申請（刪除文章、遮蔽推文），見 requests.rs。
//!
//! 由 Caddy 把 /api/m/* 轉進來；資料庫角色 pintt_member 只碰得到 members.*、mem.*（唯讀檢視）與自己需要的金鑰。

#[path = "../../admin-api/src/error.rs"]
#[allow(dead_code)]
mod error;
#[path = "../../admin-api/src/limiter.rs"]
mod limiter;
#[path = "../../admin-api/src/password.rs"]
mod password;
#[path = "../../admin-api/src/totp.rs"]
mod totp;

mod auth;
mod bookmarks;
mod external;
mod images;
mod reading;
mod requests;

use anyhow::{bail, Context, Result};
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use pintt_common::crypto::Cipher;
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::info;

pub struct Config {
    pub cookie_name: String,
    pub cookie_secure: bool,
    pub trust_proxy: bool,
    pub allowed_origins: Vec<String>,
    /// 本機圖片目錄與冷儲存取回的快取（都唯讀掛載）
    pub image_dir: std::path::PathBuf,
    pub cache_dir: std::path::PathBuf,
}

#[derive(Clone)]
pub struct AppState {
    pub pool: sqlx::PgPool,
    pub live: pintt_common::settings::Live,
    pub limiter: Arc<limiter::Limiter>,
    pub cfg: Arc<Config>,
    /// Email／IP 的帶金鑰雜湊
    pub hash_key: Arc<Vec<u8>>,
    /// 會員 TOTP 金鑰的加密
    pub totp_cipher: Arc<Cipher>,
    /// 讀 Resend／Turnstile 金鑰
    pub secrets_cipher: Arc<Cipher>,
    /// 線上申請者 Email 的加密（寄完通知即清除）
    pub request_cipher: Arc<Cipher>,
    pub http: reqwest::Client,
}

fn env(k: &str, d: Option<&str>) -> Result<String> {
    match (std::env::var(k), d) {
        (Ok(v), _) => Ok(v),
        (Err(_), Some(d)) => Ok(d.into()),
        _ => bail!("缺少環境變數 {k}"),
    }
}

/// 防 CSRF：改變狀態的請求必須帶自訂標頭，Origin 若有也必須是允許的網址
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
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    res
}

fn derive(key_hex: &str, label: &str) -> Vec<u8> {
    Sha256::digest(format!("{label}:{}", key_hex.trim()).as_bytes()).to_vec()
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let pw_file = env("DB_PASSWORD_FILE", None)?;
    let pw = std::fs::read_to_string(&pw_file).with_context(|| format!("無法讀取 {pw_file}"))?;
    let opts = PgConnectOptions::new()
        .host(&env("DB_HOST", Some("db"))?)
        .database(&env("DB_NAME", Some("pintt"))?)
        .username(&env("DB_USER", Some("pintt_member"))?)
        .password(pw.trim())
        .application_name("pintt-member-api");
    let pool = PgPoolOptions::new().max_connections(8).connect_with(opts).await?;
    let key_file = env("MEMBER_KEY_FILE", None)?;
    let key_hex = std::fs::read_to_string(&key_file).with_context(|| format!("無法讀取 {key_file}"))?;
    let secure = env("COOKIE_SECURE", Some("true"))? == "true";
    let state = AppState {
        live: pintt_common::settings::Live::start(pool.clone()).await?,
        pool,
        limiter: Arc::new(limiter::Limiter::default()),
        cfg: Arc::new(Config {
            cookie_name: if secure { "__Host-pintt_m".into() } else { "pintt_m".into() },
            cookie_secure: secure,
            trust_proxy: env("TRUST_PROXY", Some("false"))? == "true",
            allowed_origins: env("ALLOWED_ORIGIN", Some(""))?.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            image_dir: env("IMAGE_DIR", Some("/data/images"))?.into(),
            cache_dir: env("IMAGE_CACHE_DIR", Some("/data/image-cache"))?.into(),
        }),
        // 同一把會員金鑰衍生出三把不同用途的金鑰
        hash_key: Arc::new(derive(&key_hex, "pintt-member-hash")),
        totp_cipher: Arc::new(Cipher::from_key(&derive(&key_hex, "pintt-member-totp"))?),
        secrets_cipher: Arc::new(Cipher::from_file(&env("SECRETS_KEY_FILE", None)?)?),
        request_cipher: Arc::new(Cipher::from_key(&derive(&key_hex, "pintt-request-email"))?),
        http: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("pintt-member-api/", env!("CARGO_PKG_VERSION")))
            .build()?,
    };

    // 定期清掉過期的 Session、驗證 token 與舊事件
    let pool = state.pool.clone();
    let live = state.live.clone();
    tokio::spawn(async move {
        loop {
            let s = live.get();
            let _ = sqlx::query(
                r"DELETE FROM members.sessions
                   WHERE (stage = 'full' AND last_seen_at < now() - make_interval(days => $1))
                      OR (stage <> 'full' AND created_at < now() - interval '10 minutes')",
            )
            .bind(s.int("member.session_idle_days") as i32)
            .execute(&pool)
            .await;
            let _ = sqlx::query("DELETE FROM members.email_tokens WHERE expires_at < now() - interval '1 day'").execute(&pool).await;
            let _ = sqlx::query("DELETE FROM members.events WHERE at < now() - make_interval(days => $1)")
                .bind(s.int("member.event_retention_days") as i32)
                .execute(&pool)
                .await;
            tokio::time::sleep(std::time::Duration::from_secs(600)).await;
        }
    });

    tokio::spawn(requests::background(state.clone()));

    let cfg = state.cfg.clone();
    let api = Router::new()
        .route("/config", get(auth::config))
        .route("/signup", post(auth::signup))
        .route("/verify", post(auth::verify))
        .route("/verify/resend", post(auth::resend))
        .route("/login", post(auth::login))
        .route("/totp/enroll", get(auth::enroll_start).post(auth::enroll_finish))
        .route("/totp", post(auth::verify_totp))
        .route("/logout", post(auth::logout))
        .route("/me", get(auth::me))
        .route("/password", post(auth::change_password))
        .route("/recovery-codes", post(auth::regenerate_codes))
        .route("/requests/config", get(requests::config))
        // 申請附證明圖片（最多 3 張 × 5 MB，base64）
        .route("/requests", post(requests::submit).layer(axum::extract::DefaultBodyLimit::max(22 * 1024 * 1024)))
        .route("/requests/verify", post(requests::verify))
        .route("/bookmarks", get(bookmarks::list))
        .route("/bookmarks/ids", get(bookmarks::ids))
        .route("/bookmarks/{id}", put(bookmarks::add).delete(bookmarks::remove))
        .route("/meme-bookmarks", get(bookmarks::meme_list))
        .route("/meme-bookmarks/ids", get(bookmarks::meme_ids))
        .route("/meme-bookmarks/{id}", put(bookmarks::meme_add).delete(bookmarks::meme_remove))
        .route("/link-bookmarks", get(bookmarks::link_list))
        .route("/link-bookmarks/ids", get(bookmarks::link_ids))
        .route("/link-bookmarks/{id}", put(bookmarks::link_add).delete(bookmarks::link_remove))
        .route("/bookmarks/import", post(bookmarks::import))
        .route("/boards", get(reading::boards))
        .route("/b/{board}", get(reading::board))
        .route("/search", get(reading::search))
        .route("/archive-search", get(reading::archive_search))
        .route("/a/{board}/{pid}", get(reading::article))
        .route("/a/{board}/{pid}/images", get(images::article_images))
        .route("/lp/{id}", get(reading::preview_image))
        .route("/img/{id}", get(images::image))
        .route("/a/{board}/{pid}/img/{id}", get(images::cold_image));
    let app = Router::new()
        .nest("/api/m", api)
        .route("/healthz", get(|| async { Json(serde_json::json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") })) }))
        .layer(middleware::from_fn(move |req, next| csrf_guard(cfg.clone(), req, next)))
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024))
        .with_state(state);
    let addr: SocketAddr = env("LISTEN", Some("0.0.0.0:8083"))?.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(%addr, version = env!("CARGO_PKG_VERSION"), commit = option_env!("GIT_COMMIT").unwrap_or("dev"), "pintt-member-api 啟動");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move {
            let _ = term.recv().await;
        })
        .await?;
    Ok(())
}
