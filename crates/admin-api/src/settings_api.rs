//! 網站設定 API。修改只限超級管理員，且要先重新輸入 TOTP；每次修改寫稽核紀錄與設定歷史。

use crate::audit;
use crate::auth::{Admin, Role};
use crate::error::{ApiError, ApiResult};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{DateTime, Utc};
use pintt_common::settings::{self, Settings, DEFS};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::HashMap;

pub async fn list(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let rows = sqlx::query(
        r"SELECT s.key, s.value::text AS value, s.updated_at, u.username
            FROM config.settings s LEFT JOIN admin.users u ON u.id = s.updated_by",
    )
    .fetch_all(&state.pool)
    .await?;
    let stored: HashMap<String, (Value, DateTime<Utc>, Option<String>)> = rows
        .into_iter()
        .filter_map(|r| {
            let v: Value = serde_json::from_str(&r.get::<String, _>("value")).ok()?;
            Some((r.get("key"), (v, r.get("updated_at"), r.get("username"))))
        })
        .collect();
    // 實際生效的值（不合法的存值會退回預設）
    let effective = settings::load(&state.pool).await?;
    let items: Vec<Value> = DEFS
        .iter()
        .map(|d| {
            let st = stored.get(d.key);
            json!({
                "key": d.key, "category": d.category, "label": d.label, "help": d.help, "kind": d.kind,
                "default": serde_json::from_str::<Value>(d.default).unwrap_or(Value::Null),
                "value": effective.value(d.key),
                "is_default": st.is_none(),
                "stored_value_invalid": st.is_some_and(|(v, _, _)| v != effective.value(d.key)),
                "updated_at": st.map(|s| s.1),
                "updated_by": st.and_then(|s| s.2.clone()),
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

async fn current(state: &AppState) -> ApiResult<Settings> {
    Ok(settings::load(&state.pool).await?)
}

#[derive(Deserialize)]
pub struct SetReq {
    value: Value,
}

pub async fn set(
    State(state): State<AppState>,
    me: Admin,
    Path(key): Path<String>,
    Json(req): Json<SetReq>,
) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    me.require_reauth()?;
    let d = settings::def(&key).ok_or(ApiError::NotFound)?;
    settings::validate(d.key, &req.value).map_err(|e| ApiError::BadRequestOwned(e))?;
    let mut next = current(&state).await?;
    let old = next.value(d.key).clone();
    next.set(d.key, req.value.clone()).map_err(ApiError::BadRequestOwned)?;
    settings::check_consistency(&next).map_err(ApiError::BadRequestOwned)?;

    let mut tx = state.pool.begin().await?;
    sqlx::query(
        r"INSERT INTO config.settings (key, value, updated_by) VALUES ($1, $2::jsonb, $3)
          ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now(), updated_by = EXCLUDED.updated_by",
    )
    .bind(d.key)
    .bind(req.value.to_string())
    .bind(me.id)
    .execute(&mut *tx)
    .await?;
    audit::log(&mut *tx, &me.actor(), "setting_changed", Some("setting"), Some(d.key.to_string()),
        json!({ "old": old, "new": req.value })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "applies_within_seconds": 60 })))
}

/// 還原成預設值
pub async fn reset(State(state): State<AppState>, me: Admin, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    me.require(Role::Super)?;
    me.require_reauth()?;
    let d = settings::def(&key).ok_or(ApiError::NotFound)?;
    let mut next = current(&state).await?;
    let old = next.value(d.key).clone();
    next.set(d.key, serde_json::from_str(d.default)?).map_err(ApiError::BadRequestOwned)?;
    settings::check_consistency(&next).map_err(ApiError::BadRequestOwned)?;

    let mut tx = state.pool.begin().await?;
    // 讓歷史觸發器知道是誰刪的
    sqlx::query("SELECT set_config('pintt.actor_id', $1, true)").bind(me.id.to_string()).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM config.settings WHERE key = $1").bind(d.key).execute(&mut *tx).await?;
    audit::log(&mut *tx, &me.actor(), "setting_reset", Some("setting"), Some(d.key.to_string()), json!({ "old": old }))
        .await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "applies_within_seconds": 60 })))
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    key: Option<String>,
    limit: Option<i64>,
}

pub async fn history(State(state): State<AppState>, me: Admin, Query(q): Query<HistoryQuery>) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let rows = sqlx::query(
        r"SELECT h.id, h.key, h.old_value::text AS old_value, h.new_value::text AS new_value, h.changed_at,
                 u.username
            FROM config.settings_history h LEFT JOIN admin.users u ON u.id = h.changed_by
           WHERE ($1::text IS NULL OR h.key = $1)
           ORDER BY h.id DESC LIMIT $2",
    )
    .bind(q.key)
    .bind(q.limit.unwrap_or(100).clamp(1, 500))
    .fetch_all(&state.pool)
    .await?;
    let parse = |s: Option<String>| s.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| json!({
            "id": r.get::<i64, _>("id"), "key": r.get::<String, _>("key"),
            "old_value": parse(r.get("old_value")), "new_value": parse(r.get("new_value")),
            "changed_at": r.get::<DateTime<Utc>, _>("changed_at"), "changed_by": r.get::<Option<String>, _>("username"),
        }))
        .collect();
    Ok(Json(json!({ "items": items })))
}

/// 版本資訊（各服務版本另由 dashboard 彙整）
pub async fn version(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let schema: Option<String> =
        sqlx::query_scalar("SELECT max(version) FROM meta.schema_migrations").fetch_one(&state.pool).await?;
    Ok(Json(json!({
        "admin_api": { "version": env!("CARGO_PKG_VERSION"), "commit": option_env!("GIT_COMMIT").unwrap_or("dev"),
                       "built_at": option_env!("BUILD_TIME").unwrap_or("dev") },
        "schema": schema,
    })))
}
