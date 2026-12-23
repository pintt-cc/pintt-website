//! 線上申請：刪除文章、遮蔽某篇文章裡某個 ID 的推文、遮蔽某個 ID 全站的文章與推文。
//!
//! - 立即處理（instant）：必須驗證 Email；點驗證連結後立刻從公開站隱藏／遮蔽（可由後台還原），案件留給管理員確認。
//! - 審核處理（review）：Email 可不填、不驗證；管理員審核通過才生效，有填 Email 的寄通過通知。
//! - 必須選擇原因類別，並附上 1～3 張證明圖片：重新編碼（去除 EXIF、GPS 等中繼資料）後以 secrets_key 加密存放，
//!   後台可檢視；結案一段時間後由背景工作刪除。
//! - Email 原文加密存放，只在寄驗證信／通知信時解開，用完清除；次數限制用帶金鑰的雜湊。
//! - 真正改動 archive 的是資料庫函式 requests.apply（SECURITY DEFINER），本服務沒有 archive 的寫入權限。

use crate::auth::{ip_hash, keyed_hash, normalize_email, random_bytes, token_hash, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::{external, AppState};
use axum::extract::State;
use axum::Json;
use pintt_common::notify::enqueue;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::time::Duration;

pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "article" => "刪除文章",
        "pushes" => "遮蔽文章中的推文",
        _ => "遮蔽全站文章與推文",
    }
}

pub const REASONS: &[&str] = &["privacy", "defamation", "harassment", "copyright", "self", "other"];
const MAX_PROOFS: usize = 3;
const MAX_PROOF_BYTES: usize = 5 * 1024 * 1024;
const MAX_PROOF_SIDE: u32 = 4000;

pub fn proof_aad(case: i64, n: usize) -> Vec<u8> {
    format!("pintt-request-proof:{case}:{n}").into_bytes()
}

pub struct Proof {
    pub data: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

/// 證明圖片：只接受 PNG／JPEG／WebP／GIF（取第一格），限制解碼尺寸與記憶體，
/// 重新編碼成 PNG（JPEG 來源則仍是 JPEG），原檔的中繼資料一律不保留。
pub fn process_proof(raw: &[u8]) -> Result<Proof, &'static str> {
    use image::{codecs::jpeg::JpegEncoder, codecs::png::PngEncoder, DynamicImage, ImageFormat, ImageReader, Limits};
    if raw.len() > MAX_PROOF_BYTES {
        return Err("每張證明圖片最大 5 MB");
    }
    let fmt = image::guess_format(raw).map_err(|_| "證明圖片只接受 PNG、JPEG、WebP 或 GIF")?;
    if !matches!(fmt, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif) {
        return Err("證明圖片只接受 PNG、JPEG、WebP 或 GIF");
    }
    let mut reader = ImageReader::with_format(std::io::Cursor::new(raw), fmt);
    let mut lim = Limits::default();
    lim.max_image_width = Some(12_000);
    lim.max_image_height = Some(12_000);
    lim.max_alloc = Some(384 * 1024 * 1024);
    reader.limits(lim);
    let mut img = reader.decode().map_err(|_| "證明圖片無法讀取，請換一張")?;
    if img.width() < 16 || img.height() < 16 {
        return Err("證明圖片太小");
    }
    if img.width() > MAX_PROOF_SIDE || img.height() > MAX_PROOF_SIDE {
        img = img.resize(MAX_PROOF_SIDE, MAX_PROOF_SIDE, image::imageops::FilterType::Lanczos3);
    }
    let mut out = Vec::new();
    let mime = if fmt == ImageFormat::Jpeg {
        DynamicImage::ImageRgb8(img.to_rgb8())
            .write_with_encoder(JpegEncoder::new_with_quality(&mut out, 90))
            .map_err(|_| "證明圖片處理失敗")?;
        "image/jpeg"
    } else {
        img.write_with_encoder(PngEncoder::new(&mut out)).map_err(|_| "證明圖片處理失敗")?;
        "image/png"
    };
    Ok(Proof { data: out, mime, width: img.width(), height: img.height() })
}

fn email_aad(case: i64) -> Vec<u8> {
    format!("pintt-request-email:{case}").into_bytes()
}

/// 從 PTT 或 PinTT 的文章網址取出（看板, 文章代碼）
pub fn parse_article_url(url: &str) -> Option<(String, String)> {
    let path = url.trim().split(['?', '#']).next()?;
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let i = segs.iter().position(|s| *s == "bbs" || *s == "a")?;
    let board = *segs.get(i + 1)?;
    let pid = segs.get(i + 2)?.trim_end_matches(".html");
    let board_ok = (1..=20).contains(&board.len()) && board.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let p: Vec<&str> = pid.split('.').collect();
    let pid_ok = p.len() == 4
        && p[0] == "M"
        && !p[1].is_empty()
        && p[1].len() <= 12
        && p[1].bytes().all(|b| b.is_ascii_digit())
        && p[2] == "A"
        && p[3].len() == 3
        && p[3].bytes().all(|b| b.is_ascii_hexdigit());
    (board_ok && pid_ok).then(|| (board.to_string(), pid.to_string()))
}

fn valid_ptt_id(u: &str) -> bool {
    (1..=16).contains(&u.len()) && u.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub async fn config(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let mail = external::mail_ready(&state).await?;
    Ok(Json(json!({
        // 立即處理要寄驗證信，沒有寄信服務就不開放
        "instant_enabled": s.bool("request.instant.enabled") && mail,
        "email_ready": mail,
        "review_enabled": s.bool("request.review.enabled"),
        "turnstile_site_key": s.text("member.turnstile.site_key"),
        "verify_hours": s.int("request.verify_hours"),
    })))
}

#[derive(Deserialize)]
pub struct SubmitReq {
    kind: String,
    mode: String,
    url: Option<String>,
    ptt_user: Option<String>,
    relation: String,
    reason_code: String,
    reason: Option<String>,
    /// 證明圖片（base64，不含 data: 前綴），1～3 張
    proofs: Vec<String>,
    email: Option<String>,
    turnstile: Option<String>,
}

pub async fn submit(State(state): State<AppState>, ClientIp(ip): ClientIp, Json(req): Json<SubmitReq>) -> ApiResult<Json<Value>> {
    let s = state.live.get();
    let mail = external::mail_ready(&state).await?;
    let instant = match req.mode.as_str() {
        "instant" if !mail => return Err(ApiError::Forbidden("目前無法立即處理（寄信服務尚未設定），請改選審核處理")),
        "instant" if s.bool("request.instant.enabled") => true,
        "review" if s.bool("request.review.enabled") => false,
        "instant" | "review" => return Err(ApiError::Forbidden("目前暫停這種處理方式")),
        _ => return Err(ApiError::BadRequest("處理方式錯誤")),
    };
    if !matches!(req.kind.as_str(), "article" | "pushes" | "user") {
        return Err(ApiError::BadRequest("申請類型錯誤"));
    }
    if !matches!(req.relation.as_str(), "author" | "pusher" | "mentioned" | "other") {
        return Err(ApiError::BadRequest("請選擇你與內容的關係"));
    }
    if !REASONS.contains(&req.reason_code.as_str()) {
        return Err(ApiError::BadRequest("請選擇申請原因"));
    }
    let reason = req.reason.as_deref().unwrap_or_default().trim();
    if reason.chars().count() > 2000 {
        return Err(ApiError::BadRequest("補充說明最多 2000 字"));
    }
    if req.reason_code == "other" && reason.is_empty() {
        return Err(ApiError::BadRequest("選擇「其他」時請填寫說明"));
    }
    if req.proofs.is_empty() || req.proofs.len() > MAX_PROOFS {
        return Err(ApiError::BadRequest("請附上 1～3 張證明圖片"));
    }
    if req.proofs.iter().any(|p| p.len() > MAX_PROOF_BYTES / 3 * 4 + 8) {
        return Err(ApiError::BadRequest("每張證明圖片最大 5 MB"));
    }
    let email = match req.email.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) => Some(normalize_email(e).ok_or(ApiError::BadRequest("Email 格式不正確"))?),
        None if instant => return Err(ApiError::BadRequest("立即處理需要填寫 Email 並完成驗證")),
        None => None,
    };
    // 審核處理的 Email 只用來寄通過通知；寄信服務沒設定時不收
    let email = if mail { email } else { None };

    // 次數限制：記憶體（短時間大量）＋資料庫（每天）
    let ipk = ip.map(|i| i.to_string()).unwrap_or_default();
    if !state.limiter.check(&format!("request:{ipk}"), 5, Duration::from_secs(600))
        || !state.limiter.check("request:*", 300, Duration::from_secs(3600))
    {
        return Err(ApiError::TooMany);
    }
    let iph = ip_hash(&state, ip);
    let emh = email.as_deref().map(|e| keyed_hash(&state, "email", e));
    let (by_ip, by_email): (i64, i64) = {
        let r = sqlx::query(
            r"SELECT (SELECT count(*) FROM requests.cases WHERE $1::bytea IS NOT NULL AND ip_hash = $1 AND created_at > now() - interval '1 day') AS ip,
                     (SELECT count(*) FROM requests.cases WHERE $2::bytea IS NOT NULL AND email_hash = $2 AND created_at > now() - interval '1 day') AS em",
        )
        .bind(&iph)
        .bind(&emh)
        .fetch_one(&state.pool)
        .await?;
        (r.get("ip"), r.get("em"))
    };
    if by_ip >= s.int("request.max_per_ip_day") || by_email >= s.int("request.max_per_email_day") {
        return Err(ApiError::BadRequest("今天的申請次數已達上限，請明天再試，或寄信到 support@pintt.cc"));
    }
    if !external::turnstile_ok(&state, req.turnstile.as_deref(), ip).await? {
        return Err(ApiError::BadRequest("機器人驗證沒有通過，請重新整理再試"));
    }

    // 文章
    let mut article: Option<(i64, String)> = None;
    if req.kind != "user" {
        let (board, pid) = req.url.as_deref().and_then(parse_article_url).ok_or(ApiError::BadRequest(
            "文章網址格式不正確，請貼上 PTT 或 PinTT 的文章網址",
        ))?;
        let row = sqlx::query("SELECT article_id, board, ptt_id FROM requests.find_article($1, $2)")
            .bind(&board)
            .bind(&pid)
            .fetch_optional(&state.pool)
            .await?;
        let Some(row) = row else {
            // 可能是已搬到冷儲存的舊文：先排入取回，取回後 find_article 就找得到
            if let Some(cb) = crate::reading::cold_board(&state, &board).await? {
                if let Ok(_) = crate::reading::cold_request(&state, "article", &cb, &pid).await? {
                    return Err(ApiError::BadRequest("這篇是舊文，正在從冷儲存取回，請約一分鐘後再送出申請"));
                }
            }
            return Err(ApiError::BadRequest("PinTT 沒有收錄這篇文章，不需要申請"));
        };
        article = Some((row.get("article_id"), format!("{}/{}", row.get::<String, _>("board"), row.get::<String, _>("ptt_id"))));
    }

    // PTT ID：換成本站資料裡的實際寫法
    let mut ptt_user: Option<String> = None;
    if req.kind != "article" {
        let u = req.ptt_user.as_deref().map(str::trim).unwrap_or_default();
        if !valid_ptt_id(u) {
            return Err(ApiError::BadRequest("PTT ID 格式不正確"));
        }
        let r = sqlx::query("SELECT user_id, pushes, articles FROM requests.find_user($1, $2)")
            .bind(u)
            .bind(article.as_ref().map(|a| a.0))
            .fetch_one(&state.pool)
            .await?;
        let (pushes, articles): (i64, i64) = (r.get("pushes"), r.get("articles"));
        if req.kind == "pushes" && pushes == 0 {
            return Err(ApiError::BadRequest("這篇文章裡沒有這個 ID 的推文"));
        }
        // 全站：立即處理只接受本站確實有資料的 ID；審核處理可以預先申請
        if req.kind == "user" && instant && pushes == 0 && articles == 0 {
            return Err(ApiError::BadRequest("PinTT 目前沒有這個 ID 的文章或推文；如要預先申請，請選擇審核處理"));
        }
        ptt_user = Some(r.get("user_id"));
    }
    // 證明圖片：解碼與重新編碼比較花 CPU，放到 blocking 執行緒
    let raws = req
        .proofs
        .iter()
        .map(|p| data_encoding::BASE64.decode(p.trim().as_bytes()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ApiError::BadRequest("證明圖片格式錯誤"))?;
    let proofs = tokio::task::spawn_blocking(move || raws.iter().map(|r| process_proof(r)).collect::<Result<Vec<_>, _>>())
        .await
        .map_err(anyhow::Error::from)?
        .map_err(ApiError::BadRequest)?;

    let target = match (&article, &ptt_user) {
        (Some((_, a)), Some(u)) => format!("{a} 的 {u}"),
        (Some((_, a)), None) => a.clone(),
        (None, Some(u)) => u.clone(),
        _ => String::new(),
    };

    let mut tx = state.pool.begin().await?;
    let id: i64 = sqlx::query_scalar(
        r"INSERT INTO requests.cases (kind, mode, status, article_id, ptt_user, target, relation, reason_code, reason, email_hash, ip_hash)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING id",
    )
    .bind(&req.kind)
    .bind(&req.mode)
    .bind(if instant { "unverified" } else { "pending" })
    .bind(article.as_ref().map(|a| a.0))
    .bind(&ptt_user)
    .bind(&target)
    .bind(&req.relation)
    .bind(&req.reason_code)
    .bind(reason)
    .bind(&emh)
    .bind(&iph)
    .fetch_one(&mut *tx)
    .await?;
    for (n, p) in proofs.iter().enumerate() {
        sqlx::query("INSERT INTO requests.proofs (case_id, n, mime, width, height, bytes, data_enc) VALUES ($1, $2, $3, $4, $5, $6, $7)")
            .bind(id)
            .bind(n as i16)
            .bind(p.mime)
            .bind(p.width as i32)
            .bind(p.height as i32)
            .bind(p.data.len() as i32)
            .bind(state.secrets_cipher.seal_aad(&p.data, &proof_aad(id, n))?)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(e) = &email {
        sqlx::query("UPDATE requests.cases SET email_enc = $2 WHERE id = $1")
            .bind(id)
            .bind(state.request_cipher.seal_aad(e.as_bytes(), &email_aad(id))?)
            .execute(&mut *tx)
            .await?;
    }
    let mut token = None;
    if instant {
        let t = data_encoding::BASE64URL_NOPAD.encode(&random_bytes::<32>());
        sqlx::query("INSERT INTO requests.email_tokens (token_hash, case_id, expires_at) VALUES ($1, $2, now() + make_interval(hours => $3))")
            .bind(token_hash(&t))
            .bind(id)
            .bind(s.int("request.verify_hours") as i32)
            .execute(&mut *tx)
            .await?;
        token = Some(t);
    } else if s.bool("notify.event.request") {
        enqueue(&mut *tx, "event", "event.request", "📮 新的申請（待審核）",
            &format!("#{id} {}：{target}", kind_label(&req.kind)), 3, &["mailbox"]).await?;
    }
    tx.commit().await?;

    if let (Some(t), Some(e)) = (token, &email) {
        let base = s.text("member.base_url").trim_end_matches('/').to_string();
        let hours = s.int("request.verify_hours");
        let text = format!(
            "你好：\n\n你在 PinTT 提出了申請 #{id}（{}：{target}）。\n\
             請在 {hours} 小時內點下面的連結確認，確認後會立即生效：\n\n{base}/request/verify?token={t}\n\n\
             如果這不是你提出的申請，請忽略這封信，申請不會生效。\n",
            kind_label(&req.kind)
        );
        if let Err(err) = external::send_mail(&state, "request_verify", e, &format!("PinTT：請確認你的申請 #{id}"), &text).await {
            tracing::warn!(error = %err, "寄申請驗證信失敗");
            sqlx::query("UPDATE requests.cases SET status = 'expired', email_enc = NULL WHERE id = $1").bind(id).execute(&state.pool).await?;
            return Err(ApiError::BadRequest("確認信寄送失敗，請稍後再試，或改用審核處理"));
        }
    }
    Ok(Json(json!({ "ok": true, "id": id, "status": if instant { "unverified" } else { "pending" } })))
}

#[derive(Deserialize)]
pub struct VerifyReq {
    token: String,
}

/// 點確認信的連結：驗證 Email 並立即生效
pub async fn verify(State(state): State<AppState>, Json(req): Json<VerifyReq>) -> ApiResult<Json<Value>> {
    if req.token.len() > 100 {
        return Err(ApiError::BadRequest("連結無效"));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT requests.lock_effects()").execute(&mut *tx).await?;
    let row = sqlx::query(
        r"WITH t AS (UPDATE requests.email_tokens SET used_at = now()
                      WHERE token_hash = $1 AND used_at IS NULL AND expires_at > now() RETURNING case_id)
          UPDATE requests.cases c SET email_verified_at = now(), status = 'applied', email_enc = NULL
            FROM t WHERE c.id = t.case_id AND c.status = 'unverified'
          RETURNING c.id, c.kind, c.target",
    )
    .bind(token_hash(&req.token))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        let previous = sqlx::query(
            r"SELECT c.id, c.kind, c.status
                FROM requests.email_tokens t JOIN requests.cases c ON c.id = t.case_id
               WHERE t.token_hash = $1 AND t.used_at IS NOT NULL AND c.email_verified_at IS NOT NULL",
        ).bind(token_hash(&req.token)).fetch_optional(&mut *tx).await?;
        if let Some(previous) = previous {
            return Ok(Json(json!({
                "ok": true, "already_verified": true,
                "id": previous.get::<i64,_>("id"), "kind": previous.get::<String,_>("kind"),
                "active": matches!(previous.get::<String,_>("status").as_str(), "applied" | "approved"),
            })));
        }
        return Err(ApiError::BadRequest("連結無效或已過期"));
    };
    let id: i64 = row.get("id");
    let kind: String = row.get("kind");
    let target: Option<String> = row.get("target");
    sqlx::query("SELECT requests.apply($1, NULL)").bind(id).execute(&mut *tx).await?;
    if state.live.get().bool("notify.event.request") {
        enqueue(&mut *tx, "event", "event.request", "📮 申請已立即生效（待確認）",
            &format!("#{id} {}：{}", kind_label(&kind), target.as_deref().unwrap_or_default()), 3, &["mailbox"]).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "id": id, "kind": kind, "target": target })))
}

/// 背景工作：審核通過的案件寄通知、過期的未驗證案件結案。每分鐘一次。
pub async fn background(state: AppState) {
    loop {
        if let Err(e) = background_once(&state).await {
            tracing::warn!(error = %e, "申請背景工作失敗");
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

async fn background_once(state: &AppState) -> anyhow::Result<()> {
    sqlx::query(
        r"UPDATE requests.cases c SET status = 'expired', email_enc = NULL
           WHERE c.status = 'unverified'
             AND NOT EXISTS (SELECT 1 FROM requests.email_tokens t WHERE t.case_id = c.id AND t.expires_at > now())",
    )
    .execute(&state.pool)
    .await?;
    sqlx::query("DELETE FROM requests.email_tokens WHERE expires_at < now() - interval '1 day'").execute(&state.pool).await?;
    // 證明圖片：驗證逾期的立刻刪；其他結案的案件保留一段時間
    sqlx::query(
        r"WITH d AS (
              DELETE FROM requests.proofs p USING requests.cases c
               WHERE p.case_id = c.id
                 AND (c.status = 'expired'
                      OR (c.status IN ('approved', 'rejected', 'reverted') AND c.decided_at < now() - make_interval(days => $1)))
              RETURNING p.case_id)
          UPDATE requests.cases SET proofs_deleted_at = now() WHERE id IN (SELECT case_id FROM d)",
    )
    .bind(state.live.get().int("request.proof_retention_days") as i32)
    .execute(&state.pool)
    .await?;

    let rows = sqlx::query(
        "SELECT id, kind, target, email_enc, notify_attempts FROM requests.cases WHERE notify_pending AND notified_at IS NULL AND notify_after <= now() ORDER BY notify_after, id LIMIT 20",
    )
    .fetch_all(&state.pool)
    .await?;
    for r in rows {
        let id: i64 = r.get("id");
        let kind: String = r.get("kind");
        let target: Option<String> = r.get("target");
        let enc: Option<Vec<u8>> = r.get("email_enc");
        let email = enc.and_then(|e| state.request_cipher.open_aad(&e, &email_aad(id)).ok()).and_then(|b| String::from_utf8(b).ok());
        let sent = if let Some(to) = email {
            let text = format!(
                "你好：\n\n你在 PinTT 提出的申請 #{id}（{}：{}）已審核通過，並已生效。\n\n謝謝你的來信。\n",
                kind_label(&kind), target.as_deref().unwrap_or_default(),
            );
            external::send_mail(state, "request_notify", &to, &format!("PinTT：你的申請 #{id} 已審核通過"), &text).await.is_ok()
        } else { false };
        if sent {
            sqlx::query("UPDATE requests.cases SET notify_pending = false, notified_at = now(), email_enc = NULL WHERE id = $1")
                .bind(id).execute(&state.pool).await?;
        } else {
            let attempts = r.get::<i32, _>("notify_attempts") + 1;
            let stop = attempts >= 5;
            sqlx::query(
                r"UPDATE requests.cases SET notify_attempts = $2, notify_pending = NOT $3,
                          email_enc = CASE WHEN $3 THEN NULL ELSE email_enc END,
                          notify_after = now() + make_interval(mins => $4)
                   WHERE id = $1 AND notify_pending",
            ).bind(id).bind(attempts).bind(stop)
                .bind([15, 60, 180, 360][(attempts - 1).clamp(0, 3) as usize]).execute(&state.pool).await?;
            if stop {
                enqueue(&state.pool, "alert", "request.notify_failed", "申請通知寄送失敗",
                    &format!("案件 #{id} 的通知已停止重試，已清除通知地址。"), 4, &["mailbox"]).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proofs() {
        // 帶 EXIF 的 JPEG：重新編碼後不能留下中繼資料
        let mut jpg = Vec::new();
        image::DynamicImage::new_rgb8(64, 48)
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new(&mut jpg))
            .unwrap();
        let exif = b"\xFF\xE1\x00\x18Exif\x00\x00GPS-SECRET-DATA!";
        let mut with_exif = jpg[..2].to_vec();
        with_exif.extend_from_slice(exif);
        with_exif.extend_from_slice(&jpg[2..]);
        let p = process_proof(&with_exif).unwrap();
        assert_eq!((p.mime, p.width, p.height), ("image/jpeg", 64, 48));
        assert!(!p.data.windows(10).any(|w| w == b"GPS-SECRET"));
        // 過大的圖縮到 4000 以內
        let mut png = Vec::new();
        image::DynamicImage::new_luma8(5000, 100).write_with_encoder(image::codecs::png::PngEncoder::new(&mut png)).unwrap();
        let p = process_proof(&png).unwrap();
        assert_eq!((p.mime, p.width), ("image/png", 4000));
        assert!(process_proof(b"not an image").is_err());
        assert!(process_proof(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_err());
    }

    #[test]
    fn urls() {
        let want = Some(("Gossiping".to_string(), "M.1733280000.A.1F3".to_string()));
        assert_eq!(parse_article_url("https://www.ptt.cc/bbs/Gossiping/M.1733280000.A.1F3.html"), want);
        assert_eq!(parse_article_url("https://pintt.cc/a/Gossiping/M.1733280000.A.1F3?x=1"), want);
        assert_eq!(parse_article_url("pintt.cc/a/Gossiping/M.1733280000.A.1F3#p3"), want);
        assert_eq!(parse_article_url("https://www.ptt.cc/bbs/Gossiping/index.html"), None);
        assert_eq!(parse_article_url("https://www.ptt.cc/bbs/../M.1.A.123.html"), None);
        assert_eq!(parse_article_url("https://evil/a/Bo ard/M.1.A.123"), None);
    }
}
