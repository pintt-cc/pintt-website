//! 推文重點（文章頁的「鄉民怎麼說」）：Claude 整理爆文推文裡的主要看法。
//!
//! - 公開文章、發文超過 6 小時（推文大致定型）、推文數達到門檻（seo.digest.min_pushes，不限爆文）；每篇只做一次
//! - 用批次（半價）；模型同話題標註（seo.tagger.model）；受每月預算限制
//! - 不把推文者的 ID 送給模型（只送「推／噓／→」與內容）；已遮蔽的推文不送
//! - 結果存 seo.push_digests，公開站經 pub.push_digests 讀（文章下架就不顯示）

use crate::{claude, Ctx};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use tracing::{info, warn};

/// 一批最多幾篇
const BATCH_SIZE: i64 = 200;
/// 一篇最多送幾則推文（超過的：前 200 則全送，其餘平均抽 100 則）
const MAX_PUSHES: usize = 300;
const HEAD: usize = 200;
/// 沒被遮蔽的推文至少要有幾則才整理（門檻另見設定 seo.digest.min_pushes）
const MIN_PUSHES: i64 = 30;
/// 估計每篇用量（token）：預算檢查用
const EST_IN: i64 = 6000;
const EST_OUT: i64 = 600;

pub const SYSTEM: &str = "你是 PTT 推文的整理員。使用者會給你一篇 PTT 文章的標題、內文開頭，以及文章底下的推文（鄉民的回應）。\
請讀完推文，整理出「鄉民怎麼看這件事」，網站會把你的整理放在文章頁，讓沒時間看完幾百則推文的讀者快速掌握討論的樣貌。

推文格式：每行一則，開頭的「推」表示贊同或支持、「噓」表示反對或不滿、「→」是中性的補充。同一個人常把一句話分成好幾行推。

輸出規則：
1. summary：用一兩句話（80 字以內）說明整體的討論氣氛與最主要的反應。寫給沒看過推文的人看，直接講重點，不要用「鄉民們」「推文中」這類開頭。
2. views：2 到 4 個主要看法，依出現的多寡排序。每個看法有
   - label：6 個字以內的短標籤（例如「支持判決」「質疑動機」「歪樓聊吃的」）
   - text：一句話（50 字以內）用你自己的話說明這種看法的內容，不要照抄推文原句
   - share：這種看法大約佔多少，只能是「多數」「不少」「少數」其中之一

必須遵守：
- 只根據推文內容整理，不要加入你自己的意見、評論或推文裡沒有的事實。比分、數字、日期、「誰做了什麼」這類具體事實，推文與內文裡沒有明確寫到就不要寫。
- 推文裡對特定人的指控、謠言、人身攻擊，不要寫成事實；真的需要提到時寫成「有人認為…」「有人質疑…」。不要重述辱罵、歧視（包括對地區、族群、性別的貶低）、性騷擾或洩漏個人資料的內容。
- 不要提到任何推文者的帳號或暱稱。
- 推文幾乎都是「推」「簽到」「前排」這類沒有內容的字、整理不出看法時，views 給空陣列，summary 照實寫（例如「多為簽到與附和，沒有明顯的討論」）。
- 全部用繁體中文（台灣用語）。人名、團體、作品名稱照推文與文章裡的寫法。
- 立場要中立：正反意見都有時都要呈現，不要只寫多數的一方。";

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "views"],
        "properties": {
            "summary": { "type": "string" },
            "views": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["label", "text", "share"],
                    "properties": {
                        "label": { "type": "string" },
                        "text": { "type": "string" },
                        "share": { "type": "string", "enum": ["多數", "不少", "少數"] }
                    }
                }
            }
        }
    })
}

/// 挑要送的推文：不超過 MAX_PUSHES 則就全送；超過時前 HEAD 則全送，其餘平均抽樣
pub fn sample<T: Clone>(all: &[T]) -> Vec<T> {
    if all.len() <= MAX_PUSHES {
        return all.to_vec();
    }
    let mut out: Vec<T> = all[..HEAD].to_vec();
    let rest = &all[HEAD..];
    let want = MAX_PUSHES - HEAD;
    out.extend((0..want).map(|i| rest[i * rest.len() / want].clone()));
    out
}

pub fn user_message(board: &str, title: &str, body: &str, pushes: &[(String, String)], total: usize) -> String {
    let lead: String = crate::tagger::clean_body(body).chars().take(600).collect();
    let mut s = format!("看板：{board}\n標題：{title}\n\n===== 內文開頭 =====\n{lead}\n\n===== 推文（共 {total} 則");
    if pushes.len() < total {
        s.push_str(&format!("，以下是其中 {} 則", pushes.len()));
    }
    s.push_str("） =====\n");
    for (tag, content) in pushes {
        let c: String = content.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
        s.push_str(tag);
        s.push(' ');
        s.push_str(&c);
        s.push('\n');
    }
    s
}

pub fn request(model: &str, user: &str) -> Value {
    json!({
        "model": model,
        "max_tokens": 2000,
        "system": [{ "type": "text", "text": SYSTEM, "cache_control": { "type": "ephemeral" } }],
        "output_config": { "effort": "low", "format": { "type": "json_schema", "schema": schema() } },
        "messages": [{ "role": "user", "content": user }]
    })
}

/// 模型的結果整理成要存的樣子：限制長度與數量；整理不出東西（沒有 summary）回 None
pub fn tidy(v: &Value) -> Option<Value> {
    let cut = |s: &str, n: usize| s.trim().chars().take(n).collect::<String>();
    let summary = cut(v["summary"].as_str()?, 160);
    if summary.is_empty() {
        return None;
    }
    let views: Vec<Value> = v["views"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let (label, text) = (cut(x["label"].as_str()?, 12), cut(x["text"].as_str()?, 100));
                    let share = x["share"].as_str().filter(|s| ["多數", "不少", "少數"].contains(s)).unwrap_or("不少");
                    (!label.is_empty() && !text.is_empty()).then(|| json!({ "label": label, "text": text, "share": share }))
                })
                .take(4)
                .collect()
        })
        .unwrap_or_default();
    // 不存推文原句（試跑時模型引用過辱罵的推文）：只留整理過的總結與看法
    Some(json!({ "summary": summary, "views": views }))
}

/// 送出一批還沒整理的爆文
pub async fn submit(ctx: &Ctx, key: &str) -> Result<()> {
    if !ctx.live.get().bool("seo.digest.enabled") {
        return Ok(());
    }
    let open: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM seo.batches WHERE kind = 'digest' AND imported_at IS NULL)")
        .fetch_one(&ctx.pool)
        .await?;
    if open {
        return Ok(());
    }
    let model = ctx.live.get().text("seo.tagger.model").to_string();
    // 僅處理近期非回填文章；失敗的隔一天再試。
    let rows: Vec<(i64, String, Option<String>, String)> = sqlx::query_as(
        "SELECT a.id, a.board, a.title, a.body FROM pub.articles a
          WHERE a.posted_ts < now() - interval '6 hours'
            AND a.posted_ts > now() - make_interval(days => $2::int)
            AND a.push_up + a.push_down + a.push_arrow >= $3
            AND NOT EXISTS (SELECT 1 FROM seo.article_state s WHERE s.id = a.id AND s.backfilled)
            AND NOT EXISTS (SELECT 1 FROM seo.push_digests d WHERE d.article_id = a.id
                              AND (d.error IS NULL OR d.created_at > now() - interval '1 day'))
            AND (SELECT count(*) FROM pub.pushes p WHERE p.article_id = a.id AND NOT p.masked) >= $4
          ORDER BY a.posted_ts DESC LIMIT $1",
    )
    .bind(BATCH_SIZE)
    .bind(crate::AI_ARTICLE_AGE_DAYS)
    .bind(ctx.live.get().int("seo.digest.min_pushes") as i32)
    .bind(MIN_PUSHES)
    .fetch_all(&ctx.pool)
    .await?;
    if rows.is_empty() {
        return Ok(());
    }
    let est = claude::cost(&model, EST_IN * rows.len() as i64, EST_OUT * rows.len() as i64, true);
    let left = claude::budget_left(ctx).await?;
    if est > left {
        warn!(est, left, "本月預算不足，暫停送出推文重點批次");
        return Ok(());
    }
    let mut requests = Vec::with_capacity(rows.len());
    let mut counts = serde_json::Map::new();
    for (id, board, title, body) in &rows {
        let pushes: Vec<(String, String)> = sqlx::query_as(
            "SELECT tag, content FROM pub.pushes WHERE article_id = $1 AND NOT masked AND content IS NOT NULL ORDER BY ord LIMIT 5000",
        )
        .bind(id)
        .fetch_all(&ctx.pool)
        .await?;
        let user = user_message(board, title.as_deref().unwrap_or(""), body, &sample(&pushes), pushes.len());
        counts.insert(id.to_string(), json!(pushes.len()));
        requests.push(json!({ "custom_id": format!("d{id}"), "params": request(&model, &user) }));
    }
    let id = claude::batch_create(ctx, key, &requests).await?;
    let sent: Vec<i64> = rows.iter().map(|r| r.0).collect();
    claude::batch_opened(&ctx.pool, &id, "digest", &model, &sent, est, Some(&Value::Object(counts).to_string())).await?;
    info!(batch = %id, n = rows.len(), "已送出推文重點批次");
    Ok(())
}

/// 檢查進行中的批次，結束的就下載結果存起來
pub async fn poll(ctx: &Ctx, key: &str) -> Result<()> {
    let open: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT id, model, meta::text FROM seo.batches WHERE kind = 'digest' AND imported_at IS NULL ORDER BY created_at")
            .fetch_all(&ctx.pool)
            .await?;
    for (id, model, meta) in open {
        let meta: Option<Value> = meta.and_then(|m| serde_json::from_str(&m).ok());
        let b = claude::batch_get(ctx, key, &id).await?;
        if b["processing_status"].as_str() != Some("ended") {
            continue;
        }
        let url = b["results_url"].as_str().context("批次結束但沒有結果網址")?;
        // 結果不完整（下載中斷、缺行、重複）就不匯入，留著批次之後再試，不會把缺的文章重送一次付費批次
        let Some((batch_tx, lines, partial)) = claude::results_checked(ctx, key, &id, url, 'd').await? else { continue };
        let (mut ok, mut failed, mut tin, mut tout) = (0i64, 0i64, 0i64, 0i64);
        for (aid, v) in lines {
            let r = match v["result"]["type"].as_str() {
                Some("succeeded") => claude::reply(&v["result"]["message"]),
                Some(t) => Err(anyhow::anyhow!("批次結果：{t} {}", v["result"]["error"]["type"].as_str().unwrap_or(""))),
                None => Err(anyhow::anyhow!("批次結果格式不對")),
            };
            let (digest, err) = match &r {
                Ok(t) => {
                    tin += t.input_tokens;
                    tout += t.output_tokens;
                    match tidy(&t.json) {
                        Some(d) => (Some(d), None),
                        None => (None, Some("整理不出內容".to_string())),
                    }
                }
                Err(e) => (None, Some(format!("{e:#}"))),
            };
            if digest.is_some() { ok += 1 } else { failed += 1 }
            let n = meta.as_ref().and_then(|m| m[aid.to_string()].as_i64()).unwrap_or(0) as i32;
            sqlx::query(
                "INSERT INTO seo.push_digests (article_id, digest, model, pushes, error) VALUES ($1, $2::jsonb, $3, $4, $5)
                 ON CONFLICT (article_id) DO UPDATE SET digest = $2::jsonb, model = $3, pushes = $4, error = $5, created_at = now()",
            )
            .bind(aid)
            .bind(digest.map(|d| d.to_string()))
            .bind(&model)
            .bind(n)
            .bind(err)
            .execute(&ctx.pool)
            .await?;
        }
        claude::batch_imported(batch_tx, &id, "digest", &model, ok + failed, tin, tout, partial).await?;
        info!(batch = %id, ok, failed, input_tokens = tin, output_tokens = tout, "已匯入推文重點批次");
    }
    Ok(())
}

/// 試跑：挑最近 n 篇符合條件的爆文直接呼叫模型（不用批次、不存結果），把整理結果印出來看品質
pub async fn trial(ctx: &Ctx, n: i64) -> Result<()> {
    let key = claude::api_key(ctx).await?.context("還沒設定 Anthropic API Key")?;
    let model = ctx.live.get().text("seo.tagger.model").to_string();
    let rows: Vec<(i64, String, Option<String>, String)> = sqlx::query_as(
        "SELECT a.id, a.board, a.title, a.body FROM pub.articles a
          WHERE a.hot AND a.posted_ts < now() - interval '6 hours' AND a.posted_ts > now() - interval '3 days'
            AND (SELECT count(*) FROM pub.pushes p WHERE p.article_id = a.id AND NOT p.masked) >= $2
          ORDER BY random() LIMIT $1",
    )
    .bind(n)
    .bind(MIN_PUSHES)
    .fetch_all(&ctx.pool)
    .await?;
    let (mut tin, mut tout) = (0i64, 0i64);
    for (id, board, title, body) in &rows {
        let pushes: Vec<(String, String)> = sqlx::query_as(
            "SELECT tag, content FROM pub.pushes WHERE article_id = $1 AND NOT masked AND content IS NOT NULL ORDER BY ord LIMIT 5000",
        )
        .bind(id)
        .fetch_all(&ctx.pool)
        .await?;
        let title = title.as_deref().unwrap_or("");
        let user = user_message(board, title, body, &sample(&pushes), pushes.len());
        match claude::message(ctx, &key, request(&model, &user)).await.and_then(|v| claude::reply(&v)) {
            Ok(t) => {
                tin += t.input_tokens;
                tout += t.output_tokens;
                println!("\n=== {board} {title}（{} 則推文；輸入 {}、輸出 {} token）", pushes.len(), t.input_tokens, t.output_tokens);
                println!("{}", serde_json::to_string_pretty(&tidy(&t.json).unwrap_or(Value::Null))?);
            }
            Err(e) => println!("\n=== {board} {title}：失敗 {e:#}"),
        }
    }
    claude::record(ctx, "digest-trial", &model, rows.len() as i64, tin, tout, false).await?;
    println!("\n共 {} 篇，費用約 {:.4} 美元", rows.len(), claude::cost(&model, tin, tout, false));
    Ok(())
}

/// 清掉文章已經不在伺服器上的重點
pub async fn prune_gone(ctx: &Ctx) -> Result<u64> {
    Ok(sqlx::query("DELETE FROM seo.push_digests d WHERE NOT EXISTS (SELECT 1 FROM seo.article_state s WHERE s.id = d.article_id)")
        .execute(&ctx.pool)
        .await?
        .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_head_then_evenly() {
        let all: Vec<usize> = (0..1000).collect();
        let s = sample(&all);
        assert_eq!(s.len(), MAX_PUSHES);
        assert_eq!(&s[..HEAD], &all[..HEAD]);
        assert!(s[HEAD] == HEAD && *s.last().unwrap() > 990);
        assert_eq!(sample(&all[..50]).len(), 50);
    }

    #[test]
    fn tidy_limits_and_rejects_empty() {
        let v = json!({ "summary": " 多數支持 ", "views": [
            { "label": "支持", "text": "覺得判得好", "share": "多數" },
            { "label": "", "text": "空標籤不要", "share": "少數" },
            { "label": "質疑", "text": "怕被濫用", "share": "亂填" }
        ], "quotes": ["模型多給的欄位不存"] });
        let t = tidy(&v).unwrap();
        assert_eq!(t["summary"], "多數支持");
        assert_eq!(t["views"].as_array().unwrap().len(), 2);
        assert_eq!(t["views"][1]["share"], "不少");
        assert!(t.get("quotes").is_none());
        assert!(tidy(&json!({ "summary": "  ", "views": [] })).is_none());
    }

    #[test]
    fn message_has_no_user_ids() {
        let m = user_message("Gossiping", "[新聞] 測試", "內文", &[("推".into(), "說得  好".into())], 5);
        assert!(m.contains("推 說得 好") && m.contains("共 5 則，以下是其中 1 則"));
        assert_eq!(request("m", &m)["system"][0]["cache_control"]["type"], "ephemeral");
    }
}
