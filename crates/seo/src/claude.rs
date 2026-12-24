//! Claude API（Anthropic 沒有官方 Rust SDK，直接呼叫 HTTP API）：單次訊息、Message Batches、用量與預算。
//!
//! - 金鑰在後台輸入，加密存在 config.secrets（anthropic.api_key），這裡解密後只放在記憶體。
//! - 每次呼叫的 token 數與估計費用記在 seo.usage；本月超過 seo.budget.monthly_usd 就不再送出。
//! - 批次：送出時把估計費用預留在 seo.batches.reserved_usd（還沒匯入的批次算在已用額度裡）；
//!   匯入時核對結果完整（筆數、缺漏、重複、壞行），不完整就不標匯入、之後重試；
//!   用量和「已匯入」在同一個交易寫入，一個批次只記一筆。費用歸在匯入當月。

use crate::Ctx;
use anyhow::{bail, Context, Result};
use pintt_common::notify::secret_aad;
use serde_json::{json, Value};
use std::time::Duration;
use tracing::warn;

const BASE: &str = "https://api.anthropic.com";
/// 測試用：把 API 位址換成本機的假伺服器（只在測試編譯時存在，而且只接受 127.0.0.1）
#[cfg(test)]
pub static TEST_BASE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn base() -> String {
    #[cfg(test)]
    if let Some(b) = TEST_BASE.lock().unwrap().as_ref() {
        assert!(b.starts_with("http://127.0.0.1:"));
        return b.clone();
    }
    BASE.to_string()
}
const API_VERSION: &str = "2026-10-21";
pub const KEY_NAME: &str = "anthropic.api_key";
/// Opus／Sonnet／Fable 被安全分類器拒答時，由伺服器改用其他模型重試（批次不支援）
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

pub async fn api_key(ctx: &Ctx) -> Result<Option<String>> {
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT value_enc FROM config.secrets WHERE key = $1")
        .bind(KEY_NAME)
        .fetch_optional(&ctx.pool)
        .await?;
    match enc {
        Some(e) => Ok(Some(String::from_utf8(ctx.cipher.open_aad(&e, &secret_aad(KEY_NAME))?)?)),
        None => Ok(None),
    }
}

/// 每百萬 token 的美元價格（輸入, 輸出）。不認得的模型用偏高的價格估，寧可早點踩到預算上限。
pub fn price(model: &str) -> (f64, f64) {
    let m = model.to_ascii_lowercase();
    if m.contains("haiku-5") {
        (0.10, 0.50)
    } else if m.contains("haiku") {
        (1.0, 5.0)
    } else if m.contains("opus-5-5") {
        (4.0, 20.0)
    } else if m.contains("sonnet-5") {
        (2.0, 10.0)
    } else if m.contains("fable-5-2") || m.contains("mythos-5-2") {
        (8.0, 40.0)
    } else if m.contains("fable") || m.contains("mythos") {
        (10.0, 50.0)
    } else {
        (5.0, 25.0)
    }
}

pub fn cost(model: &str, input: i64, output: i64, batch: bool) -> f64 {
    let (pi, po) = price(model);
    let c = (input as f64 * pi + output as f64 * po) / 1e6;
    if batch {
        c / 2.0
    } else {
        c
    }
}

/// 只有 Opus 5.5、Opus 5、Sonnet 5.5、Fable 支援伺服器端改用其他模型重試
fn supports_fallback(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("opus-5") || m.contains("sonnet-5-5") || m.contains("fable-5")
}

pub async fn record(ctx: &Ctx, purpose: &str, model: &str, requests: i64, input: i64, output: i64, batch: bool) -> Result<()> {
    sqlx::query(
        "INSERT INTO seo.usage (purpose, model, requests, input_tokens, output_tokens, cost_usd) VALUES ($1, $2, $3, $4, $5, $6::float8::numeric)",
    )
    .bind(purpose)
    .bind(model)
    .bind(requests as i32)
    .bind(input)
    .bind(output)
    .bind(cost(model, input, output, batch))
    .execute(&ctx.pool)
    .await?;
    Ok(())
}

/// 本月（台灣時間）已用的估計費用
pub async fn month_spent(pool: &sqlx::PgPool) -> Result<f64> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(sum(cost_usd), 0)::float8 FROM seo.usage
          WHERE at >= (date_trunc('month', now() AT TIME ZONE 'Asia/Taipei') AT TIME ZONE 'Asia/Taipei')",
    )
    .fetch_one(pool)
    .await?)
}

/// 已送出、還沒匯入的批次預留的估計費用
pub async fn reserved(pool: &sqlx::PgPool) -> Result<f64> {
    Ok(sqlx::query_scalar("SELECT coalesce(sum(reserved_usd), 0)::float8 FROM seo.batches WHERE imported_at IS NULL").fetch_one(pool).await?)
}

/// 本月還能用多少（美元）：上限 − 本月已入帳 − 還在處理的批次預留額。
/// 批次的實際費用在匯入時入帳（歸在匯入當月），同時釋放預留；跨月還沒回來的批次，預留額算在新的月份。
pub async fn budget_left(ctx: &Ctx) -> Result<f64> {
    budget_left_of(&ctx.pool, ctx.live.get().int("seo.budget.monthly_usd") as f64).await
}

pub async fn budget_left_of(pool: &sqlx::PgPool, cap: f64) -> Result<f64> {
    Ok(cap - month_spent(pool).await? - reserved(pool).await?)
}

/// 記下剛送出的批次，並預留它的估計費用
/// ids = 這一批每一筆的編號（custom_id 去掉前綴），匯入時用來核對結果確實是這一批的
pub async fn batch_opened(pool: &sqlx::PgPool, id: &str, kind: &str, model: &str, ids: &[i64], est_usd: f64, meta: Option<&str>) -> Result<()> {
    sqlx::query(
        "INSERT INTO seo.batches (id, kind, model, requests, reserved_usd, meta, custom_ids) VALUES ($1, $2, $3, $4, $5::float8::numeric, $6::text::jsonb, $7)",
    )
    .bind(id)
    .bind(kind)
    .bind(model)
    .bind(ids.len() as i32)
    .bind(est_usd)
    .bind(meta)
    .bind(ids)
    .execute(pool)
    .await?;
    Ok(())
}

type BatchTx = sqlx::Transaction<'static, sqlx::Postgres>;

/// 在 HTTP 下載完之後才鎖批次。和後台結案一樣先鎖批次、再入帳。
/// 若下載期間已被結案，成功和失敗的回應都不能再套用。
async fn lock_open(pool: &sqlx::PgPool, id: &str) -> Result<Option<BatchTx>> {
    let mut tx = pool.begin().await?;
    let open = sqlx::query("SELECT id FROM seo.batches WHERE id = $1 AND imported_at IS NULL FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    Ok(open.map(|_| tx))
}

/// 批次匯入完成：用量入帳與標記匯入在同一個交易；同一個批次重跑也只會有一筆用量。
/// partial = 等不到完整結果、只匯入拿得到的部分
pub async fn batch_imported(mut tx: BatchTx, id: &str, purpose: &str, model: &str, requests: i64, input: i64, output: i64, partial: bool) -> Result<()> {
    sqlx::query(
        "INSERT INTO seo.usage (purpose, model, requests, input_tokens, output_tokens, cost_usd, batch_id)
         VALUES ($1, $2, $3, $4, $5, $6::float8::numeric, $7) ON CONFLICT (batch_id) WHERE batch_id IS NOT NULL DO NOTHING",
    )
    .bind(purpose)
    .bind(model)
    .bind(requests as i32)
    .bind(input)
    .bind(output)
    .bind(cost(model, input, output, true))
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE seo.batches SET status = $2, ended_at = coalesce(ended_at, now()), imported_at = now() WHERE id = $1 AND imported_at IS NULL")
        .bind(id)
        .bind(if partial { "partial" } else { "ended" })
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// 這一批送出了哪些編號
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    /// 知道每一筆的編號
    Ids(std::collections::HashSet<i64>),
    /// 只知道筆數（加上 custom_ids 欄位之前送出的舊批次）
    Count(i64),
}

impl Sent {
    fn len(&self) -> i64 {
        match self {
            Sent::Ids(s) => s.len() as i64,
            Sent::Count(n) => *n,
        }
    }
}

/// 解析批次結果（JSONL）。custom_id 是 prefix 加編號，回傳（編號, 那一行）。
///
/// strict：有壞行、重複、不是這一批送出的編號、或少了任何一筆，就回錯誤——下載到一半斷掉、伺服器回了別的東西
/// 都是這個樣子，這時不能當成匯入完成。只比筆數不夠：送 r0、r1 回 r0、r99 筆數一樣。
/// 不 strict（收尾用）：壞行、重複的後面幾筆略過；但不是這一批的編號一樣不收——絕不把結果套到沒送出的文章或話題上。
/// 不知道送出哪些編號的舊批次沒辦法這樣把關，不能收尾（回錯誤，轉人工處理）。
pub fn parse_results(body: &str, prefix: char, sent: &Sent, strict: bool) -> Result<Vec<(i64, Value)>> {
    if !strict && matches!(sent, Sent::Count(_)) {
        bail!("不知道這一批送出了哪些編號，不能只匯入一部分");
    }
    let mut out: Vec<(i64, Value)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (n, line) in body.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let parsed = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| Some((v["custom_id"].as_str()?.strip_prefix(prefix)?.parse::<i64>().ok()?, v)));
        let Some((id, v)) = parsed else {
            if strict {
                bail!("批次結果第 {} 行讀不懂（可能下載不完整）", n + 1);
            }
            continue;
        };
        if let Sent::Ids(ids) = sent {
            if !ids.contains(&id) {
                if strict {
                    bail!("批次結果裡有不是這一批送出的編號 {prefix}{id}");
                }
                continue;
            }
        }
        if !seen.insert(id) {
            if strict {
                bail!("批次結果有重複的編號 {prefix}{id}");
            }
            continue;
        }
        out.push((id, v));
    }
    if strict && out.len() as i64 != sent.len() {
        bail!("批次結果有 {} 筆，送出的是 {} 筆", out.len(), sent.len());
    }
    Ok(out)
}

/// 匯入失敗幾次、而且送出超過一天之後，不再等完整結果
const GIVE_UP_AFTER_FAILS: i32 = 6;

/// 拿到（或拿不到）批次結果之後要怎麼辦
#[derive(Debug, PartialEq)]
pub enum Import {
    /// 匯入這些結果（partial = 只有一部分）
    Apply(Vec<(i64, Value)>, bool),
    /// 結果不完整：這次不匯入，之後再下載一次（不重送批次）
    Retry(String),
    /// 試了很多次還是沒有任何可用的結果：不能當成做完（那會釋放預算、把同一批文章再送一次付費批次），轉人工處理
    Stuck(String),
}

/// body = 下載到的結果（或下載失敗的原因）；fails = 之前已經失敗幾次；old = 批次送出超過一天
pub fn decide_import(body: std::result::Result<&str, String>, prefix: char, sent: &Sent, fails: i32, old: bool) -> Import {
    let err = match body.clone().and_then(|b| parse_results(b, prefix, sent, true).map_err(|e| format!("{e:#}"))) {
        Ok(lines) => return Import::Apply(lines, false),
        Err(e) => e,
    };
    if !(fails + 1 >= GIVE_UP_AFTER_FAILS && old) {
        return Import::Retry(err);
    }
    // 等夠久了：有拿到一部分「確定是這一批的」結果才收尾；一筆都沒有（空本文、下載不了、舊批次無法核對）就卡住等人處理
    match body.and_then(|b| parse_results(b, prefix, sent, false).map_err(|e| format!("{e:#}"))) {
        Ok(lines) if !lines.is_empty() => Import::Apply(lines, true),
        Ok(_) => Import::Stuck(format!("沒有任何可用的結果（{err}）")),
        Err(e) => Import::Stuck(e),
    }
}

/// 這一批送出的編號：新批次存在 custom_ids；舊批次從既有資料推——審核是 0..筆數，推文重點的 meta 以文章 id 當鍵；
/// 舊的標註批次只知道筆數
async fn batch_sent(pool: &sqlx::PgPool, id: &str) -> Result<(Sent, i32, bool)> {
    let (kind, requests, ids, meta, fails, old): (String, i32, Option<Vec<i64>>, Option<String>, i32, bool) = sqlx::query_as(
        "SELECT kind, requests, custom_ids, meta::text, import_fails, created_at < now() - interval '1 day' FROM seo.batches WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    let sent = match (ids, kind.as_str()) {
        (Some(ids), _) => Sent::Ids(ids.into_iter().collect()),
        (None, "review") => Sent::Ids((0..requests as i64).collect()),
        (None, "digest") => match meta.as_deref().and_then(|m| serde_json::from_str::<Value>(m).ok()).as_ref().and_then(Value::as_object) {
            Some(o) if o.len() == requests as usize => Sent::Ids(o.keys().filter_map(|k| k.parse().ok()).collect()),
            _ => Sent::Count(requests as i64),
        },
        _ => Sent::Count(requests as i64),
    };
    Ok((sent, fails, old))
}

/// 下載一個已結束批次的結果並核對（見 decide_import）。
/// Ok(Some((批次列鎖, 各筆結果, 是否只有部分)))；Ok(None) = 這次不匯入（已記下次數與原因；卡住的另外標記並通知）。
pub async fn results_checked(ctx: &Ctx, key: &str, id: &str, url: &str, prefix: char) -> Result<Option<(BatchTx, Vec<(i64, Value)>, bool)>> {
    let (sent, fails, old) = batch_sent(&ctx.pool, id).await?;
    let body = batch_results(ctx, key, url).await.map_err(|e| format!("{e:#}"));
    let Some(mut tx) = lock_open(&ctx.pool, id).await? else { return Ok(None) };
    let (err, stuck) = match decide_import(body.as_deref().map_err(Clone::clone), prefix, &sent, fails, old) {
        Import::Apply(lines, partial) => {
            if partial {
                warn!(batch = %id, got = lines.len(), sent = sent.len(), "批次結果一直不完整，只匯入確定是這一批的部分");
            }
            return Ok(Some((tx, lines, partial)));
        }
        Import::Retry(e) => (e, false),
        Import::Stuck(e) => (e, true),
    };
    let was_stuck: bool = sqlx::query_scalar("SELECT status = 'stuck' FROM seo.batches WHERE id = $1").bind(id).fetch_one(&mut *tx).await?;
    sqlx::query("UPDATE seo.batches SET import_fails = import_fails + 1, import_error = $2, status = CASE WHEN $3 THEN 'stuck' ELSE status END WHERE id = $1")
        .bind(id)
        .bind(err.chars().take(300).collect::<String>())
        .bind(stuck)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if stuck {
        warn!(batch = %id, "批次結果一直拿不到可用的內容，不會自動重送，請人工處理：{err}");
        if !was_stuck {
            // 卡住的批次不標匯入：預留的預算不釋放，同一種工作也不會自動再送一批。只通知一次
            let msg = format!("批次 {id} 已結束，但結果一直沒有可用的內容：{err}。之後每一輪仍會再下載一次；在結案之前，同一種工作不會再送新批次。請到後台「話題」頁的「SEO 批次」處理。");
            if let Err(e) = pintt_common::notify::enqueue(&ctx.pool, "alert", "alert.seo_batch_stuck", "🧩 SEO 批次需要人工處理", &msg, 4, &["warning"]).await {
                warn!("寫入通知失敗：{e:#}");
            }
        }
    } else {
        warn!(batch = %id, fails = fails + 1, "批次結果不完整，這次不匯入，之後再試：{err}");
    }
    Ok(None)
}

/// 送出請求；429、5xx（含 529 忙碌）與連線失敗最多重試 3 次。回傳 (狀態碼, 內容)
async fn send(ctx: &Ctx, key: &str, method: reqwest::Method, url: &str, body: Option<&str>, beta: Option<&str>) -> Result<(u16, String)> {
    let mut attempt = 0u64;
    loop {
        attempt += 1;
        let mut rb = ctx
            .http
            .request(method.clone(), url)
            .header("x-api-key", key)
            .header("anthropic-version", API_VERSION);
        if let Some(b) = beta {
            rb = rb.header("anthropic-beta", b);
        }
        if let Some(b) = body {
            rb = rb.header(reqwest::header::CONTENT_TYPE, "application/json").body(b.to_string());
        }
        match rb.send().await {
            Ok(r) => {
                let st = r.status().as_u16();
                // 標頭回來了、本文讀到一半斷掉：是失敗，不是「空的回應」（批次結果會因此少掉後半）
                let text = match r.text().await {
                    Ok(t) => t,
                    Err(e) if attempt < 4 => {
                        warn!(status = st, "Anthropic API 回應讀取中斷，稍後重試：{e}");
                        tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
                        continue;
                    }
                    Err(e) => return Err(anyhow::Error::new(e).context("Anthropic API 回應讀取中斷")),
                };
                if (st == 429 || st >= 500) && attempt < 4 {
                    warn!(status = st, "Anthropic API 忙碌，稍後重試");
                    tokio::time::sleep(Duration::from_secs(15 * attempt)).await;
                    continue;
                }
                return Ok((st, text));
            }
            Err(e) if attempt < 4 => {
                warn!("Anthropic API 連線失敗，稍後重試：{e}");
                tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn api_error(st: u16, text: &str) -> anyhow::Error {
    let msg = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_default();
    anyhow::anyhow!("Anthropic API 回應 {st}：{}", msg.chars().take(200).collect::<String>())
}

/// 單次 Messages API 呼叫；支援的模型自動加上拒答時改用其他模型的設定
pub async fn message(ctx: &Ctx, key: &str, mut req: Value) -> Result<Value> {
    let model = req["model"].as_str().unwrap_or("").to_string();
    let beta = supports_fallback(&model).then_some(FALLBACK_BETA);
    if beta.is_some() {
        req["fallbacks"] = json!("default");
    }
    let (st, text) = send(ctx, key, reqwest::Method::POST, &format!("{}/v1/messages", base()), Some(&req.to_string()), beta).await?;
    if st != 200 {
        return Err(api_error(st, &text));
    }
    serde_json::from_str(&text).context("Anthropic API 回應不是 JSON")
}

/// 結構化輸出的結果：確認正常結束，取出 JSON 與用量（實際回答的模型可能是備援模型）
pub struct Reply {
    pub json: Value,
    pub model: String,
    /// 計費用的輸入 token 數：一般輸入 + 寫入快取 ×1.25 + 讀快取 ×0.1（換算成一般輸入的等價量，費用照一般輸入單價算）
    pub input_tokens: i64,
    /// 讀快取的 token 數（原始值，只用來看快取有沒有命中）
    pub cache_read: i64,
    pub output_tokens: i64,
}

/// 計費等價的輸入 token：快取寫入（5 分鐘）是 1.25 倍、讀取是 0.1 倍
pub fn billed_input(u: &Value) -> i64 {
    let plain = u["input_tokens"].as_i64().unwrap_or(0) as f64;
    let write = u["cache_creation_input_tokens"].as_i64().unwrap_or(0) as f64;
    let read = u["cache_read_input_tokens"].as_i64().unwrap_or(0) as f64;
    (plain + write * 1.25 + read * 0.1).round() as i64
}

pub fn reply(v: &Value) -> Result<Reply> {
    let stop = v["stop_reason"].as_str().unwrap_or("");
    if stop != "end_turn" {
        bail!("模型沒有正常結束（stop_reason = {stop}）");
    }
    let text = v["content"]
        .as_array()
        .and_then(|c| c.iter().find(|b| b["type"] == "text"))
        .and_then(|b| b["text"].as_str())
        .context("回應裡沒有文字")?;
    Ok(Reply {
        json: serde_json::from_str(text).context("回應不是 JSON")?,
        model: v["model"].as_str().unwrap_or("").to_string(),
        input_tokens: billed_input(&v["usage"]),
        cache_read: v["usage"]["cache_read_input_tokens"].as_i64().unwrap_or(0),
        output_tokens: v["usage"]["output_tokens"].as_i64().unwrap_or(0),
    })
}

/// 建立批次；requests 每筆是 {custom_id, params}
pub async fn batch_create(ctx: &Ctx, key: &str, requests: &[Value]) -> Result<String> {
    let body = json!({ "requests": requests }).to_string();
    let (st, text) = send(ctx, key, reqwest::Method::POST, &format!("{BASE}/v1/messages/batches"), Some(&body), None).await?;
    if st != 200 {
        return Err(api_error(st, &text));
    }
    let v: Value = serde_json::from_str(&text)?;
    let id = v["id"].as_str().context("批次回應沒有 id")?;
    if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        bail!("批次 id 格式不對");
    }
    Ok(id.to_string())
}

pub async fn batch_get(ctx: &Ctx, key: &str, id: &str) -> Result<Value> {
    let (st, text) = send(ctx, key, reqwest::Method::GET, &format!("{BASE}/v1/messages/batches/{id}"), None, None).await?;
    if st != 200 {
        return Err(api_error(st, &text));
    }
    Ok(serde_json::from_str(&text)?)
}

/// 下載批次結果（JSONL，每行一筆）。只接受 Anthropic 自己的網址，避免金鑰被送到別處。
pub async fn batch_results(ctx: &Ctx, key: &str, url: &str) -> Result<String> {
    if !url.starts_with(&format!("{BASE}/")) {
        bail!("批次結果網址不是 api.anthropic.com");
    }
    let (st, text) = send(ctx, key, reqwest::Method::GET, url, None, None).await?;
    if st != 200 {
        return Err(api_error(st, &text));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn billed_input_counts_cache() {
        let u = json!({ "input_tokens": 1000, "cache_creation_input_tokens": 400, "cache_read_input_tokens": 2000 });
        assert_eq!(billed_input(&u), 1000 + 500 + 200);
        assert_eq!(billed_input(&json!({ "input_tokens": 7 })), 7);
    }

    fn line(id: &str) -> String {
        json!({ "custom_id": id, "result": { "type": "succeeded" } }).to_string()
    }

    fn sent(ids: &[i64]) -> Sent {
        Sent::Ids(ids.iter().copied().collect())
    }

    fn ids(v: Vec<(i64, Value)>) -> Vec<i64> {
        v.into_iter().map(|(i, _)| i).collect()
    }

    /// P2-23：空本文、壞行、重複、少一筆、認不得的 id 都不能當成完整結果
    #[test]
    fn batch_results_must_be_complete() {
        let full = [line("d1"), line("d2"), line("d3")].join("\n");
        let s = sent(&[1, 2, 3]);
        assert_eq!(ids(parse_results(&full, 'd', &s, true).unwrap()), [1, 2, 3]);
        assert_eq!(ids(parse_results(&format!("{full}\n\n"), 'd', &s, true).unwrap()), [1, 2, 3], "結尾的空行不算");
        // 200 之後本文是空的
        assert!(parse_results("", 'd', &s, true).is_err());
        // 下載到一半斷掉：最後一行不完整
        let cut = &full[..full.len() - 10];
        assert!(format!("{:#}", parse_results(cut, 'd', &s, true).unwrap_err()).contains("第 3 行"));
        // 剛好斷在行尾：少一筆
        let short = [line("d1"), line("d2")].join("\n");
        assert!(format!("{:#}", parse_results(&short, 'd', &s, true).unwrap_err()).contains("2 筆"));
        // 重複
        let dup = [line("d1"), line("d2"), line("d2")].join("\n");
        assert!(format!("{:#}", parse_results(&dup, 'd', &s, true).unwrap_err()).contains("重複"));
        // 別種批次的 id、沒有 id
        assert!(parse_results(&[line("d1"), line("a2"), line("d3")].join("\n"), 'd', &s, true).is_err());
        assert!(parse_results(&[line("d1"), "{}".to_string(), line("d3")].join("\n"), 'd', &s, true).is_err());
        // 收尾模式：能用的就用
        assert_eq!(ids(parse_results(cut, 'd', &s, false).unwrap()), [1, 2]);
        assert_eq!(ids(parse_results(&dup, 'd', &s, false).unwrap()), [1, 2]);
        assert!(parse_results("", 'd', &s, false).unwrap().is_empty());
    }

    /// 複查 04i：筆數一樣但編號不是這一批送出的，不能通過，收尾時也不能套用
    #[test]
    fn results_for_ids_outside_the_batch_are_rejected() {
        // 審核批次送 r0、r1，回來 r0、r99
        let review = [line("r0"), line("r99")].join("\n");
        let err = parse_results(&review, 'r', &sent(&[0, 1]), true).unwrap_err();
        assert!(format!("{err:#}").contains("不是這一批送出的編號 r99"), "{err:#}");
        // 標註批次送 a1、a2，回來 a1、a3：不能對文章 3 寫入
        let tag = [line("a1"), line("a3")].join("\n");
        assert!(parse_results(&tag, 'a', &sent(&[1, 2]), true).is_err());
        // 收尾（部分匯入）時批外的編號一樣不收
        assert_eq!(ids(parse_results(&tag, 'a', &sent(&[1, 2]), false).unwrap()), [1]);
        assert_eq!(ids(parse_results(&review, 'r', &sent(&[0, 1]), false).unwrap()), [0]);
        // 多出一筆批外的也不行
        assert!(parse_results(&[line("a1"), line("a2"), line("a3")].join("\n"), 'a', &sent(&[1, 2]), true).is_err());
        // 只知道筆數的舊批次：筆數對就過，但不能做部分匯入（沒辦法把關編號）
        assert!(parse_results(&tag, 'a', &Sent::Count(2), true).is_ok());
        assert!(parse_results(&tag, 'a', &Sent::Count(2), false).is_err());
    }

    /// 複查 04i：等很久之後一筆有效結果都沒有，不能當成完成（會釋放預算並自動重送）
    #[test]
    fn an_empty_result_never_counts_as_done() {
        let s = sent(&[1, 2, 3]);
        let full = [line("d1"), line("d2"), line("d3")].join("\n");
        let some = [line("d1"), line("d9")].join("\n");
        // 完整的結果：不管試過幾次都照常匯入
        assert_eq!(decide_import(Ok(&full), 'd', &s, 0, false), Import::Apply(parse_results(&full, 'd', &s, true).unwrap(), false));
        // 不完整、還沒到放棄條件：之後再試（第 6 次失敗且超過一天才算到）
        assert!(matches!(decide_import(Ok(""), 'd', &s, 0, true), Import::Retry(_)));
        assert!(matches!(decide_import(Ok(""), 'd', &s, 4, true), Import::Retry(_)));
        assert!(matches!(decide_import(Ok(""), 'd', &s, 99, false), Import::Retry(_)), "還沒滿一天");
        assert!(matches!(decide_import(Err("連線中斷".into()), 'd', &s, 2, true), Import::Retry(_)));
        // 滿一天的第 6 次：HTTP 200 空本文 → 卡住（不是 partial、不是完成）
        assert!(matches!(decide_import(Ok(""), 'd', &s, 5, true), Import::Stuck(_)));
        assert!(matches!(decide_import(Ok("\n\n"), 'd', &s, 5, true), Import::Stuck(_)));
        // 一直下載不了、只有壞行、只有批外的編號：也是卡住
        assert!(matches!(decide_import(Err("連線中斷".into()), 'd', &s, 5, true), Import::Stuck(_)));
        assert!(matches!(decide_import(Ok("not json"), 'd', &s, 5, true), Import::Stuck(_)));
        assert!(matches!(decide_import(Ok(&line("d9")), 'd', &s, 5, true), Import::Stuck(_)));
        // 有拿到一部分確定是這一批的：收尾成部分匯入，批外的 d9 不在裡面
        match decide_import(Ok(&some), 'd', &s, 5, true) {
            Import::Apply(lines, true) => assert_eq!(ids(lines), [1]),
            other => panic!("{other:?}"),
        }
        // 只知道筆數的舊批次沒辦法把關：卡住，不做部分匯入
        assert!(matches!(decide_import(Ok(&some), 'd', &Sent::Count(3), 5, true), Import::Stuck(_)));
    }

    #[test]
    fn prices() {
        assert!((cost("claude-haiku-5-5", 1_000_000, 0, false) - 0.10).abs() < 1e-9);
        assert!((cost("claude-haiku-5-5", 0, 1_000_000, true) - 0.25).abs() < 1e-9);
        assert!((cost("claude-opus-5-5", 1_000_000, 1_000_000, false) - 24.0).abs() < 1e-9);
        assert_eq!(price("something-new"), (5.0, 25.0));
        assert!(supports_fallback("claude-opus-5-5") && !supports_fallback("claude-haiku-5-5"));
    }

    #[test]
    fn parse_reply() {
        let v = json!({
            "model": "claude-haiku-5-5", "stop_reason": "end_turn",
            "content": [{ "type": "thinking", "thinking": "" }, { "type": "text", "text": "{\"a\":1}" }],
            "usage": { "input_tokens": 900, "output_tokens": 60 }
        });
        let r = reply(&v).unwrap();
        assert_eq!(r.json["a"], 1);
        assert_eq!(r.input_tokens, 900);
        assert!(reply(&json!({ "stop_reason": "refusal", "content": [] })).is_err());
    }
}

/// 需要資料庫的測試（審查 P2-24、P2-25）：`scripts/test-db.sh up` 後設定 PINTT_TEST_DB；沒設定就略過。以 pintt_seo 角色執行。
#[cfg(test)]
pub(crate) mod db_tests {
    use super::*;
    use sqlx::Executor;

    /// 用到測試資料庫的測試共用（包含 social.rs 的）：它們會清空同幾張表，不能同時跑
    pub(crate) static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn pools() -> Option<(sqlx::PgPool, sqlx::PgPool, tokio::sync::MutexGuard<'static, ()>)> {
        let Some(url) = std::env::var("PINTT_TEST_DB").ok().filter(|u| !u.is_empty()) else {
            eprintln!("略過：沒有設定 PINTT_TEST_DB（見 scripts/test-db.sh）");
            return None;
        };
        assert!(url.contains("@127.0.0.1:") || url.contains("@localhost:"), "PINTT_TEST_DB 只能指向本機的測試資料庫");
        let guard = LOCK.lock().await;
        let owner = sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.expect("連線測試資料庫");
        let marked: bool = sqlx::query_scalar("SELECT to_regclass('meta.test_database') IS NOT NULL").fetch_one(&owner).await.unwrap();
        assert!(marked, "這個資料庫沒有 meta.test_database 記號表，不是 scripts/test-db.sh 建的測試資料庫，不執行");
        owner.execute("TRUNCATE seo.batches, seo.usage").await.unwrap();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .after_connect(|conn, _| Box::pin(async move { conn.execute("SET ROLE pintt_seo").await.map(|_| ()) }))
            .connect(&url)
            .await
            .unwrap();
        Some((pool, owner, guard))
    }

    const MODEL: &str = "claude-haiku-5-5";

    /// P2-24：用量入帳之後、標記匯入之前中止再重跑（或同一個批次被匯入兩次），帳上只有一筆
    async fn finish_batch(pool: &sqlx::PgPool, id: &str, purpose: &str, model: &str, requests: i64, input: i64, output: i64, partial: bool) -> Result<()> {
        if let Some(tx) = lock_open(pool, id).await? {
            batch_imported(tx, id, purpose, model, requests, input, output, partial).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn batch_usage_is_recorded_once() {
        let Some((pool, owner, _g)) = pools().await else { return };
        batch_opened(&pool, "msgbatch_1", "digest", MODEL, &[1, 2], 0.7, None).await.unwrap();
        // 2,000,000 個輸出 token，批次半價 = 0.5 美元
        finish_batch(&pool, "msgbatch_1", "digest", MODEL, 200, 0, 2_000_000, false).await.unwrap();
        let rows = || async {
            let r: (i64, f64) = sqlx::query_as("SELECT count(*), coalesce(sum(cost_usd), 0)::float8 FROM seo.usage").fetch_one(&owner).await.unwrap();
            r
        };
        assert_eq!(rows().await, (1, 0.5));
        // 模擬舊流程的中斷：用量已入帳，但批次還是「沒匯入」，下一輪整個重跑
        sqlx::query("UPDATE seo.batches SET imported_at = NULL").execute(&owner).await.unwrap();
        finish_batch(&pool, "msgbatch_1", "digest", MODEL, 200, 0, 2_000_000, false).await.unwrap();
        assert_eq!(rows().await, (1, 0.5), "重跑不會再記一筆");
        let (status, imported): (String, bool) = sqlx::query_as("SELECT status, imported_at IS NOT NULL FROM seo.batches").fetch_one(&owner).await.unwrap();
        assert_eq!((status.as_str(), imported), ("ended", true));
        // 即時呼叫（沒有批次 id）不受唯一限制影響，可以有很多筆
        for _ in 0..2 {
            sqlx::query("INSERT INTO seo.usage (purpose, model, input_tokens, output_tokens, cost_usd) VALUES ('quality', $1, 1, 1, 0.01)").bind(MODEL).execute(&pool).await.unwrap();
        }
        assert_eq!(rows().await.0, 3);
    }

    /// 送出的編號存下來，匯入時拿得回來；舊批次（沒有 custom_ids）從既有資料推
    #[tokio::test]
    async fn sent_ids_are_known_at_import() {
        let Some((pool, owner, _g)) = pools().await else { return };
        batch_opened(&pool, "msgbatch_new", "tag", MODEL, &[11, 12], 0.1, None).await.unwrap();
        assert_eq!(batch_sent(&pool, "msgbatch_new").await.unwrap().0, Sent::Ids([11, 12].into_iter().collect()));
        // 舊批次：審核是 0..筆數；推文重點的 meta 以文章 id 當鍵；標註只知道筆數
        sqlx::query(
            r#"INSERT INTO seo.batches (id, kind, model, requests, meta) VALUES
               ('old_review', 'review', 'm', 3, '[]'), ('old_digest', 'digest', 'm', 2, '{"7": 60, "9": 80}'), ('old_tag', 'tag', 'm', 200, NULL)"#,
        )
        .execute(&owner)
        .await
        .unwrap();
        assert_eq!(batch_sent(&pool, "old_review").await.unwrap().0, Sent::Ids([0, 1, 2].into_iter().collect()));
        assert_eq!(batch_sent(&pool, "old_digest").await.unwrap().0, Sent::Ids([7, 9].into_iter().collect()));
        assert_eq!(batch_sent(&pool, "old_tag").await.unwrap().0, Sent::Count(200));
        // 卡住的批次：標記、不釋放預留、可以寫通知（pintt_seo 的權限）
        sqlx::query("UPDATE seo.batches SET status = 'stuck', import_fails = 6 WHERE id = 'msgbatch_new'").execute(&pool).await.unwrap();
        assert!((reserved(&pool).await.unwrap() - 0.1).abs() < 1e-6, "卡住的批次還沒匯入，預留額還在");
        pintt_common::notify::enqueue(&pool, "alert", "alert.seo_batch_stuck", "測試", "測試", 4, &["warning"]).await.unwrap();
    }

    /// 後台結案（0082，以 pintt_admin 角色）：只有卡住或逾時兩天的可以結；以預留額入帳一次並釋放預留；結案後不擋新批次
    #[tokio::test]
    async fn admin_can_abandon_only_stuck_or_overdue_batches() {
        let Some((pool, owner, _g)) = pools().await else { return };
        let url = std::env::var("PINTT_TEST_DB").unwrap();
        let admin = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|conn, _| Box::pin(async move { conn.execute("SET ROLE pintt_admin").await.map(|_| ()) }))
            .connect(&url)
            .await
            .unwrap();
        let abandon = |id: &'static str| {
            let admin = admin.clone();
            async move { sqlx::query_scalar::<_, String>("SELECT seo.batch_abandon($1, 'admin:t')").bind(id).fetch_one(&admin).await.unwrap() }
        };
        batch_opened(&pool, "b_live", "tag", MODEL, &[1], 0.2, None).await.unwrap();
        batch_opened(&pool, "b_stuck", "tag", MODEL, &[2, 3], 0.3, None).await.unwrap();
        batch_opened(&pool, "b_old", "digest", MODEL, &[4], 0.1, None).await.unwrap();
        batch_opened(&pool, "b_done", "review", MODEL, &[0], 0.4, Some("[]")).await.unwrap();
        sqlx::query("UPDATE seo.batches SET status = 'stuck', import_fails = 6 WHERE id = 'b_stuck'").execute(&pool).await.unwrap();
        sqlx::query("UPDATE seo.batches SET created_at = now() - interval '3 days' WHERE id = 'b_old'").execute(&owner).await.unwrap();
        let tx = lock_open(&pool, "b_done").await.unwrap().unwrap();
        let close = abandon("b_done");
        tokio::pin!(close);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(200), &mut close).await.is_err());
        batch_imported(tx, "b_done", "review", MODEL, 1, 0, 2_000_000, false).await.unwrap();
        assert_eq!(close.await, "closed");
        // 後台角色不能直接改表
        assert!(sqlx::query("UPDATE seo.batches SET imported_at = now()").execute(&admin).await.is_err());
        assert_eq!(abandon("nope").await, "not_found");
        assert_eq!(abandon("b_live").await, "active");
        assert_eq!(abandon("b_done").await, "closed");
        assert!((reserved(&pool).await.unwrap() - 0.6).abs() < 1e-6);
        assert_eq!(abandon("b_stuck").await, "ok");
        assert_eq!(abandon("b_stuck").await, "closed", "按兩次只結一次");
        assert_eq!(abandon("b_old").await, "ok");
        // 預留只剩還在跑的那一批；入帳 = 匯入的 0.5 + 兩筆預留額 0.3、0.1，各一筆
        assert!((reserved(&pool).await.unwrap() - 0.2).abs() < 1e-6);
        let (n, sum): (i64, f64) = sqlx::query_as("SELECT count(*), sum(cost_usd)::float8 FROM seo.usage").fetch_one(&owner).await.unwrap();
        assert_eq!(n, 3);
        assert!((sum - 0.9).abs() < 1e-6, "{sum}");
        let (st, by, open): (String, Option<String>, bool) =
            sqlx::query_as("SELECT status, closed_by, imported_at IS NULL FROM seo.batches WHERE id = 'b_stuck'").fetch_one(&owner).await.unwrap();
        assert_eq!((st.as_str(), by.as_deref(), open), ("abandoned", Some("admin:t"), false));
        // 結案先完成：下載後拿不到批次鎖，不能套用或改回 stuck。
        assert!(lock_open(&pool, "b_stuck").await.unwrap().is_none());
        finish_batch(&pool, "b_stuck", "tag", MODEL, 2, 0, 2_000_000, false).await.unwrap();
        let (n, st): (i64, String) = sqlx::query_as("SELECT (SELECT count(*) FROM seo.usage), status FROM seo.batches WHERE id = 'b_stuck'").fetch_one(&owner).await.unwrap();
        assert_eq!((n, st.as_str()), (3, "abandoned"));
    }

    /// P2-25：餘額 1 美元、兩批各估 0.7：第一批還沒回來時第二批不能送；完成後按實際費用計算；失敗的釋放預留
    #[tokio::test]
    async fn open_batches_reserve_budget() {
        let Some((pool, _owner, _g)) = pools().await else { return };
        let cap = 1.0;
        let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
        assert!(near(budget_left_of(&pool, cap).await.unwrap(), 1.0));
        // 第一批：估 0.7，送出時預留
        assert!(0.7 <= budget_left_of(&pool, cap).await.unwrap());
        batch_opened(&pool, "msgbatch_a", "tag", MODEL, &[1, 2], 0.7, None).await.unwrap();
        let left = budget_left_of(&pool, cap).await.unwrap();
        assert!(near(left, 0.3), "{left}");
        // 第二批（另一種工作也一樣，共用同一個額度）：0.7 > 0.3，不能送
        assert!(0.7 > left, "前一批還沒回來，後一批不能用同一筆餘額");
        // 第一批完成，實際 0.5：預留釋放，改算實際費用
        finish_batch(&pool, "msgbatch_a", "tag", MODEL, 200, 0, 2_000_000, false).await.unwrap();
        assert!(near(budget_left_of(&pool, cap).await.unwrap(), 0.5));
        assert!(near(reserved(&pool).await.unwrap(), 0.0));
        // 再送一批估 0.4，結果整批失敗（沒有用量）：結案後預留釋放
        batch_opened(&pool, "msgbatch_b", "review", MODEL, &[0, 1, 2], 0.4, Some("[]")).await.unwrap();
        assert!(near(budget_left_of(&pool, cap).await.unwrap(), 0.1));
        finish_batch(&pool, "msgbatch_b", "review", MODEL, 0, 0, 0, true).await.unwrap();
        assert!(near(budget_left_of(&pool, cap).await.unwrap(), 0.5));
    }
}
