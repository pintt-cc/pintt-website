//! 一次性別名清理（`pintt-seo audit-aliases [上限]`）：舊的合併規則會讓一個錯的別名把不相干的對象一路併進來，
//! 已啟用話題的別名清單請審核模型（預設 Opus）逐一檢查，刪掉錯的，再用保存的標註結果重新掛受影響的文章。
//! 查過的話題記在 seo.alias_audits，重跑會跳過；管理員鎖定的話題不動。

use crate::{claude, topics, Ctx};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use tracing::{info, warn};

const CHUNK: i64 = 20;
const EST_IN: i64 = 12_000;
const EST_OUT: i64 = 6_000;

const SYSTEM: &str = "你是 PinTT（PTT 文章備份網站）的話題編輯。每個話題的別名是自動標註累積的，可能混進錯的寫法，例如把別的人物或角色的暱稱、同名但不同的作品、或「月亮」「小兔」「111」這種太泛、會和別的東西混淆的詞，記到這個話題底下。網站會用別名把文章掛到話題上，錯的別名會讓不相干的文章跑進來。

下面每個話題附名稱、類別、目前所有別名，和幾篇代表文章的標題。請逐一列出 bad_aliases：不是指這個對象的別名，照原樣抄寫。這個對象常見的暱稱、簡稱、外文或原文名稱、譯名的不同寫法都要保留。都正確就給空陣列。每個話題都要回一筆，id 和 name 照抄輸入裡的值。";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "topics": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer" },
                        "name": { "type": "string" },
                        "bad_aliases": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["id", "name", "bad_aliases"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["topics"],
        "additionalProperties": false
    })
}

pub async fn run(ctx: Arc<Ctx>, limit: i64) -> Result<()> {
    let Some(key) = claude::api_key(&ctx).await? else { anyhow::bail!("還沒設定 Anthropic API Key") };
    let model = ctx.live.get().text("seo.review.model").to_string();
    let by = format!("audit:{model}");
    let mut done = 0i64;
    let mut removed = 0usize;
    let mut affected: HashSet<i64> = HashSet::new();
    while done < limit {
        if claude::cost(&model, EST_IN, EST_OUT, false) > claude::budget_left(&ctx).await? {
            warn!("本月預算不足，停止別名清理");
            break;
        }
        // 別名多的先查（被一路併錯的話題別名最多）
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT t.id, t.name, t.kind FROM seo.topics t
              WHERE t.status = 'active' AND NOT t.locked
                AND NOT EXISTS (SELECT 1 FROM seo.alias_audits x WHERE x.topic_id = t.id)
                AND (SELECT count(*) FROM seo.topic_aliases a WHERE a.topic_id = t.id) >= 3
              ORDER BY (SELECT count(*) FROM seo.topic_aliases a WHERE a.topic_id = t.id) DESC, t.id
              LIMIT $1",
        )
        .bind(CHUNK.min(limit - done))
        .fetch_all(&ctx.pool)
        .await?;
        if rows.is_empty() {
            break;
        }
        let mut items = Vec::new();
        for (id, name, kind) in &rows {
            let aliases: Vec<String> = sqlx::query_scalar("SELECT alias FROM seo.topic_aliases WHERE topic_id = $1 ORDER BY alias LIMIT 120")
                .bind(id)
                .fetch_all(&ctx.pool)
                .await?;
            let titles: Vec<Option<String>> = sqlx::query_scalar(
                "SELECT a.title FROM seo.article_topics x JOIN pub.articles a ON a.id = x.article_id
                  WHERE x.topic_id = $1 ORDER BY a.net_push DESC LIMIT 5",
            )
            .bind(id)
            .fetch_all(&ctx.pool)
            .await?;
            items.push(json!({ "id": id, "name": name, "kind": kind, "aliases": aliases,
                               "titles": titles.into_iter().flatten().collect::<Vec<_>>() }));
        }
        let req = json!({
            "model": model,
            "max_tokens": 16000,
            "system": SYSTEM,
            "output_config": { "effort": "medium", "format": { "type": "json_schema", "schema": schema() } },
            "messages": [{ "role": "user", "content": serde_json::to_string_pretty(&json!({ "topics": items }))? }]
        });
        let r = claude::reply(&claude::message(&ctx, &key, req).await?)?;
        claude::record(&ctx, "audit", &r.model, 1, r.input_tokens, r.output_tokens, false).await?;
        let mut missing = 0;
        for (id, name, _) in &rows {
            // 先用 id 對，對不到再用名稱；都沒有：不記錄為已檢查，下次重跑會再送
            let arr = r.json["topics"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let Some(item) = arr.iter().find(|x| x["id"].as_i64() == Some(*id)).or_else(|| arr.iter().find(|x| x["name"].as_str() == Some(name.as_str()))) else {
                missing += 1;
                continue;
            };
            let bad: Vec<String> = item["bad_aliases"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let mut tx = ctx.pool.begin().await?;
            let gone = topics::drop_aliases(&mut *tx, *id, &bad, &by).await?;
            sqlx::query("INSERT INTO seo.alias_audits (topic_id, removed) VALUES ($1, $2) ON CONFLICT DO NOTHING")
                .bind(id)
                .bind(&gone)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            if !gone.is_empty() {
                removed += gone.len();
                affected.insert(*id);
            }
        }
        done += rows.len() as i64;
        if missing > 0 {
            warn!(missing, "審核模型的回覆漏了部分話題，下次重跑再送");
        }
        if missing == rows.len() {
            let got: Vec<String> = r.json["topics"].as_array().map(|a| a.iter().map(|x| format!("{}:{}", x["id"], x["name"])).collect()).unwrap_or_default();
            warn!(got = ?got, "整批都沒對上，停止");
            break;
        }
        info!(done, removed, "別名清理進度");
    }
    // 受影響話題的文章用保存的標註結果重新掛（錯的別名拿掉後，原本被併錯的對象會變成自己的待審話題）
    // 包含之前幾輪刪過別名的話題（重跑時也補上次沒做完的重新掛）
    let _ = &affected;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT x.article_id FROM seo.article_topics x JOIN seo.alias_audits a ON a.topic_id = x.topic_id
          WHERE cardinality(a.removed) > 0",
    )
    .fetch_all(&ctx.pool)
    .await?;
    let n = topics::relink(&ctx, &ids).await?;
    info!(topics = done, removed, relinked = n, "別名清理完成");
    Ok(())
}
