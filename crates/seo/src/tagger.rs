//! 話題標註：把公開文章交給 Claude（預設 Haiku），抽出有意義的專有名詞（人名、名稱、事件、地點、物品），
//! 以及文章在討論的具體事件。
//!
//! - 正式運作用 Message Batches（半價，通常 1 小時內完成）：每輪最多送 BATCH_SIZE 篇，新文章優先，舊文章逐批補齊。
//! - 只送標題、看板、發文時間與內文；發信站、簽名檔、引述者帳號都先拿掉，推文不送。
//! - `pintt-seo trial` 試跑：直接呼叫（不等批次），結果標成 trial，不套用到話題字典。

use crate::{claude, topics, Ctx};
use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset, Utc};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tracing::{info, warn};

/// 內文最多送幾個字（PTT 文章平均約 800 字，九成在 1,500 字以內；超過的長文只送前段）
const MAX_BODY_CHARS: usize = 6000;

pub const SYSTEM: &str = "你是 PTT 文章的主題標註員。讀完文章後，列出文章真正在談的「有意義的專有名詞」，網站會用它們建立話題頁，把談同一個對象的文章集中在一起。

只收這五類：
- person：人名（政治人物、藝人、運動員、網紅、作品裡的角色）
- name：專有名稱（動畫、漫畫、電影、影集、遊戲、歌曲等作品；團體、樂團、品牌、公司、政黨、機構、球隊、節目）
- event：有名稱的事件或活動（選舉、賽事、颱風、展覽、演唱會、抗議行動、事故）
- place：具體地點（國家、城市、行政區、景點、場館、車站）
- thing：具名的物品或產品（手機型號、車款、遊戲主機、藥品、法案）

規則：
1. name 用台灣網友和新聞最常用的稱呼，不用公司登記全名或冗長的正式全稱，也不要只寫會和別的東西混淆的片段。例如：寫「台積電」不寫「台灣積體電路製造股份有限公司」，寫「NBA」不寫「美國職業籃球聯賽」，寫「國民黨」「民進黨」「民眾黨」，寫「川普」不寫「唐納·川普」，寫「台北」不寫「臺北市」，寫「黃金神威」不寫「黃金」，寫「柯文哲」不寫「柯P」，寫「大谷翔平」不寫「大谷」。外國人名、作品名用台灣通行的中文譯名；沒有通行譯名就用原文。一律用繁體中文的「台」。
2. aliases 放這個對象其他常見的寫法（暱稱、簡稱、外文或原文名稱），沒有就給空陣列。只放確定是指同一個對象的寫法，不確定就不要放；文章裡的暱稱如果不確定是誰，不要猜成某個人物或角色。
3. 不收泛稱或普通名詞（例如：台女、肥宅、政府、手機、列車、夏季、放送、先行、網友、八卦），不收 PTT 本身、看板名稱、發文者與推文者的帳號，也不收只是順帶一提、和文章主旨無關的詞。
4. 依和文章主旨的關聯程度排序，最多 6 個。文章沒有談到任何具體對象就給空陣列。
5. event 欄位：只有文章在報導或討論一件有新聞性、會有許多人討論的具體事件時才填，例如選舉、重大政策或判決、社會運動、重大意外或犯罪、天災、企業重大消息、重要賽事的冠軍或重大爭議。給這件事的簡短名稱（15 字以內），名稱要概括整件事而不是這篇文章的切入角度，讓談同一件事的不同文章得到相同名稱：例如各縣市長、議員選舉的文章都寫「2026 九合一地方選舉」，不要寫成「台北市長選舉」「雲林縣長選舉驗票」。另給發生日期（YYYY-MM-DD，不確定就空字串）。以下不算事件，name 和 date 都給空字串：閒聊、問卦、心得、推薦、作品或商品情報、直播表、例行比賽的單場戰報、每日盤後討論。
6. 只根據文章內容判斷，不要補充文章沒提到的東西。";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "entities": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "kind": { "type": "string", "enum": ["person", "name", "event", "place", "thing"] },
                        "aliases": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["name", "kind", "aliases"],
                    "additionalProperties": false
                }
            },
            "event": {
                "type": "object",
                "properties": { "name": { "type": "string" }, "date": { "type": "string" } },
                "required": ["name", "date"],
                "additionalProperties": false
            }
        },
        "required": ["entities", "event"],
        "additionalProperties": false
    })
}

/// 內文只留正文：發信站、文章網址、編輯紀錄、引述者那一行、簽名檔都拿掉；太長就截斷並註明
pub fn clean_body(body: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in body.lines() {
        let t = line.trim_start();
        if t.starts_with("※ 發信站") || t.starts_with("※ 文章網址") {
            break;
        }
        if t.starts_with("※ 引述") || t.starts_with("※ 編輯") {
            continue;
        }
        lines.push(line);
    }
    // 簽名檔：最後一個單獨的「--」之後
    if let Some(i) = lines.iter().rposition(|l| l.trim_end() == "--") {
        lines.truncate(i);
    }
    let s = lines.join("\n");
    let s = s.trim();
    if s.chars().count() > MAX_BODY_CHARS {
        s.chars().take(MAX_BODY_CHARS).collect::<String>() + "\n（以下省略）"
    } else {
        s.to_string()
    }
}

/// 字典裡可能相關的既有話題（標題、內文前段出現它們的別名），附在文章後面，讓標註沿用字典裡的名稱
pub fn with_hints(user: String, hints: &[String]) -> String {
    if hints.is_empty() {
        return user;
    }
    format!("{user}\n\n===== 參考 =====\n網站字典裡已有這些話題，文章確實談到時請用這裡的名稱；文章沒有談到的不要列：{}", hints.join("、"))
}

/// 找出標題與內文前段提到的已啟用話題（不呼叫模型）
pub fn hints_for(title: &str, body: &str, aliases: &[(String, i64)], names: &std::collections::HashMap<i64, String>) -> Vec<String> {
    let head: String = clean_body(body).chars().take(3000).collect();
    topics::match_title(&format!("{title}\n{head}"), aliases).into_iter().filter_map(|id| names.get(&id).cloned()).collect()
}

pub fn user_message(board: &str, title: &str, posted: DateTime<Utc>, body: &str) -> String {
    let tw = FixedOffset::east_opt(8 * 3600).unwrap();
    format!(
        "看板：{board}\n標題：{title}\n發文時間：{}\n\n{}",
        posted.with_timezone(&tw).format("%Y-%m-%d %H:%M"),
        clean_body(body)
    )
}

/// 試跑時同時送出幾個請求
const CONCURRENCY: usize = 4;
/// 每個批次最多幾篇
const BATCH_SIZE: i64 = 5000;
/// 估算批次費用用的平均 token 數（試跑實測：輸入約 2,150、輸出約 420）
const EST_IN: i64 = 2300;
const EST_OUT: i64 = 500;

pub fn request(model: &str, user: &str, thinking: bool) -> Value {
    let mut req = json!({
        "model": model,
        "max_tokens": 2000,
        // 說明是每篇都一樣的前綴：放進提示快取，之後每篇只付一成的價錢（Haiku 5.5 至少 512 token 才會快取）
        "system": [{ "type": "text", "text": SYSTEM, "cache_control": { "type": "ephemeral" } }],
        "output_config": { "effort": "low", "format": { "type": "json_schema", "schema": schema() } },
        "messages": [{ "role": "user", "content": user }]
    });
    // 關掉思考可以省下大部分輸出 token，但試跑顯示品質較差（Haiku 5.5 在 effort high 以下才允許關閉）
    if !thinking {
        req["thinking"] = json!({ "type": "disabled" });
    }
    req
}

/// 標註結果最多 6 個話題
pub fn tidy(mut v: Value) -> Value {
    if let Some(list) = v["entities"].as_array_mut() {
        list.truncate(6);
    }
    v
}

async fn save(ctx: &Ctx, id: i64, model: &str, trial: bool, r: &Result<claude::Reply>) -> Result<()> {
    let (result, inp, out, err) = match r {
        Ok(t) => (Some(tidy(t.json.clone()).to_string()), Some(t.input_tokens as i32), Some(t.output_tokens as i32), None),
        Err(e) => (None, None, None, Some(format!("{e:#}"))),
    };
    sqlx::query(
        "INSERT INTO seo.tag_runs (article_id, model, trial, input_tokens, output_tokens, result, error)
         VALUES ($1, $2, $3, $4, $5, $6::jsonb, $7)
         ON CONFLICT (article_id) DO UPDATE SET model = $2, created_at = now(), trial = $3,
           input_tokens = $4, output_tokens = $5, result = $6::jsonb, error = $7",
    )
    .bind(id)
    .bind(model)
    .bind(trial)
    .bind(inp)
    .bind(out)
    .bind(result)
    .bind(err)
    .execute(&ctx.pool)
    .await?;
    Ok(())
}

// ---------- 正式運作：批次 ----------

/// 有沒有還沒匯入的標註批次
pub async fn open_batch(ctx: &Ctx) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM seo.batches WHERE kind = 'tag' AND imported_at IS NULL)")
        .fetch_one(&ctx.pool)
        .await?)
}

/// 送出一批還沒標註（或失敗超過一天）的公開文章，新文章優先
pub async fn submit(ctx: &Ctx, key: &str) -> Result<()> {
    if open_batch(ctx).await? {
        return Ok(());
    }
    let model = ctx.live.get().text("seo.tagger.model").to_string();
    // 僅處理近期非回填文章，限制每批標註的候選範圍。
    let rows: Vec<(i64, String, Option<String>, DateTime<Utc>, String)> = sqlx::query_as(
        "SELECT a.id, a.board, a.title, a.posted_ts, a.body FROM pub.articles a
          WHERE a.posted_ts > now() - make_interval(days => $2::int)
            AND NOT EXISTS (SELECT 1 FROM seo.article_state s WHERE s.id = a.id AND s.backfilled)
            AND NOT EXISTS (SELECT 1 FROM seo.tag_runs t WHERE t.article_id = a.id AND NOT t.trial
                              AND (t.error IS NULL OR t.created_at > now() - interval '1 day'))
          ORDER BY a.posted_ts DESC LIMIT $1",
    )
    .bind(BATCH_SIZE)
    .bind(crate::AI_ARTICLE_AGE_DAYS)
    .fetch_all(&ctx.pool)
    .await?;
    if rows.is_empty() {
        return Ok(());
    }
    // 預算：用試跑的平均用量估這一批的費用
    let est = claude::cost(&model, EST_IN * rows.len() as i64, EST_OUT * rows.len() as i64, true);
    let left = claude::budget_left(ctx).await?;
    if est > left {
        warn!(est, left, "本月預算不足，暫停送出標註批次");
        return Ok(());
    }
    let (aliases, names) = topics::active_dictionary(ctx).await?;
    let requests: Vec<Value> = rows
        .iter()
        .map(|(id, board, title, posted, body)| {
            let t = title.as_deref().unwrap_or("");
            let user = with_hints(user_message(board, t, *posted, body), &hints_for(t, body, &aliases, &names));
            json!({ "custom_id": format!("a{id}"), "params": request(&model, &user, true) })
        })
        .collect();
    let id = claude::batch_create(ctx, key, &requests).await?;
    let sent: Vec<i64> = rows.iter().map(|r| r.0).collect();
    claude::batch_opened(&ctx.pool, &id, "tag", &model, &sent, est, None).await?;
    info!(batch = %id, n = rows.len(), "已送出標註批次");
    Ok(())
}

/// 檢查進行中的批次，結束的就下載結果、寫入標註並套用到話題字典
pub async fn poll(ctx: &Ctx, key: &str) -> Result<()> {
    let open: Vec<(String, String)> =
        sqlx::query_as("SELECT id, model FROM seo.batches WHERE kind = 'tag' AND imported_at IS NULL ORDER BY created_at")
            .fetch_all(&ctx.pool)
            .await?;
    for (id, model) in open {
        let b = claude::batch_get(ctx, key, &id).await?;
        let status = b["processing_status"].as_str().unwrap_or("");
        if status != "ended" {
            continue;
        }
        let url = b["results_url"].as_str().context("批次結束但沒有結果網址")?;
        // 結果不完整就不匯入、之後再試（見 claude::results_checked）
        let Some((batch_tx, lines, partial)) = claude::results_checked(ctx, key, &id, url, 'a').await? else { continue };
        let (mut ok, mut failed, mut tin, mut tout, mut cached) = (0i64, 0i64, 0i64, 0i64, 0i64);
        for (aid, v) in lines {
            let r = match v["result"]["type"].as_str() {
                Some("succeeded") => claude::reply(&v["result"]["message"]),
                Some(t) => Err(anyhow::anyhow!("批次結果：{t} {}", v["result"]["error"]["type"].as_str().unwrap_or(""))),
                None => Err(anyhow::anyhow!("批次結果格式不對")),
            };
            if let Ok(t) = &r {
                tin += t.input_tokens;
                tout += t.output_tokens;
                cached += t.cache_read;
            }
            save(ctx, aid, &model, false, &r).await?;
            match r {
                Ok(t) => {
                    ok += 1;
                    topics::apply(ctx, aid, &tidy(t.json)).await?;
                }
                Err(_) => failed += 1,
            }
        }
        claude::batch_imported(batch_tx, &id, "tag", &model, ok + failed, tin, tout, partial).await?;
        info!(batch = %id, ok, failed, input_tokens = tin, output_tokens = tout, cache_read = cached, "已匯入標註批次");
    }
    Ok(())
}

// ---------- 試跑 ----------

pub struct TrialOpts {
    pub n: i64,
    /// 重跑上次試跑的同一批文章（覆蓋結果），方便比較提示詞或設定的差別
    pub rerun: bool,
    pub thinking: bool,
}

/// 試跑：抽樣公開文章（近 7 天、11/21～12/05 選舉前後、截圖那篇黃金神威），結果存進 seo.tag_runs（trial）
pub async fn trial(ctx: Arc<Ctx>, opts: TrialOpts) -> Result<()> {
    let TrialOpts { n, rerun, thinking } = opts;
    let key = claude::api_key(&ctx).await?.context("尚未設定 Anthropic API Key（後台 → 網站設定 → SEO）")?;
    let model = ctx.live.get().text("seo.tagger.model").to_string();
    let mut ids: Vec<i64> = if rerun {
        sqlx::query_scalar("SELECT article_id FROM seo.tag_runs WHERE trial").fetch_all(&ctx.pool).await?
    } else {
        let mut ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM pub.articles WHERE title LIKE '%黃金神威%' ORDER BY id LIMIT 3")
            .fetch_all(&ctx.pool)
            .await?;
        ids.extend(
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM pub.articles WHERE posted_ts >= '2026-11-21 00:00+08' AND posted_ts < '2026-12-06 00:00+08'
                  AND id <> ALL($1) ORDER BY random() LIMIT $2",
            )
            .bind(&ids)
            .bind(n * 45 / 100)
            .fetch_all(&ctx.pool)
            .await?,
        );
        ids
    };
    if !rerun {
        let rest = (n - ids.len() as i64).max(0);
        ids.extend(
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM pub.articles WHERE posted_ts >= now() - interval '7 days' AND id <> ALL($1) ORDER BY random() LIMIT $2",
            )
            .bind(&ids)
            .bind(rest)
            .fetch_all(&ctx.pool)
            .await?,
        );
    }
    let rows: Vec<(i64, String, Option<String>, DateTime<Utc>, String)> = sqlx::query_as(
        "SELECT a.id, a.board, a.title, a.posted_ts, a.body FROM pub.articles a
          WHERE a.id = ANY($1) AND ($2 OR NOT EXISTS (SELECT 1 FROM seo.tag_runs t WHERE t.article_id = a.id))",
    )
    .bind(&ids)
    .bind(rerun)
    .fetch_all(&ctx.pool)
    .await?;
    info!(n = rows.len(), %model, rerun, thinking, "開始試跑主題標註");

    let (aliases, names) = topics::active_dictionary(&ctx).await?;
    let (aliases, names) = (Arc::new(aliases), Arc::new(names));
    let sem = Arc::new(Semaphore::new(CONCURRENCY));
    let key = Arc::new(key);
    let mut set = tokio::task::JoinSet::new();
    for (id, board, title, posted, body) in rows {
        let (ctx, key, model, sem, aliases, names) = (ctx.clone(), key.clone(), model.clone(), sem.clone(), aliases.clone(), names.clone());
        set.spawn(async move {
            let _permit = sem.acquire().await;
            let t = title.as_deref().unwrap_or("");
            let user = with_hints(user_message(&board, t, posted, &body), &hints_for(t, &body, &aliases, &names));
            let r = match claude::message(&ctx, &key, request(&model, &user, thinking)).await {
                Ok(v) => claude::reply(&v),
                Err(e) => Err(e),
            };
            if let Err(e) = save(&ctx, id, &model, true, &r).await {
                warn!(id, "寫入結果失敗：{e}");
            }
            match r {
                Ok(t) => (t.input_tokens, t.output_tokens, None),
                Err(e) => (0, 0, Some(format!("{e:#}"))),
            }
        });
    }
    let (mut ok, mut failed, mut tin, mut tout) = (0i64, 0i64, 0i64, 0i64);
    while let Some(r) = set.join_next().await {
        let (i, o, err) = r?;
        tin += i;
        tout += o;
        match err {
            None => ok += 1,
            Some(e) => {
                failed += 1;
                warn!("標註失敗：{e}");
            }
        }
        if (ok + failed) % 20 == 0 {
            info!(done = ok + failed, "進度");
        }
    }
    claude::record(&ctx, "trial", &model, ok + failed, tin, tout, false).await?;
    info!(ok, failed, input_tokens = tin, output_tokens = tout, "試跑完成");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean() {
        let b = "※ 引述《someone (nick)》之銘言：\n: 引用的內容\n正文第一行\n正文第二行\n\n--\n簽名檔\n※ 發信站: 批踢踢實業坊(ptt.cc), 來自: (隱藏)\n※ 文章網址: https://www.ptt.cc/bbs/X/M.1.A.1.html";
        assert_eq!(clean_body(b), ": 引用的內容\n正文第一行\n正文第二行");
        let long = "字".repeat(MAX_BODY_CHARS + 10);
        assert!(clean_body(&long).ends_with("（以下省略）"));
    }

    #[test]
    fn request_shape() {
        let r = request("claude-haiku-5-5", "x", true);
        assert!(r.get("thinking").is_none());
        assert_eq!(r["system"][0]["cache_control"]["type"], "ephemeral");
        assert!(with_hints("a".into(), &[]).eq("a"));
        assert!(with_hints("a".into(), &["台積電".into(), "NBA".into()]).ends_with("台積電、NBA"));
        assert_eq!(r["output_config"]["format"]["schema"]["additionalProperties"], false);
        assert_eq!(request("m", "x", false)["thinking"]["type"], "disabled");
        let t = tidy(json!({ "entities": [1, 2, 3, 4, 5, 6, 7, 8], "event": {} }));
        assert_eq!(t["entities"].as_array().unwrap().len(), 6);
    }
}
