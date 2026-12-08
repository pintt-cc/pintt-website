//! 外部服務：Cloudflare Turnstile（擋機器人註冊）、Resend（寄驗證信）。
//! 金鑰加密存在資料庫（config.secrets，Row-Level Security 只讓會員服務讀到 resend.*／turnstile.*）。

use crate::AppState;
use anyhow::{bail, Context, Result};
use chrono::Utc;
use pintt_common::notify::secret_aad;
use serde_json::json;
use sqlx::Row;

async fn secret(state: &AppState, key: &str) -> Result<Option<String>> {
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT value_enc FROM config.secrets WHERE key = $1")
        .bind(key)
        .fetch_optional(&state.pool)
        .await?;
    match enc {
        Some(e) => Ok(Some(String::from_utf8(state.secrets_cipher.open_aad(&e, &secret_aad(key))?)?)),
        None => Ok(None),
    }
}

/// Turnstile 驗證。site key 沒設定時不檢查（只適合內網測試）。
pub async fn turnstile_ok(state: &AppState, token: Option<&str>, ip: Option<std::net::IpAddr>) -> Result<bool> {
    if state.live.get().text("member.turnstile.site_key").trim().is_empty() {
        return Ok(true);
    }
    let Some(token) = token.filter(|t| !t.is_empty() && t.len() <= 2048) else { return Ok(false) };
    let Some(sk) = secret(state, "turnstile.secret_key").await? else { bail!("Turnstile secret key 尚未設定") };
    let mut form = vec![("secret", sk), ("response", token.to_string())];
    if let Some(ip) = ip {
        form.push(("remoteip", ip.to_string()));
    }
    let res: serde_json::Value = state
        .http
        .post("https://challenges.cloudflare.com/turnstile/v0/siteverify")
        .form(&form)
        .send()
        .await
        .context("連不到 Turnstile")?
        .json()
        .await?;
    Ok(res["success"].as_bool() == Some(true))
}

/// 寄信服務是否可用：Resend 金鑰已設定（測試時寫檔也算），而且今天／這個月的額度還沒用完。
/// 不可用時：暫停註冊、線上申請不能選「立即處理」（兩者都要寄驗證信）。
pub async fn mail_ready(state: &AppState) -> Result<bool> {
    let has_key = std::env::var("MAIL_OUTBOX").is_ok()
        || sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM config.secrets WHERE key = 'resend.api_key')")
            .fetch_one(&state.pool)
            .await?;
    Ok(has_key && quota_left(state).await?)
}

/// 額度：今天與本月已寄出的封數都低於上限。和 Resend 一樣以 UTC 日曆日、日曆月計
/// （每天台灣時間早上 8 點重置），不是最近 24 小時。
async fn quota_left(state: &AppState) -> Result<bool> {
    let s = state.live.get();
    let (day, month) = (s.int("member.email.daily_limit"), s.int("member.email.monthly_limit"));
    let r = sqlx::query(
        "SELECT count(*) FILTER (WHERE sent_at >= date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') AS d,
                count(*) FILTER (WHERE sent_at >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') AS m
           FROM members.mail_sent WHERE sent_at > now() - interval '32 days'",
    )
    .fetch_one(&state.pool)
    .await?;
    let (d, m): (i64, i64) = (r.get("d"), r.get("m"));
    Ok((day == 0 || d < day) && (month == 0 || m < month))
}

/// 用 Resend 寄信（只用來寄 Email 驗證信；收件地址不存檔）
pub async fn send_mail(state: &AppState, kind: &str, to: &str, subject: &str, text: &str) -> Result<()> {
    if !quota_left(state).await? {
        bail!("今天或本月的寄信額度已用完");
    }
    send_inner(state, to, subject, text).await?;
    sqlx::query("INSERT INTO members.mail_sent (kind) VALUES ($1)").bind(kind).execute(&state.pool).await?;
    // 只留 40 天
    sqlx::query("DELETE FROM members.mail_sent WHERE sent_at < now() - interval '40 days'").execute(&state.pool).await?;
    Ok(())
}

async fn send_inner(state: &AppState, to: &str, subject: &str, text: &str) -> Result<()> {
    // 測試用：設定 MAIL_OUTBOX 時把信寫成檔案，不真的寄出
    if let Ok(dir) = std::env::var("MAIL_OUTBOX") {
        let name = format!("{dir}/{}.txt", Utc::now().timestamp_nanos_opt().unwrap_or_default());
        std::fs::write(name, format!("To: {to}\nSubject: {subject}\n\n{text}"))?;
        return Ok(());
    }
    let Some(key) = secret(state, "resend.api_key").await? else { bail!("寄信服務（Resend）尚未設定") };
    let s = state.live.get();
    let from = s.text("member.email.from").to_string();
    let reply_to = s.text("member.email.reply_to").trim().to_string();
    let res = state
        .http
        .post("https://api.resend.com/emails")
        .bearer_auth(key)
        .json(&if reply_to.is_empty() {
            json!({ "from": from, "to": [to], "subject": subject, "text": text })
        } else {
            json!({ "from": from, "to": [to], "reply_to": reply_to, "subject": subject, "text": text })
        })
        .send()
        .await
        .context("連不到 Resend")?;
    if !res.status().is_success() {
        let st = res.status();
        let body: String = res.text().await.unwrap_or_default().chars().take(200).collect();
        bail!("Resend 回應 {st}：{body}");
    }
    Ok(())
}

/// 後台「維運」頁顯示用：哪些金鑰已設定（不回傳內容）
#[allow(dead_code)]
pub async fn configured(state: &AppState) -> Result<Vec<String>> {
    Ok(sqlx::query("SELECT key FROM config.secrets")
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|r| r.get("key"))
        .collect())
}
