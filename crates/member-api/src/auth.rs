//! 會員帳號：註冊（Turnstile＋Email 驗證）、登入（密碼＋TOTP，或復原碼）、Session、改密碼、重發復原碼。
//!
//! - Email 只在寄驗證信時用到，資料庫只存帶金鑰的雜湊（防同一個 Email 重複註冊）。
//! - 第一次登入必須設定 TOTP，完成後帳號才算啟用（status = active）。
//! - Session token 只存雜湊；每次階段變更都換新 token。

use crate::error::{ApiError, ApiResult};
use crate::{external, password, totp, AppState};
use axum::extract::{FromRequestParts, State};
use axum::http::header::{COOKIE, SET_COOKIE, USER_AGENT};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Duration, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::net::IpAddr;

const PARTIAL_TTL_MIN: i64 = 10;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("系統亂數");
    b
}

fn now_unix() -> u64 {
    Utc::now().timestamp().max(0) as u64
}

pub(crate) fn token_hash(t: &str) -> Vec<u8> {
    Sha256::digest(t.as_bytes()).to_vec()
}

/// 帶金鑰的雜湊（Email、IP）：資料庫外洩也無法反查
pub fn keyed_hash(state: &AppState, label: &str, value: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(&state.hash_key).expect("HMAC");
    m.update(label.as_bytes());
    m.update(b"\0");
    m.update(value.as_bytes());
    m.finalize().into_bytes().to_vec()
}

pub(crate) fn ip_hash(state: &AppState, ip: Option<IpAddr>) -> Option<Vec<u8>> {
    ip.map(|i| keyed_hash(state, "ip", &i.to_string()))
}

fn totp_aad(id: i64) -> Vec<u8> {
    format!("pintt-member-totp:{id}").into_bytes()
}

fn valid_username(u: &str) -> bool {
    (5..=20).contains(&u.len()) && u.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(crate) fn normalize_email(e: &str) -> Option<String> {
    let e = e.trim().to_lowercase();
    let (local, domain) = e.split_once('@')?;
    let ok = e.len() <= 254
        && !local.is_empty()
        && domain.contains('.')
        && !e.chars().any(|c| c.is_whitespace() || c.is_control() || c == '<' || c == '>' || c == ',' || c == ';');
    ok.then_some(e)
}

async fn event(state: &AppState, member: Option<i64>, kind: &str, ip: Option<IpAddr>, detail: Value) -> ApiResult<()> {
    sqlx::query("INSERT INTO members.events (member_id, kind, ip_hash, detail) VALUES ($1, $2, $3, $4)")
        .bind(member)
        .bind(kind)
        .bind(ip_hash(state, ip))
        .bind(sqlx::types::Json(detail))
        .execute(&state.pool)
        .await?;
    Ok(())
}

// ---------- 用戶端 IP、Cookie ----------

pub struct ClientIp(pub Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp
where
    AppState: axum::extract::FromRef<S>,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, s: &S) -> Result<Self, Self::Rejection> {
        let state = <AppState as axum::extract::FromRef<S>>::from_ref(s);
        if state.cfg.trust_proxy {
            if let Some(ip) = parts.headers.get("x-real-ip").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok()) {
                return Ok(ClientIp(Some(ip)));
            }
        }
        Ok(ClientIp(parts.extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip())))
    }
}

fn cookie_token(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let name = &state.cfg.cookie_name;
    headers.get_all(COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name && v.len() <= 100).then(|| v.to_string())
    })
}

fn set_cookie(state: &AppState, token: Option<&str>) -> HeaderValue {
    let secure = if state.cfg.cookie_secure { "; Secure" } else { "" };
    let days = state.live.get().int("member.session_idle_days");
    let v = match token {
        // 從外部連結（例如 Google）點進來也要維持登入，所以用 Lax；改變狀態的請求另有 CSRF 檢查
        Some(t) => format!("{}={t}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}", state.cfg.cookie_name, days * 86400),
        None => format!("{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{secure}", state.cfg.cookie_name),
    };
    HeaderValue::from_str(&v).expect("cookie")
}

fn with_cookie(state: &AppState, token: Option<&str>, body: Value) -> Response {
    let mut r = Json(body).into_response();
    r.headers_mut().append(SET_COOKIE, set_cookie(state, token));
    r
}

// ---------- Session ----------

struct SessionRow {
    token_hash: Vec<u8>,
    member_id: i64,
    username: String,
    stage: String,
    pending_totp_enc: Option<Vec<u8>>,
}

async fn load_session(state: &AppState, headers: &HeaderMap) -> ApiResult<Option<SessionRow>> {
    let Some(token) = cookie_token(state, headers) else { return Ok(None) };
    let th = token_hash(&token);
    let Some(r) = sqlx::query(
        r"SELECT s.member_id, s.stage, s.created_at, s.last_seen_at, s.pending_totp_enc, a.username, a.status
            FROM members.sessions s JOIN members.accounts a ON a.id = s.member_id WHERE s.token_hash = $1",
    )
    .bind(&th)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(None);
    };
    let stage: String = r.get("stage");
    let now = Utc::now();
    let idle = Duration::days(state.live.get().int("member.session_idle_days"));
    let expired = if stage == "full" {
        now - r.get::<DateTime<Utc>, _>("last_seen_at") > idle || now - r.get::<DateTime<Utc>, _>("created_at") > Duration::days(180)
    } else {
        now - r.get::<DateTime<Utc>, _>("created_at") > Duration::minutes(PARTIAL_TTL_MIN)
    };
    if expired || r.get::<String, _>("status") == "blocked" {
        sqlx::query("DELETE FROM members.sessions WHERE token_hash = $1").bind(&th).execute(&state.pool).await?;
        return Ok(None);
    }
    if stage == "full" && now - r.get::<DateTime<Utc>, _>("last_seen_at") > Duration::minutes(5) {
        sqlx::query("UPDATE members.sessions SET last_seen_at = now() WHERE token_hash = $1").bind(&th).execute(&state.pool).await?;
    }
    Ok(Some(SessionRow {
        token_hash: th,
        member_id: r.get("member_id"),
        username: r.get("username"),
        stage,
        pending_totp_enc: r.get("pending_totp_enc"),
    }))
}

async fn new_session(
    state: &AppState,
    old: Option<&[u8]>,
    member: i64,
    stage: &str,
    ip: Option<IpAddr>,
    ua: Option<&str>,
) -> ApiResult<String> {
    let token = data_encoding::BASE64URL_NOPAD.encode(&random_bytes::<32>());
    let mut tx = state.pool.begin().await?;
    if let Some(o) = old {
        sqlx::query("DELETE FROM members.sessions WHERE token_hash = $1").bind(o).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO members.sessions (token_hash, member_id, stage, ip_hash, user_agent) VALUES ($1, $2, $3, $4, $5)")
        .bind(token_hash(&token))
        .bind(member)
        .bind(stage)
        .bind(ip_hash(state, ip))
        .bind(ua.map(|s| s.chars().take(300).collect::<String>()))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(token)
}

/// 已完整登入的會員（給之後的會員功能用）
pub struct Member {
    pub id: i64,
    pub username: String,
    token_hash: Vec<u8>,
}

impl<S: Send + Sync> FromRequestParts<S> for Member
where
    AppState: axum::extract::FromRef<S>,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, s: &S) -> Result<Self, Self::Rejection> {
        let state = <AppState as axum::extract::FromRef<S>>::from_ref(s);
        match load_session(&state, &parts.headers).await? {
            Some(r) if r.stage == "full" => Ok(Member { id: r.member_id, username: r.username, token_hash: r.token_hash }),
            _ => Err(ApiError::Unauthorized("請先登入")),
        }
    }
}

async fn partial(state: &AppState, headers: &HeaderMap, stage: &str) -> ApiResult<SessionRow> {
    match load_session(state, headers).await? {
        Some(r) if r.stage == stage => Ok(r),
        _ => Err(ApiError::LoginStepExpired),
    }
}

// ---------- 註冊與 Email 驗證 ----------

pub async fn config(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let mail = external::mail_ready(&state).await?;
    Ok(Json(json!({
        "signup_enabled": s.bool("member.signup.enabled") && mail,
        "email_ready": mail,
        "turnstile_site_key": s.text("member.turnstile.site_key"),
    })))
}

#[derive(Deserialize)]
pub struct SignupReq {
    username: String,
    password: String,
    email: String,
    turnstile: Option<String>,
    /// 勾選同意服務條款與隱私權政策
    #[serde(default)]
    agree: bool,
}

static SIGNUPS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

async fn issue_email_token(state: &AppState, conn: &mut sqlx::PgConnection, member: i64, email: &str, username: &str) -> ApiResult<()> {
    let token = data_encoding::BASE64URL_NOPAD.encode(&random_bytes::<32>());
    sqlx::query("INSERT INTO members.email_tokens (token_hash, member_id, expires_at) VALUES ($1, $2, now() + interval '24 hours')")
        .bind(token_hash(&token))
        .bind(member)
        .execute(conn)
        .await?;
    let base = state.live.get().text("member.base_url").trim_end_matches('/').to_string();
    let link = format!("{base}/verify?token={token}");
    let text = format!(
        "{username} 你好：\n\n請在 24 小時內點下面的連結，完成 PinTT 的 Email 驗證：\n\n{link}\n\n\
         驗證完成後登入，會請你設定兩步驟驗證（TOTP）。\n\n\
         如果你沒有註冊 PinTT，請忽略這封信。PinTT 不會保存你的 Email 地址。\n"
    );
    external::send_mail(state, "signup_verify", email, "PinTT：請驗證你的 Email", &text).await.map_err(|e| {
        tracing::warn!(error = %e, "寄驗證信失敗");
        ApiError::BadRequest("驗證信寄送失敗，請稍後再試")
    })
}

pub async fn signup(State(state): State<AppState>, ClientIp(ip): ClientIp, Json(req): Json<SignupReq>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    if !s.bool("member.signup.enabled") {
        return Err(ApiError::Forbidden("目前暫停註冊"));
    }
    if !external::mail_ready(&state).await? {
        return Err(ApiError::Forbidden("目前暫停註冊（寄信服務尚未設定）"));
    }
    if !req.agree {
        return Err(ApiError::BadRequest("請先閱讀並勾選同意服務條款與隱私權政策"));
    }
    let ipk = ip.map(crate::limiter::ip_key).unwrap_or_default();
    if !state.limiter.check(&format!("signup:{ipk}"), 5, std::time::Duration::from_secs(3600))
        || !state.limiter.check("signup:*", 200, std::time::Duration::from_secs(3600))
    {
        return Err(ApiError::TooMany);
    }
    if !external::turnstile_ok(&state, req.turnstile.as_deref(), ip).await? {
        return Err(ApiError::BadRequest("機器人驗證沒有通過，請重新整理再試"));
    }
    let username = req.username.trim().to_ascii_lowercase();
    if !valid_username(&username) {
        return Err(ApiError::BadRequest("帳號要 5～20 個字，只能用小寫英文、數字或底線"));
    }
    let Some(email) = normalize_email(&req.email) else { return Err(ApiError::BadRequest("Email 格式不正確")) };
    password::acceptable(&req.password, &username).map_err(ApiError::BadRequest)?;
    let email_hash = keyed_hash(&state, "email", &email);

    // 寄件服務另需連線檢查額度，限制同時進行的註冊數，保留連線給其他請求。
    let _slot = SIGNUPS.try_acquire().map_err(|_| ApiError::TooMany)?;
    sqlx::query("SELECT members.release_expired_signup($1, $2)")
        .bind(&username).bind(&email_hash).execute(&state.pool).await?;

    // 同一個 Email 已註冊：直接告訴使用者（每個 IP 每小時最多試 5 次，又有 Turnstile，不容易拿來大量查詢）
    let taken: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM members.accounts WHERE email_hash = $1)")
        .bind(&email_hash)
        .fetch_one(&state.pool)
        .await?;
    if taken {
        event(&state, None, "signup_dup_email", ip, json!({})).await?;
        return Err(ApiError::Conflict("這個 Email 已經註冊過了，請使用另一個 Email"));
    }
    let hash = password::hash(req.password).await?;
    let mut tx = state.pool.begin().await?;
    let id: Option<i64> = sqlx::query_scalar(
        r"INSERT INTO members.accounts (username, password_hash, email_hash, signup_ip_hash,
              perm_alive_new, perm_alive_old, perm_del_expired, perm_del_self, perm_del_mod, perm_del_unknown, perm_images, perm_board)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
          ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(&username)
    .bind(hash)
    .bind(&email_hash)
    .bind(ip_hash(&state, ip))
    .bind(s.bool("member.default.alive_new"))
    .bind(s.bool("member.default.alive_old"))
    .bind(s.bool("member.default.del_expired"))
    .bind(s.bool("member.default.del_self"))
    .bind(s.bool("member.default.del_mod"))
    .bind(s.bool("member.default.del_unknown"))
    .bind(s.bool("member.default.images"))
    .bind(s.bool("member.default.board"))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else { return Err(ApiError::Conflict("這個帳號已經有人使用")) };
    // 寄送錯誤直接回滾，不需要給會員服務刪除帳號的權限。
    issue_email_token(&state, &mut tx, id, &email, &username).await?;
    tx.commit().await?;
    event(&state, Some(id), "signup", ip, json!({})).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct VerifyReq {
    token: String,
}

pub async fn verify(State(state): State<AppState>, ClientIp(ip): ClientIp, Json(req): Json<VerifyReq>) -> ApiResult<Json<Value>> {
    if req.token.len() > 100 {
        return Err(ApiError::BadRequest("連結無效"));
    }
    let id: Option<i64> = sqlx::query_scalar(
        r"WITH t AS (UPDATE members.email_tokens SET used_at = now()
                      WHERE token_hash = $1 AND used_at IS NULL AND expires_at > now() RETURNING member_id)
          UPDATE members.accounts a SET email_verified_at = coalesce(email_verified_at, now())
            FROM t WHERE a.id = t.member_id RETURNING a.id",
    )
    .bind(token_hash(&req.token))
    .fetch_optional(&state.pool)
    .await?;
    let Some(id) = id else {
        let already_verified: bool = sqlx::query_scalar(
            r"SELECT EXISTS (
                 SELECT 1 FROM members.email_tokens t JOIN members.accounts a ON a.id = t.member_id
                  WHERE t.token_hash = $1 AND t.used_at IS NOT NULL AND a.email_verified_at IS NOT NULL)",
        )
        .bind(token_hash(&req.token)).fetch_one(&state.pool).await?;
        if already_verified {
            return Ok(Json(json!({ "ok": true, "already_verified": true })));
        }
        return Err(ApiError::BadRequest("連結無效或已過期，請重新申請驗證信"));
    };
    event(&state, Some(id), "email_verified", ip, json!({})).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ResendReq {
    username: String,
    email: String,
    turnstile: Option<String>,
}

/// 重寄驗證信：要同時提供帳號與註冊時的 Email（我們沒存 Email，只能比對雜湊）
pub async fn resend(State(state): State<AppState>, ClientIp(ip): ClientIp, Json(req): Json<ResendReq>) -> ApiResult<Json<Value>> {
    let ipk = ip.map(crate::limiter::ip_key).unwrap_or_default();
    if !state.limiter.check(&format!("resend:{ipk}"), 3, std::time::Duration::from_secs(3600)) {
        return Err(ApiError::TooMany);
    }
    if !external::turnstile_ok(&state, req.turnstile.as_deref(), ip).await? {
        return Err(ApiError::BadRequest("機器人驗證沒有通過，請重新整理再試"));
    }
    let username = req.username.trim().to_ascii_lowercase();
    if let Some(email) = normalize_email(&req.email) {
        let id: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM members.accounts WHERE username = $1 AND email_hash = $2 AND email_verified_at IS NULL",
        )
        .bind(&username)
        .bind(keyed_hash(&state, "email", &email))
        .fetch_optional(&state.pool)
        .await?;
        if let Some(id) = id {
            let _slot = SIGNUPS.try_acquire().map_err(|_| ApiError::TooMany)?;
            let mut tx = state.pool.begin().await?;
            issue_email_token(&state, &mut tx, id, &email, &username).await?;
            tx.commit().await?;
        }
    }
    // 不論是否符合都回同樣的結果（不透露帳號與 Email 的對應）
    Ok(Json(json!({ "ok": true })))
}

// ---------- 登入 ----------

#[derive(Deserialize)]
pub struct LoginReq {
    username: String,
    password: String,
}

const BAD_LOGIN: &str = "帳號或密碼錯誤，或帳號暫時鎖定";

pub async fn login(State(state): State<AppState>, ClientIp(ip): ClientIp, headers: HeaderMap, Json(req): Json<LoginReq>) -> ApiResult<Response> {
    let ipk = ip.map(crate::limiter::ip_key).unwrap_or_default();
    if !state.limiter.check(&format!("mlogin:{ipk}"), 10, std::time::Duration::from_secs(60))
        || !state.limiter.check("mlogin:*", 300, std::time::Duration::from_secs(60))
    {
        return Err(ApiError::TooMany);
    }
    let username = req.username.trim().to_ascii_lowercase();
    if username.len() > 20 || req.password.len() > 512 {
        return Err(ApiError::Unauthorized(BAD_LOGIN));
    }
    let row = sqlx::query(
        r"SELECT id, password_hash, totp_enc IS NOT NULL AS has_totp, status, email_verified_at IS NOT NULL AS verified,
                 locked_until IS NOT NULL AND locked_until > now() AS locked
            FROM members.accounts WHERE username = $1",
    )
    .bind(&username)
    .fetch_optional(&state.pool)
    .await?;
    let Some(r) = row else {
        let _ = password::verify(req.password, password::DUMMY_HASH.clone()).await?;
        event(&state, None, "login_failed", ip, json!({ "reason": "no_such_user" })).await?;
        return Err(ApiError::Unauthorized(BAD_LOGIN));
    };
    let id: i64 = r.get("id");
    let ok = password::verify(req.password, r.get("password_hash")).await?;
    if !ok || r.get::<bool, _>("locked") {
        if !ok {
            sqlx::query(
                r"UPDATE members.accounts
                     SET failed_logins = CASE WHEN failed_logins + 1 >= 10 THEN 0 ELSE failed_logins + 1 END,
                         locked_until = CASE WHEN failed_logins + 1 >= 10 THEN now() + interval '30 minutes' ELSE locked_until END
                   WHERE id = $1",
            )
            .bind(id)
            .execute(&state.pool)
            .await?;
        }
        event(&state, Some(id), "login_failed", ip, json!({})).await?;
        return Err(ApiError::Unauthorized(BAD_LOGIN));
    }
    if r.get::<String, _>("status") == "blocked" {
        event(&state, Some(id), "login_blocked", ip, json!({})).await?;
        return Err(ApiError::Forbidden("這個帳號已被停用"));
    }
    if !r.get::<bool, _>("verified") {
        return Err(ApiError::Forbidden("請先到信箱點驗證連結"));
    }
    let stage = if r.get::<bool, _>("has_totp") { "password" } else { "enroll" };
    let old = cookie_token(&state, &headers).map(|t| token_hash(&t));
    let ua = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let token = new_session(&state, old.as_deref(), id, stage, ip, ua).await?;
    Ok(with_cookie(&state, Some(&token), json!({ "next": if stage == "enroll" { "totp_enroll" } else { "totp" } })))
}

pub async fn enroll_start(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let s = partial(&state, &headers, "enroll").await?;
    let secret = random_bytes::<20>();
    let enc = state.totp_cipher.seal_aad(&secret, &totp_aad(s.member_id))?;
    sqlx::query("UPDATE members.sessions SET pending_totp_enc = $2 WHERE token_hash = $1")
        .bind(&s.token_hash)
        .bind(enc)
        .execute(&state.pool)
        .await?;
    Ok(Json(json!({
        "otpauth_uri": totp::otpauth_uri(&secret, &s.username),
        "secret": data_encoding::BASE32_NOPAD.encode(&secret),
    })))
}

#[derive(Deserialize)]
pub struct CodeReq {
    code: Option<String>,
    recovery_code: Option<String>,
}

fn recovery_hash(code: &str) -> Vec<u8> {
    let n: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    Sha256::digest(n.as_bytes()).to_vec()
}

async fn issue_recovery_codes(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, id: i64) -> ApiResult<Vec<String>> {
    sqlx::query("DELETE FROM members.recovery_codes WHERE member_id = $1").bind(id).execute(&mut **tx).await?;
    let mut codes = Vec::new();
    for _ in 0..10 {
        let raw = data_encoding::BASE32_NOPAD.encode(&random_bytes::<10>()).to_ascii_lowercase();
        let code = format!("{}-{}-{}-{}", &raw[0..4], &raw[4..8], &raw[8..12], &raw[12..16]);
        sqlx::query("INSERT INTO members.recovery_codes (member_id, code_hash) VALUES ($1, $2)")
            .bind(id)
            .bind(recovery_hash(&code))
            .execute(&mut **tx)
            .await?;
        codes.push(code);
    }
    Ok(codes)
}

async fn activate_enrollment(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, member_id: i64, token: &[u8], enc: &[u8], step: i64) -> ApiResult<()> {
    let updated = sqlx::query(
        "UPDATE members.accounts SET totp_enc = $2, totp_last_step = $3, status = CASE WHEN status = 'pending' THEN 'active' ELSE status END, last_login_at = now()
         WHERE id = $1 AND totp_enc IS NULL AND status <> 'blocked' AND email_verified_at IS NOT NULL
           AND EXISTS (SELECT 1 FROM members.sessions WHERE member_id = $1 AND stage = 'enroll' AND token_hash = $4 AND pending_totp_enc = $2)",
    )
    .bind(member_id)
    .bind(enc)
    .bind(step)
    .bind(token)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(ApiError::Conflict("驗證器已設定或設定階段已失效，請重新登入"));
    }
    sqlx::query("DELETE FROM members.sessions WHERE member_id = $1 AND stage <> 'full'")
        .bind(member_id).execute(&mut **tx).await?;
    Ok(())
}

pub async fn enroll_finish(State(state): State<AppState>, ClientIp(ip): ClientIp, headers: HeaderMap, Json(req): Json<CodeReq>) -> ApiResult<Response> {
    let s = partial(&state, &headers, "enroll").await?;
    let Some(enc) = s.pending_totp_enc.as_deref() else { return Err(ApiError::BadRequest("請先取得 TOTP 設定")) };
    let secret = state.totp_cipher.open_aad(enc, &totp_aad(s.member_id))?;
    let Some(step) = totp::verify(&secret, req.code.as_deref().unwrap_or(""), now_unix(), 0) else {
        return Err(ApiError::Unauthorized("驗證碼錯誤"));
    };
    let mut tx = state.pool.begin().await?;
    activate_enrollment(&mut tx, s.member_id, &s.token_hash, enc, step as i64).await?;
    let codes = issue_recovery_codes(&mut tx, s.member_id).await?;
    tx.commit().await?;
    event(&state, Some(s.member_id), "totp_enrolled", ip, json!({})).await?;
    let ua = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let token = new_session(&state, Some(&s.token_hash), s.member_id, "full", ip, ua).await?;
    Ok(with_cookie(&state, Some(&token), json!({ "recovery_codes": codes })))
}

async fn check_second_factor(state: &AppState, id: i64, req: &CodeReq) -> ApiResult<Option<&'static str>> {
    if let Some(code) = req.code.as_deref() {
        let r = sqlx::query("SELECT totp_enc, totp_last_step FROM members.accounts WHERE id = $1").bind(id).fetch_one(&state.pool).await?;
        let Some(enc) = r.get::<Option<Vec<u8>>, _>("totp_enc") else { return Ok(None) };
        let secret = state.totp_cipher.open_aad(&enc, &totp_aad(id))?;
        if let Some(step) = totp::verify(&secret, code, now_unix(), r.get("totp_last_step")) {
            let n = sqlx::query("UPDATE members.accounts SET totp_last_step = $2 WHERE id = $1 AND totp_last_step < $2")
                .bind(id)
                .bind(step as i64)
                .execute(&state.pool)
                .await?
                .rows_affected();
            return Ok((n == 1).then_some("totp"));
        }
        return Ok(None);
    }
    if let Some(code) = req.recovery_code.as_deref() {
        let n = sqlx::query("UPDATE members.recovery_codes SET used_at = now() WHERE member_id = $1 AND code_hash = $2 AND used_at IS NULL")
            .bind(id)
            .bind(recovery_hash(code))
            .execute(&state.pool)
            .await?
            .rows_affected();
        return Ok((n == 1).then_some("recovery_code"));
    }
    Ok(None)
}

pub async fn verify_totp(State(state): State<AppState>, ClientIp(ip): ClientIp, headers: HeaderMap, Json(req): Json<CodeReq>) -> ApiResult<Response> {
    let s = partial(&state, &headers, "password").await?;
    if !state.limiter.check(&format!("mtotp:{}", s.member_id), 5, std::time::Duration::from_secs(300)) {
        return Err(ApiError::TooMany);
    }
    let Some(method) = check_second_factor(&state, s.member_id, &req).await? else {
        event(&state, Some(s.member_id), "login_failed", ip, json!({ "stage": "second_factor" })).await?;
        return Err(ApiError::Unauthorized("驗證碼錯誤"));
    };
    sqlx::query("UPDATE members.accounts SET failed_logins = 0, last_login_at = now() WHERE id = $1").bind(s.member_id).execute(&state.pool).await?;
    event(&state, Some(s.member_id), "login", ip, json!({ "method": method })).await?;
    let ua = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let token = new_session(&state, Some(&s.token_hash), s.member_id, "full", ip, ua).await?;
    Ok(with_cookie(&state, Some(&token), json!({ "ok": true })))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(t) = cookie_token(&state, &headers) {
        sqlx::query("DELETE FROM members.sessions WHERE token_hash = $1").bind(token_hash(&t)).execute(&state.pool).await?;
    }
    Ok(with_cookie(&state, None, json!({ "ok": true })))
}

/// 目前登入的會員與權限（前台據此決定能看什麼）
pub async fn me(State(state): State<AppState>, m: Member) -> ApiResult<Json<Value>> {
    let r = sqlx::query(
        r"SELECT username, created_at, perm_alive_new, perm_alive_old, perm_del_expired, perm_del_self, perm_del_mod,
                 perm_del_unknown, perm_images, perm_board,
                 (SELECT count(*) FROM members.recovery_codes c WHERE c.member_id = a.id AND c.used_at IS NULL) AS codes_left
            FROM members.accounts a WHERE id = $1",
    )
    .bind(m.id)
    .fetch_one(&state.pool)
    .await?;
    Ok(Json(json!({
        "username": r.get::<String, _>("username"),
        "created_at": r.get::<DateTime<Utc>, _>("created_at"),
        "recovery_codes_left": r.get::<i64, _>("codes_left"),
        "perms": {
            "alive_new": r.get::<bool, _>("perm_alive_new"), "alive_old": r.get::<bool, _>("perm_alive_old"),
            "del_expired": r.get::<bool, _>("perm_del_expired"), "del_self": r.get::<bool, _>("perm_del_self"),
            "del_mod": r.get::<bool, _>("perm_del_mod"), "del_unknown": r.get::<bool, _>("perm_del_unknown"),
            "images": r.get::<bool, _>("perm_images"), "board": r.get::<bool, _>("perm_board"),
        },
    })))
}

#[derive(Deserialize)]
pub struct PasswordReq {
    current: String,
    new: String,
}

pub async fn change_password(State(state): State<AppState>, ClientIp(ip): ClientIp, m: Member, Json(req): Json<PasswordReq>) -> ApiResult<Json<Value>> {
    password::acceptable(&req.new, &m.username).map_err(ApiError::BadRequest)?;
    let phc: String = sqlx::query_scalar("SELECT password_hash FROM members.accounts WHERE id = $1").bind(m.id).fetch_one(&state.pool).await?;
    if !password::verify(req.current, phc).await? {
        return Err(ApiError::Unauthorized("目前密碼錯誤"));
    }
    let h = password::hash(req.new).await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE members.accounts SET password_hash = $2 WHERE id = $1").bind(m.id).bind(h).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM members.sessions WHERE member_id = $1 AND token_hash <> $2").bind(m.id).bind(&m.token_hash).execute(&mut *tx).await?;
    tx.commit().await?;
    event(&state, Some(m.id), "password_changed", ip, json!({})).await?;
    Ok(Json(json!({ "ok": true })))
}

/// 重發復原碼：要輸入目前的 TOTP
pub async fn regenerate_codes(State(state): State<AppState>, ClientIp(ip): ClientIp, m: Member, Json(req): Json<CodeReq>) -> ApiResult<Json<Value>> {
    let req = CodeReq { code: req.code, recovery_code: None };
    if check_second_factor(&state, m.id, &req).await?.is_none() {
        return Err(ApiError::Unauthorized("驗證碼錯誤"));
    }
    let mut tx = state.pool.begin().await?;
    let codes = issue_recovery_codes(&mut tx, m.id).await?;
    tx.commit().await?;
    event(&state, Some(m.id), "recovery_codes_regenerated", ip, json!({})).await?;
    Ok(Json(json!({ "recovery_codes": codes })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs() {
        assert!(valid_username("abc_123"));
        assert!(!valid_username("abcd"), "少於 5 個字");
        assert!(valid_username("abcde"));
        assert!(!valid_username(&"a".repeat(21)));
        assert!(!valid_username("Ab"));
        assert!(!valid_username("abc-def"));
        assert_eq!(normalize_email(" Foo@Example.COM "), Some("foo@example.com".into()));
        assert!(normalize_email("no-at-sign").is_none());
        assert!(normalize_email("a@b").is_none());
        assert!(normalize_email("a b@c.com").is_none());
        assert!(normalize_email("a@c.com, b@d.com").is_none());
    }
}

#[tokio::test]
async fn only_one_enrollment_can_activate_and_expired_signup_is_reusable() -> anyhow::Result<()> {
    let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
    assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"));
    let pool = sqlx::PgPool::connect(&url).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT 1 FROM meta.test_database").execute(&mut *tx).await?;
    sqlx::query("SET LOCAL ROLE pintt_member").execute(&mut *tx).await?;
    const INSERT: &str = "INSERT INTO members.accounts(username,password_hash,email_hash,created_at,
        perm_alive_new,perm_alive_old,perm_del_expired,perm_del_self,perm_del_mod,perm_del_unknown,perm_images,perm_board)
        VALUES ('signup_test','test',decode('13','hex'),now()-interval '25 hours',true,true,true,false,false,false,true,true) RETURNING id";
    sqlx::query(INSERT).execute(&mut *tx).await?;
    sqlx::query("SELECT members.release_expired_signup('signup_test',decode('13','hex'))").execute(&mut *tx).await?;
    let id: i64 = sqlx::query_scalar(INSERT).fetch_one(&mut *tx).await?;
    sqlx::query("UPDATE members.accounts SET email_verified_at=now() WHERE id=$1").bind(id).execute(&mut *tx).await?;
    for i in [1u8,2] {
        sqlx::query("INSERT INTO members.sessions(token_hash,member_id,stage,pending_totp_enc) VALUES ($1,$2,'enroll',$1)")
            .bind(vec![i]).bind(id).execute(&mut *tx).await?;
    }
    assert!(activate_enrollment(&mut tx,id,&[1],&[1],1).await.is_ok());
    assert!(matches!(activate_enrollment(&mut tx,id,&[2],&[2],2).await,Err(ApiError::Conflict(_))));
    assert_eq!(sqlx::query_scalar::<_, Vec<u8>>("SELECT totp_enc FROM members.accounts WHERE id=$1").bind(id).fetch_one(&mut *tx).await?, vec![1]);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM members.sessions WHERE member_id=$1").bind(id).fetch_one(&mut *tx).await?, 0);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn only_authorized_cold_articles_can_supply_backup_images() -> anyhow::Result<()> {
    let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
    assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"));
    let owner = sqlx::PgPool::connect(&url).await?;
    sqlx::query("SELECT 1 FROM meta.test_database").execute(&owner).await?;
    const BOARD: &str = "TestColdImg";
    const PID: &str = "M.1794260834.A.009";
    let sha = vec![79u8; 32];
    let mut tx = owner.begin().await?;
    sqlx::raw_sql(r#"
        INSERT INTO archive.boards(name) VALUES ('TestColdImg');
        INSERT INTO ops.archive_pending(board,month,ptt_id,entry)
        VALUES ('TestColdImg','2026-11-01','M.1794260834.A.009','{}');
        INSERT INTO ops.archive_cache(kind,board,key,data,bytes)
        VALUES ('article','TestColdImg','M.1794260834.A.009',
            '{"id":424245,"author":"fixture (Example)","state":"public","links":["https://images.example/test-cold.png"]}',111);
    "#).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO archive.images(sha256,mime,width,height,bytes,original_bytes,compressed,storage_key)
                  VALUES ($1,'image/png',1,1,4,4,false,'fixture-cold.png')")
        .bind(&sha).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO archive.image_sources(url,host,status,image_sha256)
                  VALUES ('https://images.example/test-cold.png','images.example','stored',$1)")
        .bind(&sha).execute(&mut *tx).await?;
    let id: i64 = sqlx::query_scalar("INSERT INTO members.accounts(username,password_hash,email_hash,status,
        perm_alive_new,perm_alive_old,perm_del_expired,perm_del_self,perm_del_mod,perm_del_unknown,perm_images,perm_board)
        VALUES ('cold_image_fixture','test',decode('8345','hex'),'active',true,true,true,false,false,false,true,true) RETURNING id")
        .fetch_one(&mut *tx).await?;
    tx.commit().await?;

    let tmp = std::env::temp_dir().join(format!("pintt-cold-image-{}", std::process::id()));
    tokio::fs::create_dir_all(&tmp).await?;
    tokio::fs::write(tmp.join("fixture-cold.png"), [1u8, 2, 3, 4]).await?;
    let pool = sqlx::postgres::PgPoolOptions::new().after_connect(|conn, _| Box::pin(async move {
        sqlx::query("SET ROLE pintt_member").execute(conn).await?;
        Ok(())
    })).connect(&url).await?;
    let cipher = std::sync::Arc::new(pintt_common::crypto::Cipher::from_key(&[77; 32])?);
    let state = crate::AppState {
        live: pintt_common::settings::Live::start(pool.clone()).await?,
        cfg: std::sync::Arc::new(crate::Config {
            cookie_name: "test".into(), cookie_secure: false, trust_proxy: false,
            allowed_origins: vec![], image_dir: tmp.clone(), cache_dir: tmp.clone(),
        }),
        limiter: Default::default(), pool,
        hash_key: Default::default(), totp_cipher: cipher.clone(), secrets_cipher: cipher.clone(),
        request_cipher: cipher, http: reqwest::Client::new(),
    };
    let member = || Member { id, username: "cold_image_fixture".into(), token_hash: vec![] };
    let get = || crate::images::cold_image(State(state.clone()), member(),
        axum::extract::Path((BOARD.into(), PID.into(), hex::encode(&sha))));
    let result = get().await.unwrap();
    assert_eq!(result.status(), axum::http::StatusCode::OK);
    assert_eq!(axum::body::to_bytes(result.into_body(), 16).await?.as_ref(), &[1, 2, 3, 4]);
    assert!(matches!(crate::images::image(State(state.clone()), member(), axum::extract::Path(hex::encode(&sha))).await, Err(ApiError::NotFound)));
    sqlx::query("UPDATE members.accounts SET perm_board=false WHERE id=$1").bind(id).execute(&owner).await?;
    assert!(matches!(get().await, Err(ApiError::NotFound)));
    sqlx::query("UPDATE members.accounts SET perm_board=true WHERE id=$1").bind(id).execute(&owner).await?;
    sqlx::query("INSERT INTO archive.hidden_evicted VALUES (424245)").execute(&owner).await?;
    assert!(matches!(get().await, Err(ApiError::NotFound)));
    sqlx::query("DELETE FROM archive.hidden_evicted WHERE article_id=424245").execute(&owner).await?;
    sqlx::query("INSERT INTO ops.archive_gone(board,ptt_id) VALUES($1,$2)").bind(BOARD).bind(PID).execute(&owner).await?;
    assert!(matches!(get().await, Err(ApiError::NotFound)));
    sqlx::raw_sql("
        DELETE FROM ops.archive_gone WHERE board='TestColdImg';
        DELETE FROM ops.archive_cache WHERE board='TestColdImg';
        DELETE FROM ops.archive_pending WHERE board='TestColdImg';
        DELETE FROM archive.boards WHERE name='TestColdImg';
        DELETE FROM members.accounts WHERE username='cold_image_fixture';
        DELETE FROM archive.image_sources WHERE host='images.example';
    ").execute(&owner).await?;
    sqlx::query("DELETE FROM archive.images WHERE sha256=$1").bind(&sha).execute(&owner).await?;
    tokio::fs::remove_file(tmp.join("fixture-cold.png")).await?;
    tokio::fs::remove_dir(tmp).await?;
    Ok(())
}
