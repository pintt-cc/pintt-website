//! Dashboard 統計（唯讀）。主機層的 CPU／記憶體／容器狀態之後由維運代理提供。

use crate::auth::{Admin, Role};
use crate::error::ApiResult;
use crate::AppState;
use axum::extract::State;
use axum::Json;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::Row;

pub async fn overview(State(state): State<AppState>, me: Admin) -> ApiResult<Json<Value>> {
    me.require(Role::Observer)?;
    let p = &state.pool;

    let states: Vec<Value> = sqlx::query(
        "SELECT state::text AS state, count(*) AS n, count(hot_at) AS hot FROM archive.articles GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(p)
    .await?
    .into_iter()
    .map(|r| json!({ "state": r.get::<String, _>("state"), "count": r.get::<i64, _>("n"), "hot": r.get::<i64, _>("hot") }))
    .collect();

    let boards: Vec<Value> = sqlx::query(
        r"SELECT b.name, b.enabled, b.started_at, b.last_scan_at,
                 count(a.id) FILTER (WHERE a.first_seen_at > now() - interval '24 hours') AS new_24h,
                 count(a.id) AS total
            FROM archive.boards b LEFT JOIN archive.articles a ON a.board_id = b.id
           GROUP BY b.id ORDER BY new_24h DESC, b.name LIMIT 20",
    )
    .fetch_all(p)
    .await?
    .into_iter()
    .map(|r| json!({
        "name": r.get::<String, _>("name"), "enabled": r.get::<bool, _>("enabled"),
        "started_at": r.get::<DateTime<Utc>, _>("started_at"),
        "last_scan_at": r.get::<Option<DateTime<Utc>>, _>("last_scan_at"),
        "new_24h": r.get::<i64, _>("new_24h"), "total": r.get::<i64, _>("total"),
    }))
    .collect();

    let crawl = sqlx::query(
        r"SELECT count(*) FILTER (WHERE next_check_at <= now()) AS overdue,
                 count(*) FILTER (WHERE next_check_at > now() AND next_check_at <= now() + interval '1 hour') AS next_hour,
                 count(*) FILTER (WHERE last_checked_at > now() - interval '1 hour') AS checked_last_hour
            FROM archive.articles",
    )
    .fetch_one(p)
    .await?;

    let images: Vec<Value> = sqlx::query(
        "SELECT variant::text AS variant, status::text AS status, count(*) AS n FROM archive.image_sources GROUP BY 1, 2 ORDER BY 1, 2",
    )
    .fetch_all(p)
    .await?
    .into_iter()
    .map(|r| json!({ "variant": r.get::<String, _>("variant"), "status": r.get::<String, _>("status"), "count": r.get::<i64, _>("n") }))
    .collect();

    let store = sqlx::query("SELECT count(*) AS n, coalesce(sum(bytes), 0)::bigint AS bytes FROM archive.images")
        .fetch_one(p)
        .await?;
    let merges = sqlx::query("SELECT count(*) AS n, coalesce(sum(bytes_freed), 0)::bigint AS freed FROM archive.image_merges")
        .fetch_one(p)
        .await?;
    let db_bytes: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())").fetch_one(p).await?;
    let schema: Option<String> =
        sqlx::query_scalar("SELECT max(version) FROM meta.schema_migrations").fetch_one(p).await?;

    Ok(Json(json!({
        "generated_at": Utc::now(),
        "articles": states,
        "boards": boards,
        "crawl": {
            "overdue": crawl.get::<i64, _>("overdue"),
            "due_next_hour": crawl.get::<i64, _>("next_hour"),
            "checked_last_hour": crawl.get::<i64, _>("checked_last_hour"),
        },
        "images": images,
        "image_store": { "count": store.get::<i64, _>("n"), "bytes": store.get::<i64, _>("bytes"),
                         "merged": merges.get::<i64, _>("n"), "merged_bytes": merges.get::<i64, _>("freed") },
        "database_bytes": db_bytes,
        "version": {
            "admin_api": env!("CARGO_PKG_VERSION"),
            "commit": option_env!("GIT_COMMIT").unwrap_or("dev"),
            "built_at": option_env!("BUILD_TIME").unwrap_or("dev"),
            "schema": schema,
        },
    })))
}
