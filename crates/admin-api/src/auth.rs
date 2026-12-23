//! 登入、TOTP、Session。
//!
//! 流程：帳密 →（第一次）設定 TOTP → 輸入 TOTP 或復原碼 → 完整登入。
//! 每次權限提升都換新的 Session token（防 session fixation）。
//! Cookie：`__Host-` 前綴、HttpOnly、Secure、SameSite=Strict、Path=/。

use pintt_common::notify::enqueue;
use crate::audit;
use crate::error::{ApiError, ApiResult};
use crate::password;
use crate::totp;
use crate::AppState;
use axum::extract::{FromRef, FromRequestParts, State};
use axum::http::header::{COOKIE, SET_COOKIE, USER_AGENT};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::net::IpAddr;

/// 帳密通過、還沒過 TOTP 的暫時 Session 有效時間（資安底線，不做成設定）
const PARTIAL_TTL: Duration = Duration::minutes(10);

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Observer = 0,
    Reviewer = 1,
    Super = 2,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "super" => Some(Role::Super),
            "reviewer" => Some(Role::Reviewer),
            "observer" => Some(Role::Observer),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Super => "super",
            Role::Reviewer => "reviewer",
            Role::Observer => "observer",
        }
    }
}

// ---------- 工具 ----------

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("系統亂數不可用");
    b
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub fn totp_aad(user_id: i32) -> Vec<u8> {
    format!("pintt-admin-totp:{user_id}").into_bytes()
}

fn now_unix() -> u64 {
    Utc::now().timestamp().max(0) as u64
}

fn cookie_token(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let prefix = format!("{}=", state.cfg.cookie_name);
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .map(str::trim)
        .find_map(|c| c.strip_prefix(&prefix))
        .filter(|t| t.len() == 43 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .map(str::to_string)
}

fn set_cookie(state: &AppState, token: Option<&str>) -> HeaderValue {
    let secure = if state.cfg.cookie_secure { "; Secure" } else { "" };
    let v = match token {
        // cookie 保留到「登入最長時間」，關掉瀏覽器不會登出（伺服器端仍會檢查閒置與最長時間）
        Some(t) => format!(
            "{}={t}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{secure}",
            state.cfg.cookie_name,
            state.live.get().int("auth.session_absolute_hours") * 3600
        ),
        None => format!("{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{secure}", state.cfg.cookie_name),
    };
    HeaderValue::from_str(&v).expect("cookie 只含 ASCII")
}

pub fn client_ip(state: &AppState, parts_headers: &HeaderMap, peer: Option<IpAddr>) -> Option<IpAddr> {
    if state.cfg.trust_proxy {
        if let Some(ip) = parts_headers.get("x-real-ip").and_then(|v| v.to_str().ok()).and_then(|s| s.parse().ok()) {
            return Some(ip);
        }
    }
    peer
}

/// 從請求取得用戶端 IP（給登入流程與稽核用）
pub struct ClientIp(pub Option<IpAddr>);

impl<S> FromRequestParts<S> for ClientIp
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, s: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(s);
        let peer = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|c| c.0.ip());
        Ok(ClientIp(client_ip(&state, &parts.headers, peer)))
    }
}

// ---------- Session ----------

struct SessionRow {
    token_hash: Vec<u8>,
    user_id: i32,
    username: String,
    display_name: Option<String>,
    role: Role,
    stage: String,
    must_change_pw: bool,
    reauth_at: Option<DateTime<Utc>>,
    pending_totp_enc: Option<Vec<u8>>,
}

async fn load_session(state: &AppState, headers: &HeaderMap) -> ApiResult<Option<SessionRow>> {
    let Some(token) = cookie_token(state, headers) else { return Ok(None) };
    let th = token_hash(&token);
    let row = sqlx::query(
        r"SELECT s.token_hash, s.user_id, s.stage, s.created_at, s.last_seen_at, s.reauth_at, s.pending_totp_enc,
                 u.username, u.display_name, u.role::text AS role, u.disabled, u.must_change_pw
            FROM admin.sessions s JOIN admin.users u ON u.id = s.user_id
           WHERE s.token_hash = $1",
    )
    .bind(&th)
    .fetch_optional(&state.pool)
    .await?;
    let Some(r) = row else { return Ok(None) };
    let now = Utc::now();
    let s = state.live.get();
    let idle = Duration::minutes(s.int("auth.session_idle_minutes"));
    let absolute = Duration::hours(s.int("auth.session_absolute_hours"));
    let stage: String = r.get("stage");
    let created: DateTime<Utc> = r.get("created_at");
    let last: DateTime<Utc> = r.get("last_seen_at");
    let expired = if stage == "full" {
        now - last > idle || now - created > absolute
    } else {
        now - created > PARTIAL_TTL
    };
    if expired || r.get::<bool, _>("disabled") {
        sqlx::query("DELETE FROM admin.sessions WHERE token_hash = $1").bind(&th).execute(&state.pool).await?;
        return Ok(None);
    }
    if stage == "full" {
        sqlx::query("UPDATE admin.sessions SET last_seen_at = now() WHERE token_hash = $1")
            .bind(&th)
            .execute(&state.pool)
            .await?;
    }
    Ok(Some(SessionRow {
        token_hash: th,
        user_id: r.get("user_id"),
        username: r.get("username"),
        display_name: r.get("display_name"),
        role: Role::parse(r.get::<String, _>("role").as_str()).ok_or_else(|| anyhow::anyhow!("未知角色"))?,
        stage,
        must_change_pw: r.get("must_change_pw"),
        reauth_at: r.get("reauth_at"),
        pending_totp_enc: r.get("pending_totp_enc"),
    }))
}

/// 建立新 Session（並刪掉舊的），回傳 token。
async fn new_session(
    state: &AppState,
    old: Option<&[u8]>,
    user_id: i32,
    stage: &str,
    ip: Option<IpAddr>,
    ua: Option<&str>,
) -> ApiResult<String> {
    let token = data_encoding::BASE64URL_NOPAD.encode(&random_bytes::<32>());
    let mut tx = state.pool.begin().await?;
    if let Some(old) = old {
        sqlx::query("DELETE FROM admin.sessions WHERE token_hash = $1").bind(old).execute(&mut *tx).await?;
    }
    sqlx::query(
        "INSERT INTO admin.sessions (token_hash, user_id, stage, ip, user_agent) VALUES ($1, $2, $3, $4::inet, $5)",
    )
    .bind(token_hash(&token))
    .bind(user_id)
    .bind(stage)
    .bind(ip.map(|i| i.to_string()))
    .bind(ua.map(|s| s.chars().take(300).collect::<String>()))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(token)
}

/// 已完整登入（通過 TOTP），但可能還沒改掉初始密碼。
pub struct FullSession {
    pub id: i32,
    pub username: String,
    pub display_name: Option<String>,
    pub role: Role,
    pub must_change_pw: bool,
    reauth_at: Option<DateTime<Utc>>,
    reauth_ttl: Duration,
    pub(crate) token_hash: Vec<u8>,
    pub ip: Option<IpAddr>,
}

/// 已完整登入且已改過初始密碼：一般後台操作都用這個。
pub struct Admin(pub FullSession);

impl std::ops::Deref for Admin {
    type Target = FullSession;
    fn deref(&self) -> &FullSession {
        &self.0
    }
}

impl FullSession {
    pub fn require(&self, role: Role) -> ApiResult<()> {
        if self.role >= role {
            Ok(())
        } else {
            Err(ApiError::Forbidden("權限不足"))
        }
    }
    /// 敏感操作：5 分鐘內要重新輸入過 TOTP
    pub fn require_reauth(&self) -> ApiResult<()> {
        match self.reauth_at {
            Some(t) if Utc::now() - t <= self.reauth_ttl => Ok(()),
            _ => Err(ApiError::Forbidden("reauth_required")),
        }
    }
    pub fn actor(&self) -> audit::Actor<'_> {
        audit::Actor { id: self.id, name: &self.username, ip: self.ip }
    }
}

impl<S> FromRequestParts<S> for FullSession
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, s: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(s);
        let ip = ClientIp::from_request_parts(parts, s).await?.0;
        match load_session(&state, &parts.headers).await? {
            Some(r) if r.stage == "full" => Ok(FullSession {
                id: r.user_id,
                username: r.username,
                display_name: r.display_name,
                role: r.role,
                must_change_pw: r.must_change_pw,
                reauth_at: r.reauth_at,
                reauth_ttl: Duration::minutes(state.live.get().int("auth.reauth_minutes")),
                token_hash: r.token_hash,
                ip,
            }),
            _ => Err(ApiError::Unauthorized("請先登入")),
        }
    }
}

impl<S> FromRequestParts<S> for Admin
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, s: &S) -> Result<Self, Self::Rejection> {
        let f = FullSession::from_request_parts(parts, s).await?;
        if f.must_change_pw {
            return Err(ApiError::Forbidden("must_change_password"));
        }
        Ok(Admin(f))
    }
}

// ---------- 帳密登入 ----------

#[derive(Deserialize)]
pub struct LoginReq {
    username: String,
    password: String,
}

fn with_cookie(state: &AppState, token: Option<&str>, body: serde_json::Value) -> Response {
    let mut res = Json(body).into_response();
    res.headers_mut().append(SET_COOKIE, set_cookie(state, token));
    res
}

const BAD_LOGIN: &str = "帳號或密碼錯誤，或帳號暫時鎖定";

async fn record_failure(state: &AppState, user_id: i32) -> ApiResult<()> {
    let s = state.live.get();
    // 這次失敗觸發鎖定時，failed_logins 會歸零、locked_until 設在未來
    let locked: Option<String> = sqlx::query_scalar(
        r"UPDATE admin.users
             SET failed_logins = CASE WHEN failed_logins + 1 >= $2 THEN 0 ELSE failed_logins + 1 END,
                 locked_until  = CASE WHEN failed_logins + 1 >= $2 THEN now() + make_interval(mins => $3)
                                      ELSE locked_until END
           WHERE id = $1
       RETURNING CASE WHEN failed_logins = 0 AND locked_until > now() THEN username END",
    )
    .bind(user_id)
    .bind(s.int("auth.max_failed_logins") as i16)
    .bind(s.int("auth.lock_minutes") as i32)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    if let Some(user) = locked {
        if s.bool("notify.event.lockout") {
            enqueue(&state.pool, "event", "event.lockout", &format!("🔒 帳號 {user} 已鎖定"),
                &format!("連續登入失敗 {} 次，鎖定 {} 分鐘", s.int("auth.max_failed_logins"), s.int("auth.lock_minutes")),
                4, &["lock"]).await?;
        }
    }
    Ok(())
}

/// 登入成功通知（可在網站設定關閉）
async fn notify_login(state: &AppState, user: &str, ip: Option<IpAddr>, method: &str) -> ApiResult<()> {
    if state.live.get().bool("notify.event.admin_login") {
        let ip = ip.map(|i| i.to_string()).unwrap_or_else(|| "未知".into());
        enqueue(&state.pool, "event", "event.admin_login", &format!("👤 {user} 登入後台"),
            &format!("來源 IP：{ip}\n方式：{method}"), 2, &["bust_in_silhouette"]).await?;
    }
    Ok(())
}

pub async fn login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> ApiResult<Response> {
    let ipkey = ip.map(crate::limiter::ip_key).unwrap_or_default();
    if !state.limiter.check(&format!("login:{ipkey}"), 10, std::time::Duration::from_secs(60))
        || !state.limiter.check("login:*", 60, std::time::Duration::from_secs(60))
    {
        return Err(ApiError::TooMany);
    }
    let username = req.username.trim().to_ascii_lowercase();
    if username.len() > 32 || req.password.len() > 512 {
        return Err(ApiError::Unauthorized(BAD_LOGIN));
    }
    let row = sqlx::query(
        r"SELECT id, password_hash, totp_enc IS NOT NULL AS has_totp, disabled,
                 locked_until IS NOT NULL AND locked_until > now() AS locked
            FROM admin.users WHERE username = $1",
    )
    .bind(&username)
    .fetch_optional(&state.pool)
    .await?;
    let Some(r) = row else {
        let _ = password::verify(req.password, password::DUMMY_HASH.clone()).await?;
        audit::log_anon(&state.pool, "login_failed", json!({ "username": username, "reason": "no_such_user" }), ip).await?;
        return Err(ApiError::Unauthorized(BAD_LOGIN));
    };
    let id: i32 = r.get("id");
    let ok = password::verify(req.password, r.get("password_hash")).await?;
    if r.get::<bool, _>("locked") || r.get::<bool, _>("disabled") || !ok {
        if !ok {
            record_failure(&state, id).await?;
        }
        audit::log_anon(&state.pool, "login_failed", json!({ "username": username }), ip).await?;
        return Err(ApiError::Unauthorized(BAD_LOGIN));
    }
    let stage = if r.get::<bool, _>("has_totp") { "password" } else { "enroll" };
    let old = cookie_token(&state, &headers).map(|t| token_hash(&t));
    let ua = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let token = new_session(&state, old.as_deref(), id, stage, ip, ua).await?;
    let next = if stage == "enroll" { "totp_enroll" } else { "totp" };
    Ok(with_cookie(&state, Some(&token), json!({ "next": next })))
}

// ---------- TOTP 設定（第一次登入） ----------

async fn partial(state: &AppState, headers: &HeaderMap, stage: &str) -> ApiResult<SessionRow> {
    match load_session(state, headers).await? {
        Some(r) if r.stage == stage => Ok(r),
        _ => Err(ApiError::Unauthorized("請重新登入")),
    }
}

pub async fn enroll_start(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    let s = partial(&state, &headers, "enroll").await?;
    let secret = random_bytes::<20>();
    let enc = state.totp_cipher.seal_aad(&secret, &totp_aad(s.user_id))?;
    sqlx::query("UPDATE admin.sessions SET pending_totp_enc = $2 WHERE token_hash = $1")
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

fn normalize_recovery(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

fn recovery_hash(code: &str) -> Vec<u8> {
    Sha256::digest(normalize_recovery(code).as_bytes()).to_vec()
}

/// 10 組復原碼，格式 xxxx-xxxx-xxxx-xxxx（80 bits）
pub(crate) async fn issue_recovery_codes(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, user_id: i32) -> ApiResult<Vec<String>> {
    sqlx::query("DELETE FROM admin.recovery_codes WHERE user_id = $1").bind(user_id).execute(&mut **tx).await?;
    let mut codes = Vec::new();
    for _ in 0..10 {
        let raw = data_encoding::BASE32_NOPAD.encode(&random_bytes::<10>()).to_ascii_lowercase();
        let code = format!("{}-{}-{}-{}", &raw[0..4], &raw[4..8], &raw[8..12], &raw[12..16]);
        sqlx::query("INSERT INTO admin.recovery_codes (user_id, code_hash) VALUES ($1, $2)")
            .bind(user_id)
            .bind(recovery_hash(&code))
            .execute(&mut **tx)
            .await?;
        codes.push(code);
    }
    Ok(codes)
}

pub async fn enroll_finish(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<CodeReq>,
) -> ApiResult<Response> {
    let s = partial(&state, &headers, "enroll").await?;
    let Some(enc) = s.pending_totp_enc.as_deref() else { return Err(ApiError::BadRequest("請先取得 TOTP 設定")) };
    let secret = state.totp_cipher.open_aad(enc, &totp_aad(s.user_id))?;
    let Some(step) = totp::verify(&secret, req.code.as_deref().unwrap_or(""), now_unix(), 0) else {
        return Err(ApiError::Unauthorized("驗證碼錯誤"));
    };
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE admin.users SET totp_enc = $2, totp_last_step = $3, last_login_at = now() WHERE id = $1")
        .bind(s.user_id)
        .bind(enc)
        .bind(step as i64)
        .execute(&mut *tx)
        .await?;
    let codes = issue_recovery_codes(&mut tx, s.user_id).await?;
    tx.commit().await?;
    let actor = audit::Actor { id: s.user_id, name: &s.username, ip };
    audit::log(&state.pool, &actor, "totp_enrolled", None, None, json!({})).await?;
    audit::log(&state.pool, &actor, "login", None, None, json!({ "method": "totp_enroll" })).await?;
    notify_login(&state, &s.username, ip, "首次設定 TOTP").await?;
    let ua = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let token = new_session(&state, Some(&s.token_hash), s.user_id, "full", ip, ua).await?;
    Ok(with_cookie(&state, Some(&token), json!({ "recovery_codes": codes })))
}

// ---------- TOTP 驗證（之後的每次登入） ----------

/// 驗 TOTP 或復原碼。成功回傳使用的方法。
async fn check_second_factor(state: &AppState, user_id: i32, req: &CodeReq) -> ApiResult<Option<&'static str>> {
    if let Some(code) = req.code.as_deref() {
        let r = sqlx::query("SELECT totp_enc, totp_last_step FROM admin.users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&state.pool)
            .await?;
        let Some(enc) = r.get::<Option<Vec<u8>>, _>("totp_enc") else { return Ok(None) };
        let secret = state.totp_cipher.open_aad(&enc, &totp_aad(user_id))?;
        if let Some(step) = totp::verify(&secret, code, now_unix(), r.get("totp_last_step")) {
            // 條件式更新：兩個請求同時用同一組碼，只有一個會成功
            let n = sqlx::query("UPDATE admin.users SET totp_last_step = $2 WHERE id = $1 AND totp_last_step < $2")
                .bind(user_id)
                .bind(step as i64)
                .execute(&state.pool)
                .await?
                .rows_affected();
            return Ok((n == 1).then_some("totp"));
        }
        return Ok(None);
    }
    if let Some(code) = req.recovery_code.as_deref() {
        let n = sqlx::query(
            "UPDATE admin.recovery_codes SET used_at = now() WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL",
        )
        .bind(user_id)
        .bind(recovery_hash(code))
        .execute(&state.pool)
        .await?
        .rows_affected();
        return Ok((n == 1).then_some("recovery_code"));
    }
    Ok(None)
}

pub async fn verify_totp(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<CodeReq>,
) -> ApiResult<Response> {
    let s = partial(&state, &headers, "password").await?;
    if !state.limiter.check(&format!("totp:{}", s.user_id), 5, std::time::Duration::from_secs(300)) {
        return Err(ApiError::TooMany);
    }
    let actor = audit::Actor { id: s.user_id, name: &s.username, ip };
    let Some(method) = check_second_factor(&state, s.user_id, &req).await? else {
        record_failure(&state, s.user_id).await?;
        audit::log(&state.pool, &actor, "login_failed", None, None, json!({ "stage": "second_factor" })).await?;
        return Err(ApiError::Unauthorized("驗證碼錯誤"));
    };
    sqlx::query("UPDATE admin.users SET failed_logins = 0, last_login_at = now() WHERE id = $1")
        .bind(s.user_id)
        .execute(&state.pool)
        .await?;
    audit::log(&state.pool, &actor, "login", None, None, json!({ "method": method })).await?;
    notify_login(&state, &s.username, ip, if method == "recovery_code" { "復原碼" } else { "TOTP" }).await?;
    let ua = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let token = new_session(&state, Some(&s.token_hash), s.user_id, "full", ip, ua).await?;
    Ok(with_cookie(&state, Some(&token), json!({ "ok": true })))
}

// ---------- 已登入 ----------

pub async fn reauth(State(state): State<AppState>, me: FullSession, Json(req): Json<CodeReq>) -> ApiResult<Json<serde_json::Value>> {
    if !state.limiter.check(&format!("reauth:{}", me.id), 5, std::time::Duration::from_secs(300)) {
        return Err(ApiError::TooMany);
    }
    // 重新驗證只接受 TOTP，不接受復原碼
    let req = CodeReq { code: req.code, recovery_code: None };
    if check_second_factor(&state, me.id, &req).await?.is_none() {
        audit::log(&state.pool, &me.actor(), "reauth_failed", None, None, json!({})).await?;
        return Err(ApiError::Unauthorized("驗證碼錯誤"));
    }
    sqlx::query("UPDATE admin.sessions SET reauth_at = now() WHERE token_hash = $1")
        .bind(&me.token_hash)
        .execute(&state.pool)
        .await?;
    audit::log(&state.pool, &me.actor(), "reauth", None, None, json!({})).await?;
    Ok(Json(json!({ "ok": true, "valid_seconds": me.reauth_ttl.num_seconds() })))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap, ClientIp(ip): ClientIp) -> ApiResult<Response> {
    if let Some(s) = load_session(&state, &headers).await? {
        sqlx::query("DELETE FROM admin.sessions WHERE token_hash = $1").bind(&s.token_hash).execute(&state.pool).await?;
        let actor = audit::Actor { id: s.user_id, name: &s.username, ip };
        audit::log(&state.pool, &actor, "logout", None, None, json!({})).await?;
    }
    Ok(with_cookie(&state, None, json!({ "ok": true })))
}

pub async fn me(me: FullSession) -> Json<serde_json::Value> {
    Json(json!({
        "id": me.id,
        "username": me.username,
        "display_name": me.display_name,
        "role": me.role,
        "must_change_password": me.must_change_pw,
        "reauth_valid": me.require_reauth().is_ok(),
    }))
}

#[derive(Deserialize)]
pub struct ChangePwReq {
    current: String,
    new: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    me: FullSession,
    Json(req): Json<ChangePwReq>,
) -> ApiResult<Json<serde_json::Value>> {
    password::acceptable(&req.new, &me.username).map_err(ApiError::BadRequest)?;
    let phc: String = sqlx::query_scalar("SELECT password_hash FROM admin.users WHERE id = $1")
        .bind(me.id)
        .fetch_one(&state.pool)
        .await?;
    if !password::verify(req.current, phc).await? {
        audit::log(&state.pool, &me.actor(), "password_change_failed", None, None, json!({})).await?;
        return Err(ApiError::Unauthorized("目前密碼錯誤"));
    }
    let h = password::hash(req.new).await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE admin.users SET password_hash = $2, must_change_pw = false WHERE id = $1")
        .bind(me.id)
        .bind(h)
        .execute(&mut *tx)
        .await?;
    // 其他裝置的登入全部失效
    sqlx::query("DELETE FROM admin.sessions WHERE user_id = $1 AND token_hash <> $2")
        .bind(me.id)
        .bind(&me.token_hash)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    audit::log(&state.pool, &me.actor(), "password_changed", None, None, json!({})).await?;
    Ok(Json(json!({ "ok": true })))
}
