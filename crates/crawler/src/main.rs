//! pintt-crawler：發現新文章、立即擷取、依時程複查。

mod board_dir;
mod crypto;
mod db;
mod deletion;
mod ptt;
mod schedule;

use pintt_common::settings;

use anyhow::{bail, Result};
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{signal, SignalKind};
use tracing::{error, info, warn};

struct Config {
    db: db::DbConfig,
    ip_key_file: String,
}

fn env(key: &str, default: Option<&str>) -> Result<String> {
    match (std::env::var(key), default) {
        (Ok(v), _) => Ok(v),
        (Err(_), Some(d)) => Ok(d.to_string()),
        (Err(_), None) => bail!("缺少環境變數 {key}"),
    }
}

impl Config {
    fn from_env() -> Result<Self> {
        Ok(Self {
            db: db::DbConfig {
                host: env("DB_HOST", Some("db"))?,
                name: env("DB_NAME", Some("pintt"))?,
                user: env("DB_USER", Some("pintt_crawler"))?,
                password_file: env("DB_PASSWORD_FILE", None)?,
            },
            ip_key_file: env("IP_KEY_FILE", None)?,
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cfg = Config::from_env()?;
    let pool = db::connect(&cfg.db).await?;
    let cipher = Arc::new(crypto::Cipher::from_file(&cfg.ip_key_file)?);
    let client = Arc::new(ptt::Client::new()?);
    let live = settings::Live::start(pool.clone()).await?;
    info!(version = env!("CARGO_PKG_VERSION"), commit = option_env!("GIT_COMMIT").unwrap_or("dev"), "pintt-crawler 啟動");

    match db::fill_board_names(&pool).await {
        Ok(n) if n > 0 => info!(n, "已填上看板中文名稱"),
        Ok(_) => {}
        Err(e) => warn!(error = %e, "填看板中文名稱失敗"),
    }

    let discovery = tokio::spawn(discovery_loop(pool.clone(), client.clone(), live.clone()));
    let worker = tokio::spawn(worker_loop(pool.clone(), client.clone(), cipher, live));
    let names = tokio::spawn(board_names_loop(pool.clone(), client.clone()));
    let mut term = signal(SignalKind::terminate())?;

    tokio::select! {
        r = discovery => error!(?r, "discovery 迴圈結束"),
        r = worker => error!(?r, "worker 迴圈結束"),
        r = names => error!(?r, "看板名稱迴圈結束"),
        _ = term.recv() => info!("收到 SIGTERM，結束"),
        _ = tokio::signal::ctrl_c() => info!("收到 SIGINT，結束"),
    }
    Ok(())
}

/// 每小時：需要時更新看板目錄（每週一次，讀 PTT 分類看板），再替看板補上中文名稱（新加入的看板也會補到）。
async fn board_names_loop(pool: sqlx::PgPool, client: Arc<ptt::Client>) -> Result<()> {
    loop {
        if let Err(e) = board_dir::sync_if_due(&pool, &client).await {
            warn!(error = %e, "更新看板目錄失敗");
        }
        match db::fill_board_names(&pool).await {
            Ok(n) if n > 0 => info!(n, "已用對照表填上看板中文名稱"),
            Ok(_) => {}
            Err(e) => warn!(error = %e, "填看板中文名稱失敗"),
        }
        match db::apply_board_directory(&pool).await {
            Ok(n) if n > 0 => info!(n, "已用看板目錄填上看板中文名稱"),
            Ok(_) => {}
            Err(e) => warn!(error = %e, "用看板目錄填名稱失敗"),
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

async fn discovery_loop(pool: sqlx::PgPool, client: Arc<ptt::Client>, live: settings::Live) -> Result<()> {
    // 看板名稱 → (id, 啟用, 開始時間) 的快取（每小時清一次，讓後台停用看板生效）
    let mut boards: BoardCache = (std::collections::HashMap::new(), std::time::Instant::now());
    loop {
        let s = live.get();
        client.set_gap_ms(s.int("crawler.request_gap_ms") as u64);
        let every = Duration::from_secs(s.int("crawler.scan_interval_secs") as u64);
        let max_pages = s.int("crawler.max_back_pages") as u32;
        // 每輪檢查兩個看板的過期線（一天一次）
        if let Err(e) = check_expiry(&pool, &client, 2).await {
            warn!(error = %e, "檢查過期線失敗");
        }
        if s.bool("crawler.use_allpost") {
            if let Err(e) = scan_allpost(&pool, &client, max_pages, &mut boards).await {
                warn!(error = %e, "ALLPOST 掃描失敗");
            }
            tokio::time::sleep(every).await;
            continue;
        }
        match db::enabled_boards(&pool).await {
            Ok(boards) => {
                for b in boards {
                    if !ptt::valid_board(&b.name) {
                        warn!(board = %b.name, "看板名稱不合法，略過");
                        continue;
                    }
                    if let Err(e) = scan_board(&pool, &client, &b, max_pages).await {
                        warn!(board = %b.name, error = %e, "掃描失敗");
                    }
                }
            }
            Err(e) => warn!(error = %e, "讀取看板清單失敗"),
        }
        tokio::time::sleep(every).await;
    }
}

type BoardCache = (std::collections::HashMap<String, (i16, bool, chrono::DateTime<chrono::Utc>)>, std::time::Instant);

/// ALLPOST：全站新文章彙整。從最新一頁往回翻，直到遇到已知文章或達到頁數上限。
/// 連結直接指向原看板，所以看板名稱與文章代碼都從連結取得；沒見過的看板自動加入（從現在開始備份）。
async fn scan_allpost(pool: &sqlx::PgPool, client: &ptt::Client, max_pages: u32, cache: &mut BoardCache) -> Result<()> {
    if cache.1.elapsed() > Duration::from_secs(3600) {
        cache.0.clear();
        cache.1 = std::time::Instant::now();
    }
    let mut path = ptt::index_path("ALLPOST");
    let (mut found, mut new_boards) = (0, 0);
    for _ in 0..max_pages {
        let html = match client.get(&path).await? {
            ptt::Fetched::Ok(h) => h,
            ptt::Fetched::NotFound => bail!("ALLPOST 不存在"),
        };
        let page = ptt::parse_index(&html);
        let mut reached_known = false;
        for e in &page.entries {
            if !ptt::valid_board(&e.board) || e.board.eq_ignore_ascii_case("ALLPOST") {
                continue;
            }
            let Some(posted) = ptt::id_timestamp(&e.ptt_id) else { continue };
            let (id, enabled, started) = match cache.0.get(&e.board) {
                Some(v) => *v,
                None => {
                    let v = db::ensure_board(pool, &e.board).await?;
                    if v.2 > chrono::Utc::now() - chrono::Duration::minutes(1) {
                        new_boards += 1;
                        if let Err(e) = db::fill_board_names(pool).await {
                            warn!(error = %e, "填看板中文名稱失敗");
                        }
                    }
                    cache.0.insert(e.board.clone(), v);
                    v
                }
            };
            if !enabled || posted < started {
                continue;
            }
            let entry = ptt::IndexEntry { title: ptt::strip_allpost_suffix(&e.title, &e.board), ..e.clone() };
            if db::insert_discovered(pool, id, &entry, posted).await? {
                found += 1;
            } else {
                reached_known = true;
            }
        }
        match (reached_known, page.prev_path) {
            (false, Some(prev)) => path = prev,
            _ => break,
        }
    }
    db::touch_all_boards(pool).await?;
    if found > 0 || new_boards > 0 {
        info!(found, new_boards, "ALLPOST 發現新文章");
    }
    Ok(())
}

/// 從最新一頁往回翻，直到遇到已知文章、上線前的文章，或達到頁數上限。
async fn scan_board(pool: &sqlx::PgPool, client: &ptt::Client, b: &db::Board, max_pages: u32) -> Result<()> {
    let mut path = ptt::index_path(&b.name);
    let mut found = 0;
    for _ in 0..max_pages {
        let html = match client.get(&path).await? {
            ptt::Fetched::Ok(h) => h,
            ptt::Fetched::NotFound => bail!("看板不存在"),
        };
        let page = ptt::parse_index(&html);
        let mut reached_known = false;
        for e in &page.entries {
            let Some(posted) = ptt::id_timestamp(&e.ptt_id) else { continue };
            if posted < b.started_at {
                reached_known = true; // 只備份上線之後的文章
                continue;
            }
            if db::insert_discovered(pool, b.id, e, posted).await? {
                found += 1;
            } else {
                reached_known = true;
            }
        }
        match (reached_known, page.prev_path) {
            (false, Some(prev)) => path = prev,
            _ => break,
        }
    }
    db::touch_board(pool, b.id).await?;
    if found > 0 {
        info!(board = %b.name, found, "發現新文章");
    }
    Ok(())
}

async fn worker_loop(
    pool: sqlx::PgPool,
    client: Arc<ptt::Client>,
    cipher: Arc<crypto::Cipher>,
    live: settings::Live,
) -> Result<()> {
    loop {
        let jobs = match db::claim_due(&pool, 10).await {
            Ok(j) => j,
            Err(e) => {
                warn!(error = %e, "領取工作失敗");
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        };
        if jobs.is_empty() {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        let policy = schedule::Policy::from_settings(&live.get());
        for job in jobs {
            // 失敗的工作不必處理：租約到期後會自動重來
            if let Err(e) = process(&pool, &client, &cipher, &policy, &job).await {
                warn!(board = %job.board, id = %job.ptt_id, error = %e, "處理失敗");
            }
        }
        // 每批順便查一篇已刪除文章的刪除原因
        if let Err(e) = lookup_one_reason(&pool, &client).await {
            warn!(error = %e, "查刪除原因失敗");
        }
    }
}

async fn process(
    pool: &sqlx::PgPool,
    client: &ptt::Client,
    cipher: &crypto::Cipher,
    policy: &schedule::Policy,
    job: &db::Job,
) -> Result<()> {
    if !ptt::valid_board(&job.board) {
        bail!("看板名稱不合法");
    }
    match client.get(&ptt::article_path(&job.board, &job.ptt_id)).await? {
        ptt::Fetched::NotFound => {
            if let Some(state) = db::mark_missing(pool, job.id).await? {
                info!(board = %job.board, id = %job.ptt_id, %state, "文章已在 PTT 刪除");
            }
        }
        ptt::Fetched::Ok(html) => {
            let art = ptt::parse_article(&html)?;
            let outcome = db::record_fetch(pool, cipher, policy, job, &art).await?;
            info!(board = %job.board, id = %job.ptt_id, pushes = art.pushes.len(), ?outcome, "完成");
        }
    }
    Ok(())
}

/// 查一篇已確認刪除的文章是怎麼被刪的（作者自刪、板主刪除、過期、原因不明）
async fn lookup_one_reason(pool: &sqlx::PgPool, client: &ptt::Client) -> Result<()> {
    let Some(p) = db::pending_reason(pool).await? else { return Ok(()) };
    if !ptt::valid_board(&p.board) {
        return db::set_reason(pool, p.id, "vanished", None).await;
    }
    let author = pintt_common::ptt_text::author_id(&p.author).unwrap_or("");
    let reason = match deletion::find_reason(client, &p.board, &p.ptt_id, author).await {
        Ok(r) => r,
        Err(e) => {
            warn!(board = %p.board, id = %p.ptt_id, error = %e, "找不到刪除位置，記為原因不明");
            deletion::Reason::Vanished
        }
    };
    info!(board = %p.board, id = %p.ptt_id, reason = reason.code(), "刪除原因");
    db::set_reason(pool, p.id, reason.code(), reason.detail()).await
}

/// 看板過期線：第一頁最舊的未標記文章。比它舊的（我們有備份的）文章已被 PTT 依文章數上限清掉。
async fn check_expiry(pool: &sqlx::PgPool, client: &ptt::Client, limit: i64) -> Result<()> {
    for (id, name) in db::boards_due_expire_check(pool, limit).await? {
        if !ptt::valid_board(&name) {
            continue;
        }
        let floor = deletion::board_floor(client, &name, 5).await?.and_then(|t| chrono::DateTime::from_timestamp(t, 0));
        let n = db::apply_expire_floor(pool, id, floor).await?;
        if n > 0 {
            info!(board = %name, expired = n, "文章已被 PTT 過期清除");
        }
    }
    Ok(())
}
