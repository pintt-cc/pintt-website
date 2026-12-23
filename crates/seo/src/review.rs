//! 話題審核（預設 Opus）：文章數達門檻的待審話題，每 CHUNK 個一包，每天一次用批次送出（半價），
//! 決定啟用（可改成通行名稱）、合併到既有話題、或拒絕。管理員改過的話題（locked）不再送審。

use crate::{claude, Ctx};
use anyhow::{Context, Result};
use pintt_common::topic_key::topic_key;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::HashMap;
use tracing::{info, warn};

const CHUNK: i64 = 40;
/// 每天最多送幾包（新話題很多時分好幾天做完）
const MAX_CHUNKS: usize = 20;
/// 估算一次審核費用用的 token 數
const EST_IN: i64 = 15_000;
const EST_OUT: i64 = 6_000;

const SYSTEM: &str = "你是 PinTT（PTT 文章備份網站）的話題編輯。網站會為每個「已啟用」話題產生一個公開頁面，集中所有談到它的文章，讓讀者和搜尋引擎找到有價值的話題頁。下面是自動標註產生的新話題（附文章數、別名和代表文章標題），以及每個話題可能重複的候選話題。請逐一決定：

- accept：值得成為獨立話題頁的具體對象（人物、作品、團體、品牌、公司、球隊、事件、地點、具名物品）。name 給台灣網友與新聞最常用的稱呼，可以修正原名稱，例如「台灣積體電路製造股份有限公司」→「台積電」、「美國職業籃球聯賽」→「NBA」、「中國國民黨」→「國民黨」、「唐納·川普」→「川普」、「臺北市」→「台北」；外國人名、作品用台灣通行的中文譯名，沒有通行譯名就用原文。kind 給正確的類別。
- merge：和候選話題中的某一個是同一個對象，只是寫法、全名簡稱或譯名不同。merge_into 填那個候選話題的 id。只有確定是同一個對象才合併：人物和他的公司、作品和它的續作或角色、球隊和球員、選舉和候選人都不算同一個。
- reject：太廣泛（例如 台灣、美國、中國、日本、AI、網路、政府、手機、遊戲、股市、疫苗），這種頁面會變成什麼文章都有的大雜燴；或不是專有名詞、名稱有誤、看不出是什麼。

每個話題都要回一筆決定（id 照抄）。merge 以外 merge_into 給 0。reason 用一句繁體中文說明理由。

bad_aliases：aliases 是自動標註累積的，可能混進錯的寫法。列出不是指這個對象的別名（別的人物、角色、作品的名字或暱稱，或太泛、會和別的東西混淆的詞，例如「月亮」「小兔」「111」），照原樣抄寫；都正確就給空陣列。合併時也一樣，錯的別名不會帶進目標話題。";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "decisions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer" },
                        "action": { "type": "string", "enum": ["accept", "merge", "reject"] },
                        "name": { "type": "string" },
                        "kind": { "type": "string", "enum": ["person", "name", "event", "place", "thing"] },
                        "merge_into": { "type": "integer" },
                        "bad_aliases": { "type": "array", "items": { "type": "string" } },
                        "reason": { "type": "string" }
                    },
                    "required": ["id", "action", "name", "kind", "merge_into", "bad_aliases", "reason"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["decisions"],
        "additionalProperties": false
    })
}

struct Pending {
    id: i64,
    name: String,
    kind: String,
    n: i64,
}

/// 一包要審的話題：送給模型的內容，以及套用結果時要用的資料
struct Chunk {
    pending: Vec<Pending>,
    allowed: HashMap<i64, Vec<i64>>,
    items: Vec<Value>,
}

/// 取下一包待審話題（文章數達門檻、沒被管理員鎖定、不在 seen 裡）
async fn next_chunk(ctx: &Ctx, min: i64, seen: &[i64]) -> Result<Option<Chunk>> {
    let pending: Vec<Pending> = sqlx::query(
        // 只算網站上還看得到的文章（被冷儲存搬走或不再公開的不算）
        "SELECT t.id, t.name, t.kind, count(*) AS n FROM seo.topics t JOIN seo.article_topics x ON x.topic_id = t.id
           JOIN pub.articles p ON p.id = x.article_id
          WHERE t.status = 'pending' AND NOT t.locked AND t.id <> ALL($2)
          GROUP BY t.id HAVING count(*) >= $1 ORDER BY count(*) DESC, t.id LIMIT $3",
    )
    .bind(min)
    .bind(seen)
    .bind(CHUNK)
    .fetch_all(&ctx.pool)
    .await?
    .iter()
    .map(|r| Pending { id: r.get("id"), name: r.get("name"), kind: r.get("kind"), n: r.get("n") })
    .collect();
    if pending.is_empty() {
        return Ok(None);
    }
    // 每個待審話題：別名、代表標題、可能重複的候選（名稱互相包含，或別名包含對方名稱）
    let mut items = Vec::new();
    let mut allowed: HashMap<i64, Vec<i64>> = HashMap::new();
    for p in &pending {
        let aliases: Vec<String> = sqlx::query_scalar("SELECT alias FROM seo.topic_aliases WHERE topic_id = $1 ORDER BY length(alias), alias LIMIT 40")
            .bind(p.id)
            .fetch_all(&ctx.pool)
            .await?;
        let titles: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT a.title FROM seo.article_topics x JOIN pub.articles a ON a.id = x.article_id
              WHERE x.topic_id = $1 ORDER BY a.net_push DESC LIMIT 3",
        )
        .bind(p.id)
        .fetch_all(&ctx.pool)
        .await?;
        let k = topic_key(&p.name);
        let cands: Vec<(i64, String, String, String, i64)> = sqlx::query_as(
            "SELECT c.id, c.name, c.kind, c.status, (SELECT count(*) FROM seo.article_topics x WHERE x.topic_id = c.id) AS n
               FROM seo.topics c
              WHERE c.status IN ('active', 'pending') AND c.id <> $1
                AND EXISTS (SELECT 1 FROM seo.topic_aliases a WHERE a.topic_id = c.id AND char_length(a.alias) >= 2
                              AND (position(a.alias IN $2) > 0 OR position($2 IN a.alias) > 0 OR a.alias = ANY($3)))
              ORDER BY (c.status = 'active') DESC, n DESC LIMIT 8",
        )
        .bind(p.id)
        .bind(&k)
        .bind(&aliases)
        .fetch_all(&ctx.pool)
        .await?;
        allowed.insert(p.id, cands.iter().map(|c| c.0).collect());
        items.push(json!({
            "id": p.id, "name": p.name, "kind": p.kind, "articles": p.n, "aliases": aliases,
            "titles": titles.into_iter().flatten().collect::<Vec<_>>(),
            "candidates": cands.iter().map(|(id, name, kind, status, n)| json!({ "id": id, "name": name, "kind": kind, "status": status, "articles": n })).collect::<Vec<_>>(),
        }));
    }
    Ok(Some(Chunk { pending, allowed, items }))
}

fn params(model: &str, items: &[Value]) -> Result<Value> {
    Ok(json!({
        "model": model,
        "max_tokens": 16000,
        // 說明每包都一樣：放進提示快取
        "system": [{ "type": "text", "text": SYSTEM, "cache_control": { "type": "ephemeral" } }],
        "output_config": { "effort": "medium", "format": { "type": "json_schema", "schema": schema() } },
        "messages": [{ "role": "user", "content": serde_json::to_string_pretty(&json!({ "topics": items }))? }]
    }))
}

/// 套用一包的審核結果；回傳處理了幾個話題
async fn apply_reply(ctx: &Ctx, pending: &[Pending], allowed: &HashMap<i64, Vec<i64>>, r: &claude::Reply) -> usize {
    let by = format!("claude:{}", r.model);
    let mut done = 0;
    for d in r.json["decisions"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let Some(p) = d["id"].as_i64().and_then(|id| pending.iter().find(|p| p.id == id)) else { continue };
        let reason: String = d["reason"].as_str().unwrap_or("").chars().take(300).collect();
        if let Err(e) = decide(ctx, p, d, &reason, &by, allowed.get(&p.id).map(Vec::as_slice).unwrap_or(&[])).await {
            warn!(topic = p.id, "套用審核結果失敗：{e:#}");
        } else {
            done += 1;
        }
    }
    done
}

/// 每天一次：把待審話題打包成批次送出（批次價格是即時呼叫的一半；審核不急，隔天生效就好）
pub async fn submit(ctx: &Ctx, key: &str) -> Result<()> {
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM seo.batches WHERE kind = 'review' AND (imported_at IS NULL OR created_at > now() - interval '20 hours'))",
    )
    .fetch_one(&ctx.pool)
    .await?;
    if open {
        return Ok(());
    }
    let s = ctx.live.get();
    let model = s.text("seo.review.model").to_string();
    let min = s.int("seo.topics.min_articles");
    let mut seen: Vec<i64> = Vec::new();
    let mut requests = Vec::new();
    let mut meta = Vec::new();
    let mut left = claude::budget_left(ctx).await?;
    let mut reserved = 0.0;
    for i in 0..MAX_CHUNKS {
        let est = claude::cost(&model, EST_IN, EST_OUT, true);
        if est > left {
            warn!("本月預算不足，這次少送幾包話題審核");
            break;
        }
        let Some(c) = next_chunk(ctx, min, &seen).await? else { break };
        seen.extend(c.pending.iter().map(|p| p.id));
        requests.push(json!({ "custom_id": format!("r{i}"), "params": params(&model, &c.items)? }));
        meta.push(json!({
            "pending": c.pending.iter().map(|p| json!({ "id": p.id, "name": p.name, "kind": p.kind, "n": p.n })).collect::<Vec<_>>(),
            "allowed": c.allowed.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
        }));
        left -= est;
        reserved += est;
    }
    if requests.is_empty() {
        return Ok(());
    }
    let id = claude::batch_create(ctx, key, &requests).await?;
    let sent: Vec<i64> = (0..requests.len() as i64).collect();
    claude::batch_opened(&ctx.pool, &id, "review", &model, &sent, reserved, Some(&Value::Array(meta).to_string())).await?;
    info!(batch = %id, chunks = requests.len(), topics = seen.len(), "已送出話題審核批次");
    Ok(())
}

/// 匯入結束的審核批次
pub async fn poll(ctx: &Ctx, key: &str) -> Result<()> {
    let open: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, model, meta::text FROM seo.batches WHERE kind = 'review' AND imported_at IS NULL ORDER BY created_at",
    )
    .fetch_all(&ctx.pool)
    .await?;
    for (id, model, meta) in open {
        let b = claude::batch_get(ctx, key, &id).await?;
        if b["processing_status"].as_str() != Some("ended") {
            continue;
        }
        let meta: Value = serde_json::from_str(meta.as_deref().unwrap_or("[]"))?;
        let url = b["results_url"].as_str().context("批次結束但沒有結果網址")?;
        // 結果不完整就不匯入、之後再試（見 claude::results_checked）
        let Some((batch_tx, lines, partial)) = claude::results_checked(ctx, key, &id, url, 'r').await? else { continue };
        let (mut done, mut failed, mut tin, mut tout, mut n) = (0usize, 0i64, 0i64, 0i64, 0i64);
        for (i, v) in lines {
            let Some(m) = usize::try_from(i).ok().and_then(|i| meta.get(i)) else { continue };
            n += 1;
            let r = match v["result"]["type"].as_str() {
                Some("succeeded") => claude::reply(&v["result"]["message"]),
                Some(t) => Err(anyhow::anyhow!("批次結果：{t}")),
                None => Err(anyhow::anyhow!("批次結果格式不對")),
            };
            let r = match r {
                Ok(r) => r,
                Err(e) => {
                    warn!(batch = %id, chunk = i, "話題審核失敗：{e:#}");
                    failed += 1;
                    continue;
                }
            };
            tin += r.input_tokens;
            tout += r.output_tokens;
            let pending: Vec<Pending> = m["pending"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
                .iter()
                .map(|p| Pending {
                    id: p["id"].as_i64().unwrap_or(0),
                    name: p["name"].as_str().unwrap_or("").to_string(),
                    kind: p["kind"].as_str().unwrap_or("").to_string(),
                    n: p["n"].as_i64().unwrap_or(0),
                })
                .collect();
            let allowed: HashMap<i64, Vec<i64>> = m["allowed"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .filter_map(|(k, v)| Some((k.parse().ok()?, v.as_array()?.iter().filter_map(Value::as_i64).collect())))
                        .collect()
                })
                .unwrap_or_default();
            done += apply_reply(ctx, &pending, &allowed, &r).await;
        }
        claude::batch_imported(batch_tx, &id, "review", &model, n, tin, tout, partial).await?;
        info!(batch = %id, done, failed, input_tokens = tin, output_tokens = tout, "話題審核完成");
    }
    Ok(())
}

async fn decide(ctx: &Ctx, p: &Pending, d: &Value, reason: &str, by: &str, allowed: &[i64]) -> Result<()> {
    let mut tx = ctx.pool.begin().await?;
    // 審核期間管理員可能已經處理過
    let still: bool = sqlx::query_scalar("SELECT status = 'pending' AND NOT locked FROM seo.topics WHERE id = $1")
        .bind(p.id)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(false);
    if !still {
        return Ok(());
    }
    // 錯的別名先刪掉（合併時就不會帶進目標話題）
    let bad: Vec<String> = d["bad_aliases"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    if !bad.is_empty() && d["action"].as_str() != Some("reject") {
        crate::topics::drop_aliases(&mut *tx, p.id, &bad, by).await?;
    }
    let mut action = d["action"].as_str().unwrap_or("").to_string();
    let mut into = d["merge_into"].as_i64().unwrap_or(0);
    let name = d["name"].as_str().unwrap_or("").trim().chars().take(60).collect::<String>();
    let kind = d["kind"].as_str().unwrap_or(&p.kind).to_string();
    if action == "accept" && !name.is_empty() && name != p.name {
        // 改名後撞到既有話題 = 其實是同一個
        let other: Option<(i64, String)> = sqlx::query_as(
            "SELECT t.id, t.status FROM seo.topic_aliases a JOIN seo.topics t ON t.id = a.topic_id WHERE a.alias = $1 AND t.id <> $2",
        )
        .bind(topic_key(&name))
        .bind(p.id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((oid, ost)) = other {
            if ost == "rejected" {
                action = "reject".into();
            } else {
                action = "merge".into();
                into = oid;
            }
        }
    }
    match action.as_str() {
        "accept" => {
            let final_name = if name.is_empty() { p.name.clone() } else { name };
            let clash: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM seo.topics WHERE name = $1 AND id <> $2)")
                .bind(&final_name)
                .bind(p.id)
                .fetch_one(&mut *tx)
                .await?;
            let final_name = if clash { p.name.clone() } else { final_name };
            sqlx::query(
                "UPDATE seo.topics SET status = 'active', name = $2, kind = $3, note = $4, decided_by = $5, decided_at = now() WHERE id = $1",
            )
            .bind(p.id)
            .bind(&final_name)
            .bind(&kind)
            .bind(reason)
            .bind(by)
            .execute(&mut *tx)
            .await?;
            sqlx::query("INSERT INTO seo.topic_aliases (alias, topic_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
                .bind(topic_key(&final_name))
                .bind(p.id)
                .execute(&mut *tx)
                .await?;
        }
        "merge" => {
            // 只接受候選清單裡的、或改名撞到的話題；目標必須還在（未合併、未拒絕）
            let ok: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM seo.topics WHERE id = $1 AND status IN ('active', 'pending'))")
                .bind(into)
                .fetch_one(&mut *tx)
                .await?;
            if !ok || into == p.id || (!allowed.contains(&into) && d["merge_into"].as_i64() == Some(into)) {
                return Ok(());
            }
            sqlx::query("SELECT seo.merge_topic($1, $2, $3, $4, false)")
                .bind(p.id)
                .bind(into)
                .bind(by)
                .bind(reason)
                .execute(&mut *tx)
                .await?;
        }
        "reject" => {
            sqlx::query("UPDATE seo.topics SET status = 'rejected', note = $2, decided_by = $3, decided_at = now() WHERE id = $1")
                .bind(p.id)
                .bind(reason)
                .bind(by)
                .execute(&mut *tx)
                .await?;
        }
        _ => return Ok(()),
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_strict() {
        let s = schema();
        assert_eq!(s["properties"]["decisions"]["items"]["additionalProperties"], false);
        assert!(SYSTEM.contains("merge_into"));
    }
}
