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

    // 頁面統計（最近 14 天，台灣時間）與文章頁每天的不重複訪客（瀏覽紀錄的 IP 雜湊，排除機器）
    let traffic: Vec<Value> = sqlx::query(
        r"SELECT day::text AS day, kind, key, n FROM ops.page_counts
           WHERE day >= (now() AT TIME ZONE 'Asia/Taipei')::date - 13 ORDER BY day, kind, n DESC",
    )
    .fetch_all(p)
    .await?
    .into_iter()
    .map(|r| json!([r.get::<String, _>("day"), r.get::<String, _>("kind"), r.get::<String, _>("key"), r.get::<i64, _>("n")]))
    .collect();
    let visitors: Vec<Value> = sqlx::query(
        r"SELECT (at AT TIME ZONE 'Asia/Taipei')::date::text AS day, count(DISTINCT ip_hash) AS uv, count(*) AS pv
            FROM ops.pageviews
           WHERE at >= now() - interval '14 days'
             AND coalesce(user_agent, '') !~* '(bot|crawl|spider|slurp|headless|lighthouse|preview|facebookexternalhit|curl/|wget|python|go-http|java/|okhttp)'
             AND coalesce(user_agent, '') <> ''
           GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(p)
    .await?
    .into_iter()
    .map(|r| json!([r.get::<String, _>("day"), r.get::<i64, _>("uv"), r.get::<i64, _>("pv")]))
    .collect();

    // 補舊文進度：每個看板翻到第幾頁、排入幾篇、已補幾篇
    let backfill: Vec<Value> = sqlx::query(
        r"SELECT b.name, bb.next_page, bb.pages_read, bb.queued, bb.updated_at, bb.done_at,
                 coalesce(x.done, 0) AS done, coalesce(x.pending, 0) AS pending, coalesce(x.gone, 0) AS gone
            FROM archive.backfill_boards bb
            JOIN archive.boards b ON b.id = bb.board_id
            LEFT JOIN (SELECT board_id,
                              count(*) FILTER (WHERE captured_at IS NOT NULL) AS done,
                              count(*) FILTER (WHERE captured_at IS NULL AND backfill_retry_at IS DISTINCT FROM 'infinity') AS pending,
                              count(*) FILTER (WHERE captured_at IS NULL AND backfill_retry_at = 'infinity') AS gone
                         FROM archive.articles WHERE backfill_at IS NOT NULL GROUP BY board_id) x ON x.board_id = bb.board_id
           WHERE bb.pages_read > 0
           ORDER BY bb.done_at IS NULL DESC, bb.pages_read DESC, b.name
           LIMIT 30",
    )
    .fetch_all(p)
    .await?
    .into_iter()
    .map(|r| {
        json!({
            "board": r.get::<String, _>("name"),
            "next_page": r.get::<Option<i32>, _>("next_page"),
            "pages_read": r.get::<i32, _>("pages_read"),
            "queued": r.get::<i32, _>("queued"),
            "done": r.get::<i64, _>("done"),
            "pending": r.get::<i64, _>("pending"),
            "gone": r.get::<i64, _>("gone"),
            "updated_at": r.get::<DateTime<Utc>, _>("updated_at"),
            "done_at": r.get::<Option<DateTime<Utc>>, _>("done_at"),
        })
    })
    .collect();

    // 補舊文：來源、推文不完整、已回收／已刪文
    let t = sqlx::query(
        r"SELECT count(*) FILTER (WHERE captured_at IS NOT NULL AND source = 'pttweb') AS pttweb,
                 count(*) FILTER (WHERE captured_at IS NOT NULL AND source = 'ptt') AS ptt,
                 count(*) FILTER (WHERE pushes_partial) AS partial,
                 count(*) FILTER (WHERE captured_at IS NOT NULL AND ptt_delete_reason = 'expired') AS recycled,
                 count(*) FILTER (WHERE captured_at IS NOT NULL AND state = 'deleted') AS deleted
            FROM archive.articles WHERE backfill_at IS NOT NULL",
    )
    .fetch_one(p)
    .await?;
    let backfill_totals = json!({
        "pttweb": t.get::<i64, _>("pttweb"), "ptt": t.get::<i64, _>("ptt"), "partial": t.get::<i64, _>("partial"),
        "recycled": t.get::<i64, _>("recycled"), "deleted": t.get::<i64, _>("deleted"),
    });

    // 補舊文各階段（0100）：小板、大板列表、四級推文數、最後才補的看板。剩餘篇數 = 列表頁碼 n（從最舊算起的篇數）
    let (small_max, last) = {
        let s = state.live.get();
        let last: Vec<String> = s.text("backfill.last_boards").split([',', '，', ' ', '\n']).map(|n| n.trim().to_ascii_lowercase()).filter(|n| !n.is_empty()).collect();
        (s.int("backfill.small_board_max") as i32, last)
    };
    let t = sqlx::query(
        r"WITH x AS (
            SELECT bb.*, CASE WHEN lower(b.name) = ANY($2) THEN 'last'
                              WHEN bb.next_page <= $1 AND bb.stage2_start_page IS NULL THEN 'small' ELSE 'big' END AS c
              FROM archive.backfill_boards bb JOIN archive.boards b ON b.id = bb.board_id)
          SELECT count(*) AS boards, count(*) FILTER (WHERE done_at IS NOT NULL) AS boards_done,
                 count(*) FILTER (WHERE done_at IS NULL AND c = 'small') AS small_boards,
                 coalesce(sum(next_page) FILTER (WHERE done_at IS NULL AND c = 'small'), 0) AS small_left,
                 count(*) FILTER (WHERE list_done_at IS NULL AND done_at IS NULL AND c = 'big') AS big_boards,
                 coalesce(sum(next_page) FILTER (WHERE list_done_at IS NULL AND done_at IS NULL AND c = 'big'), 0) AS big_left,
                 count(*) FILTER (WHERE done_at IS NULL AND c = 'last') AS last_boards,
                 coalesce(sum(next_page) FILTER (WHERE done_at IS NULL AND c = 'last'), 0) AS last_left,
                 ARRAY[coalesce(sum(tier_found[1]), 0), coalesce(sum(tier_found[2]), 0), coalesce(sum(tier_found[3]), 0), coalesce(sum(tier_found[4]), 0)] AS found,
                 ARRAY[coalesce(sum(tier_queued[1]), 0), coalesce(sum(tier_queued[2]), 0), coalesce(sum(tier_queued[3]), 0), coalesce(sum(tier_queued[4]), 0)] AS queued
            FROM x",
    )
    .bind(small_max)
    .bind(&last)
    .fetch_one(p)
    .await?;
    let n = |k: &str| t.get::<i64, _>(k);
    let backfill_stages = json!({
        "boards": n("boards"), "boards_done": n("boards_done"),
        "small": [n("small_boards"), n("small_left")], "big": [n("big_boards"), n("big_left")], "last": [n("last_boards"), n("last_left")],
        "found": t.get::<Vec<i64>, _>("found"), "queued": t.get::<Vec<i64>, _>("queued"),
    });

    Ok(Json(json!({
        "generated_at": Utc::now(),
        "backfill": backfill,
        "backfill_stages": backfill_stages,
        "backfill_totals": backfill_totals,
        "traffic": traffic,
        "visitors": visitors,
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
