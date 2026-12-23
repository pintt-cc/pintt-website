//! 後台「話題」：Claude 標註的話題字典、審核結果、用量與每週品質抽查。
//!
//! 管理員的決定（啟用、拒絕、合併、改名、退回待審）會鎖定該話題，審核模型之後不再更動；每次都寫稽核紀錄。

use crate::audit;
use crate::auth::{Admin, Role};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{DateTime, Utc};
use pintt_common::topic_key::topic_key;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

pub async fn overview(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let month: Vec<Value> = sqlx::query(
        "SELECT purpose, sum(requests)::bigint AS r, sum(input_tokens)::bigint AS i, sum(output_tokens)::bigint AS o, sum(cost_usd)::float8 AS c
           FROM seo.usage WHERE at >= (date_trunc('month', now() AT TIME ZONE 'Asia/Taipei') AT TIME ZONE 'Asia/Taipei')
          GROUP BY purpose ORDER BY purpose",
    )
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({ "purpose": r.get::<String, _>("purpose"), "requests": r.get::<i64, _>("r"), "input": r.get::<i64, _>("i"),
                     "output": r.get::<i64, _>("o"), "cost": r.get::<f64, _>("c") }))
    .collect();
    let counts: Vec<Value> = sqlx::query("SELECT status, count(*) AS n FROM seo.topics GROUP BY status")
        .fetch_all(&state.pool)
        .await?
        .iter()
        .map(|r| json!({ "status": r.get::<String, _>("status"), "n": r.get::<i64, _>("n") }))
        .collect();
    let tagged: i64 = sqlx::query_scalar("SELECT count(*) FROM seo.tag_runs WHERE NOT trial AND error IS NULL").fetch_one(&state.pool).await?;
    let failed: i64 = sqlx::query_scalar("SELECT count(*) FROM seo.tag_runs WHERE NOT trial AND error IS NOT NULL").fetch_one(&state.pool).await?;
    // 還沒匯入的全部列出（卡住的可能很舊），再加最近幾筆已結案的
    let batches: Vec<Value> = sqlx::query(
        "SELECT id, kind, model, requests, created_at, imported_at, status, import_fails, import_error, reserved_usd::float8 AS reserved, closed_by,
                imported_at IS NULL AND (status = 'stuck' OR created_at < now() - interval '2 days') AS can_abandon
           FROM ((SELECT * FROM seo.batches WHERE imported_at IS NULL ORDER BY created_at LIMIT 50)
                 UNION ALL
                 (SELECT * FROM seo.batches WHERE imported_at IS NOT NULL ORDER BY created_at DESC LIMIT 8)) b
          ORDER BY imported_at IS NOT NULL, created_at DESC",
    )
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(|r| json!({
        "id": r.get::<String, _>("id"), "kind": r.get::<String, _>("kind"), "model": r.get::<String, _>("model"),
        "requests": r.get::<i32, _>("requests"), "created_at": r.get::<DateTime<Utc>, _>("created_at"),
        "imported_at": r.get::<Option<DateTime<Utc>>, _>("imported_at"), "status": r.get::<String, _>("status"),
        "import_fails": r.get::<i32, _>("import_fails"), "import_error": r.get::<Option<String>, _>("import_error"),
        "reserved": r.get::<f64, _>("reserved"), "closed_by": r.get::<Option<String>, _>("closed_by"),
        "can_abandon": r.get::<bool, _>("can_abandon"),
    }))
    .collect();
    // 最近一次品質抽查：平均分數、分數 3 以下的文章
    let last: Option<DateTime<Utc>> = sqlx::query_scalar("SELECT max(run_at) FROM seo.quality_checks").fetch_one(&state.pool).await?;
    let quality = match last {
        None => Value::Null,
        Some(t) => {
            let (n, avg): (i64, f64) = sqlx::query_as("SELECT count(*), coalesce(avg(score), 0)::float8 FROM seo.quality_checks WHERE run_at = $1")
                .bind(t)
                .fetch_one(&state.pool)
                .await?;
            let low: Vec<Value> = sqlx::query(
                "SELECT q.article_id, q.score, q.problems, q.suggested, q.applied, b.name AS board, a.ptt_id, coalesce(a.title, a.index_title) AS title,
                        (SELECT result FROM seo.tag_runs t WHERE t.article_id = q.article_id) AS result
                   FROM seo.quality_checks q JOIN archive.articles a ON a.id = q.article_id JOIN archive.boards b ON b.id = a.board_id
                  WHERE q.run_at = $1 AND q.score <= 3 ORDER BY q.score, q.id",
            )
            .bind(t)
            .fetch_all(&state.pool)
            .await?
            .iter()
            .map(|r| json!({
                "article_id": r.get::<i64, _>("article_id"), "score": r.get::<i16, _>("score"), "problems": r.get::<String, _>("problems"),
                "suggested": r.get::<Value, _>("suggested"), "board": r.get::<String, _>("board"), "ptt_id": r.get::<String, _>("ptt_id"),
                "title": r.get::<Option<String>, _>("title"), "result": r.get::<Option<Value>, _>("result"),
                "applied": r.get::<bool, _>("applied"),
            }))
            .collect();
            json!({ "run_at": t, "n": n, "avg": avg, "low": low })
        }
    };
    Ok(Json(json!({ "month": month, "counts": counts, "tagged": tagged, "failed": failed, "batches": batches, "quality": quality })))
}

/// 結案一個拿不到結果的批次（卡住，或送出超過兩天還沒匯入）：以預留的估計費用入帳、釋放預留，
/// 之後同一種工作恢復送批次，這一批的內容會再送一次。條件與入帳都在 seo.batch_abandon 裡（鎖住該列後判斷）。
pub async fn abandon_batch(State(state): State<AppState>, me: Admin, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    if id.is_empty() || id.len() > 100 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(ApiError::BadRequest("批次編號錯誤"));
    }
    let mut tx = state.pool.begin().await?;
    let out: String = sqlx::query_scalar("SELECT seo.batch_abandon($1, $2)")
        .bind(&id)
        .bind(format!("admin:{}", me.username))
        .fetch_one(&mut *tx)
        .await?;
    match out.as_str() {
        "ok" => {}
        "not_found" => return Err(ApiError::NotFound),
        "closed" => return Err(ApiError::Conflict("這個批次已經結案（可能剛好匯入完成），請重新整理")),
        _ => return Err(ApiError::Conflict("這個批次還在正常處理中，不能結案")),
    }
    audit::log(&mut *tx, &me.actor(), "seo_batch_abandon", Some("seo_batch"), Some(id.clone()), json!({})).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ListQuery {
    status: Option<String>,
    q: Option<String>,
    offset: Option<i64>,
}

pub async fn list(State(state): State<AppState>, me: Admin, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let status = q.status.unwrap_or_else(|| "pending".into());
    if !matches!(status.as_str(), "pending" | "active" | "rejected" | "merged") {
        return Err(ApiError::BadRequest("狀態錯誤"));
    }
    let search = q.q.as_deref().map(topic_key).filter(|s| !s.is_empty());
    let offset = q.offset.unwrap_or(0).clamp(0, 1_000_000);
    let rows = sqlx::query(
        "SELECT t.id, t.name, t.kind, t.note, t.decided_by, t.decided_at, t.locked, m.name AS merged_name,
                (SELECT count(*) FROM seo.article_topics x WHERE x.topic_id = coalesce(t.merged_into, t.id)) AS n,
                ARRAY(SELECT a.alias FROM seo.topic_aliases a WHERE a.topic_id = t.id ORDER BY length(a.alias), a.alias LIMIT 8) AS aliases
           FROM seo.topics t LEFT JOIN seo.topics m ON m.id = t.merged_into
          WHERE t.status = $1
            AND ($2::text IS NULL OR EXISTS (SELECT 1 FROM seo.topic_aliases a WHERE a.topic_id = t.id AND position($2 IN a.alias) > 0)
                 OR position($2 IN lower(t.name)) > 0)
          ORDER BY n DESC, t.id LIMIT 100 OFFSET $3",
    )
    .bind(&status)
    .bind(&search)
    .bind(offset)
    .fetch_all(&state.pool)
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| json!({
            "id": r.get::<i64, _>("id"), "name": r.get::<String, _>("name"), "kind": r.get::<String, _>("kind"),
            "note": r.get::<Option<String>, _>("note"), "decided_by": r.get::<Option<String>, _>("decided_by"),
            "decided_at": r.get::<Option<DateTime<Utc>>, _>("decided_at"), "locked": r.get::<bool, _>("locked"),
            "merged_name": r.get::<Option<String>, _>("merged_name"), "n": r.get::<i64, _>("n"),
            "aliases": r.get::<Vec<String>, _>("aliases"),
        }))
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
pub struct DecideReq {
    /// accept、reject、pending（退回待審）、rename、merge
    action: String,
    name: Option<String>,
    kind: Option<String>,
    /// merge：目標話題名稱（或任何別名）
    into: Option<String>,
    note: Option<String>,
}

pub async fn decide(State(state): State<AppState>, me: Admin, Path(id): Path<i64>, Json(req): Json<DecideReq>) -> ApiResult<Json<Value>> {
    me.require(Role::Reviewer)?;
    let note = req.note.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(300).collect::<String>());
    if let Some(k) = req.kind.as_deref() {
        if !matches!(k, "person" | "name" | "event" | "place" | "thing") {
            return Err(ApiError::BadRequest("類別錯誤"));
        }
    }
    let by = format!("admin:{}", me.username);
    let mut tx = state.pool.begin().await?;
    let cur: Option<(String, String)> = sqlx::query_as("SELECT name, status FROM seo.topics WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((old_name, status)) = cur else { return Err(ApiError::NotFound) };
    if status == "merged" {
        return Err(ApiError::Conflict("這個話題已經合併到別的話題"));
    }
    let mut detail = json!({ "name": old_name, "action": req.action });
    match req.action.as_str() {
        "accept" | "reject" | "pending" => {
            let st = match req.action.as_str() { "accept" => "active", "reject" => "rejected", _ => "pending" };
            sqlx::query("UPDATE seo.topics SET status = $2, kind = coalesce($3, kind), note = coalesce($4, note), decided_by = $5, decided_at = now(), locked = $6 WHERE id = $1")
                .bind(id)
                .bind(st)
                .bind(&req.kind)
                .bind(&note)
                .bind(&by)
                .bind(st != "pending")
                .execute(&mut *tx)
                .await?;
        }
        "rename" => {
            let name = req.name.as_deref().map(str::trim).filter(|n| !n.is_empty() && n.chars().count() <= 60).ok_or(ApiError::BadRequest("名稱需 1～60 字"))?;
            let key = topic_key(name);
            let owner: Option<i64> = sqlx::query_scalar("SELECT topic_id FROM seo.topic_aliases WHERE alias = $1").bind(&key).fetch_optional(&mut *tx).await?;
            if owner.is_some_and(|o| o != id) {
                return Err(ApiError::Conflict("這個名稱已經是別的話題（要合併請用「合併到」）"));
            }
            sqlx::query("UPDATE seo.topics SET name = $2, kind = coalesce($3, kind), decided_by = $4, decided_at = now(), locked = true WHERE id = $1")
                .bind(id)
                .bind(name)
                .bind(&req.kind)
                .bind(&by)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO seo.topic_aliases (alias, topic_id) VALUES ($1, $2) ON CONFLICT DO NOTHING").bind(&key).bind(id).execute(&mut *tx).await?;
            detail["new_name"] = json!(name);
        }
        "merge" => {
            let into = req.into.as_deref().map(topic_key).filter(|k| !k.is_empty()).ok_or(ApiError::BadRequest("請填要合併到的話題"))?;
            let dst: Option<(i64, String, String)> = sqlx::query_as(
                "SELECT t.id, t.name, t.status FROM seo.topic_aliases a JOIN seo.topics t ON t.id = a.topic_id WHERE a.alias = $1",
            )
            .bind(&into)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((dst, dst_name, dst_status)) = dst else { return Err(ApiError::BadRequest("找不到要合併到的話題")) };
            if dst == id || dst_status == "merged" || dst_status == "rejected" {
                return Err(ApiError::BadRequest("不能合併到這個話題"));
            }
            sqlx::query("SELECT seo.merge_topic($1, $2, $3, $4, true)")
                .bind(id)
                .bind(dst)
                .bind(&by)
                .bind(&note)
                .execute(&mut *tx)
                .await?;
            detail["into"] = json!(dst_name);
        }
        _ => return Err(ApiError::BadRequest("動作錯誤")),
    }
    audit::log(&mut *tx, &me.actor(), "topic_decide", Some("topic"), Some(id.to_string()), detail).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}
