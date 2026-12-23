//! 每週品質抽查：從近 7 天的標註隨機抽 SAMPLE 篇，交給審核模型（預設 Opus）評分 1～5，
//! 記下問題與建議的話題，結果在後台「話題」頁。

use crate::{claude, tagger, topics, Ctx};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use tracing::{info, warn};

const SAMPLE: i64 = 30;
const EST_IN: i64 = 3_500;
const EST_OUT: i64 = 1_500;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "score": { "type": "integer" },
            "problems": { "type": "string" },
            "suggested": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "kind": { "type": "string", "enum": ["person", "name", "event", "place", "thing"] }
                    },
                    "required": ["name", "kind"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["score", "problems", "suggested"],
        "additionalProperties": false
    })
}

fn system() -> String {
    format!(
        "你是話題標註的品質審查員。下面是另一個模型拿到的標註規則，以及它對一篇 PTT 文章的標註結果。請依規則評分：\n\
         5 = 完全正確；4 = 小瑕疵（例如名稱不夠通行、排序不理想）；3 = 漏掉重要對象或多了不該有的詞；2 = 多處錯誤；1 = 大部分錯誤。\n\
         problems 用一兩句繁體中文具體指出問題（沒有問題就給空字串）；suggested 給你認為正確的完整話題清單（最多 6 個）。\n\n\
         ===== 標註規則 =====\n{}",
        tagger::SYSTEM
    )
}

/// 上次抽查超過 7 天才做
pub async fn weekly(ctx: &Ctx, key: &str) -> Result<()> {
    let last: Option<DateTime<Utc>> = sqlx::query_scalar("SELECT max(run_at) FROM seo.quality_checks").fetch_one(&ctx.pool).await?;
    if last.is_some_and(|t| Utc::now() - t < chrono::Duration::days(7)) {
        return Ok(());
    }
    let model = ctx.live.get().text("seo.review.model").to_string();
    if claude::cost(&model, EST_IN * SAMPLE, EST_OUT * SAMPLE, false) > claude::budget_left(ctx).await? {
        warn!("本月預算不足，略過品質抽查");
        return Ok(());
    }
    let rows: Vec<(i64, String, Option<String>, DateTime<Utc>, String, String)> = sqlx::query_as(
        "SELECT a.id, a.board, a.title, a.posted_ts, a.body, t.result::text FROM seo.tag_runs t JOIN pub.articles a ON a.id = t.article_id
          WHERE NOT t.trial AND t.error IS NULL AND t.created_at > now() - interval '7 days' ORDER BY random() LIMIT $1",
    )
    .bind(SAMPLE)
    .fetch_all(&ctx.pool)
    .await?;
    if rows.len() < 10 {
        return Ok(());
    }
    let run_at = Utc::now();
    let sys = system();
    let (mut n, mut sum) = (0i64, 0i64);
    for (id, board, title, posted, body, result) in rows {
        let user = format!("{}\n\n===== 標註結果 =====\n{result}", tagger::user_message(&board, title.as_deref().unwrap_or(""), posted, &body));
        let req = json!({
            "model": model,
            "max_tokens": 8000,
            "system": sys,
            "output_config": { "effort": "medium", "format": { "type": "json_schema", "schema": schema() } },
            "messages": [{ "role": "user", "content": user }]
        });
        let r = match claude::message(ctx, key, req).await.and_then(|v| claude::reply(&v)) {
            Ok(r) => r,
            Err(e) => {
                warn!(id, "品質抽查失敗：{e:#}");
                continue;
            }
        };
        claude::record(ctx, "quality", &r.model, 1, r.input_tokens, r.output_tokens, false).await?;
        let score = r.json["score"].as_i64().unwrap_or(3).clamp(1, 5);
        // 3 分以下：直接改用審核模型建議的標註（比 Haiku 準），也寫回標註紀錄，之後重新掛話題時不會變回去
        let suggested = r.json["suggested"].as_array().cloned().unwrap_or_default();
        let applied = score <= 3 && !suggested.is_empty();
        if applied {
            let entities: Vec<Value> = suggested
                .iter()
                .map(|e| json!({ "kind": e["kind"], "name": e["name"], "aliases": [] }))
                .collect();
            let event = sqlx::query_scalar::<_, Option<String>>("SELECT (result->'event')::text FROM seo.tag_runs WHERE article_id = $1 AND NOT trial")
                .bind(id)
                .fetch_optional(&ctx.pool)
                .await?
                .flatten()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .unwrap_or(json!({ "name": "", "date": "" }));
            let fixed = json!({ "entities": entities, "event": event });
            topics::apply(ctx, id, &fixed).await?;
            sqlx::query("UPDATE seo.tag_runs SET result = $2::text::jsonb, model = $3 WHERE article_id = $1 AND NOT trial")
                .bind(id)
                .bind(fixed.to_string())
                .bind(format!("{} (quality)", r.model))
                .execute(&ctx.pool)
                .await?;
        }
        sqlx::query("INSERT INTO seo.quality_checks (run_at, article_id, score, problems, suggested, applied) VALUES ($1, $2, $3, $4, $5::jsonb, $6)")
            .bind(run_at)
            .bind(id)
            .bind(score as i16)
            .bind(r.json["problems"].as_str().unwrap_or("").chars().take(500).collect::<String>())
            .bind(r.json["suggested"].to_string())
            .bind(applied)
            .execute(&ctx.pool)
            .await?;
        n += 1;
        sum += score;
    }
    if n > 0 {
        info!(n, avg = sum as f64 / n as f64, "品質抽查完成");
    }
    Ok(())
}
