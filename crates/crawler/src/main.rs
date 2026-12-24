//! pintt-crawler：發現新文章、立即擷取、依時程複查。

mod backfill;
mod board_dir;
mod crypto;
mod db;
mod deletion;
mod fix_ips;
mod moptt;
mod ptt;
mod pttweb;
mod schedule;
#[cfg(test)]
mod db_tests;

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
    // 一次性維護指令（見 fix_ips.rs）：pintt-crawler fix-text-push-ips [--apply]
    if std::env::args().nth(1).as_deref() == Some("fix-text-push-ips") {
        let apply = std::env::args().any(|a| a == "--apply");
        return fix_ips::run(&pool, &cipher, apply).await;
    }
    let client = Arc::new(ptt::Client::new()?);
    let live = settings::Live::start(pool.clone()).await?;
    info!(version = env!("CARGO_PKG_VERSION"), commit = option_env!("GIT_COMMIT").unwrap_or("dev"), "pintt-crawler 啟動");

    match db::fill_board_names(&pool).await {
        Ok(n) if n > 0 => info!(n, "已填上看板中文名稱"),
        Ok(_) => {}
        Err(e) => warn!(error = %e, "填看板中文名稱失敗"),
    }

    let discovery = tokio::spawn(discovery_loop(pool.clone(), client.clone(), live.clone()));
    let worker = tokio::spawn(worker_loop(pool.clone(), client.clone(), cipher.clone(), live.clone()));
    let names = tokio::spawn(board_names_loop(pool.clone(), client.clone()));
    let heat = tokio::spawn(heat_scan_loop(pool.clone(), client.clone(), live.clone()));
    let sweep = tokio::spawn(sweep_loop(pool.clone(), client.clone(), live.clone()));
    let backfill = tokio::spawn(backfill::run(pool.clone(), cipher.clone(), live.clone()));
    let backfill_moptt = tokio::spawn(backfill::run_moptt(pool.clone(), cipher.clone(), live.clone()));
    let backfill_pttbest = tokio::spawn(backfill::run_pttbest(pool.clone(), cipher.clone(), live.clone()));
    let mut term = signal(SignalKind::terminate())?;

    tokio::select! {
        r = discovery => error!(?r, "discovery 迴圈結束"),
        r = worker => error!(?r, "worker 迴圈結束"),
        r = names => error!(?r, "看板名稱迴圈結束"),
        r = heat => error!(?r, "熱度掃描迴圈結束"),
        r = sweep => error!(?r, "全面掃描迴圈結束"),
        r = backfill => error!(?r, "補舊文（pttweb）迴圈結束"),
        r = backfill_moptt => error!(?r, "補舊文（moptt）迴圈結束"),
        r = backfill_pttbest => error!(?r, "補舊文（ptt.best）迴圈結束"),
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

/// 熱度掃描：定期翻「最近出過爆文的看板」的列表頁，讀每篇的推文數（一頁 20 篇，比逐篇擷取省很多）。
/// 推文數跳升或接近爆文門檻、但下次複查還很久的文章，立刻排入複查——
/// 發文後一段時間才突然爆的文章，不必等到下一個固定檢查點才發現。
async fn heat_scan_loop(pool: sqlx::PgPool, client: Arc<ptt::Client>, live: settings::Live) -> Result<()> {
    // 啟動後先讓發現新文章與複查跑一陣子
    tokio::time::sleep(Duration::from_secs(120)).await;
    loop {
        let s = live.get();
        let every = Duration::from_secs(60 * s.int("crawler.heat_scan.interval_minutes").max(10) as u64);
        if !s.bool("crawler.heat_scan.enabled") {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        }
        let started = std::time::Instant::now();
        let hours = s.int("crawler.heat_scan.hours");
        let max_pages = s.int("crawler.heat_scan.max_pages") as u32;
        let threshold = s.int("crawler.hot_threshold") as i32;
        let jump = s.int("crawler.heat_scan.jump") as i32;
        let (mut pages, mut bumped, mut missing) = (0u32, 0u64, 0u64);
        match db::heat_scan_boards(&pool, 7, s.int("crawler.heat_scan.boards")).await {
            Ok(boards) => {
                let cutoff = chrono::Utc::now() - chrono::Duration::hours(hours);
                for b in boards {
                    if !ptt::valid_board(&b.name) {
                        continue;
                    }
                    match scan_heat(&pool, &client, &b, cutoff, max_pages, threshold, jump, None).await {
                        Ok((p, n, m)) => {
                            pages += p;
                            bumped += n;
                            missing += m;
                        }
                        Err(e) => warn!(board = %b.name, error = %e, "熱度掃描失敗"),
                    }
                }
            }
            Err(e) => warn!(error = %e, "讀取熱度掃描看板失敗"),
        }
        info!(pages, bumped, missing, secs = started.elapsed().as_secs(), "熱度掃描完成");
        tokio::time::sleep(every.saturating_sub(started.elapsed()).max(Duration::from_secs(60))).await;
    }
}

/// 全面掃描：距離上次擷取不到這麼久的文章不因為「數字不一樣」重抓（還在漲的交給分級排程與熱門看板快掃）
const SWEEP_MIN_AGE_HOURS: i32 = 3;
/// 啟動後多久做第一次全面掃描（重啟頻繁時不要每次都立刻翻一千頁）
const SWEEP_FIRST_DELAY: Duration = Duration::from_secs(20 * 60);

/// 全面掃描：每隔幾小時翻過所有看板最近幾天的列表頁，推文數和我們存的不一樣的文章才排入複查。
/// 冷門文章略過中間複查之後（cold_final_only），後來才有人推的文章靠這裡發現；沒變的就等最終檢查點。
/// 熱門看板快掃（heat_scan_loop）只看 15 個看板、12 小時內、而且要跳升夠多才喚醒，兩者互補。
async fn sweep_loop(pool: sqlx::PgPool, client: Arc<ptt::Client>, live: settings::Live) -> Result<()> {
    tokio::time::sleep(SWEEP_FIRST_DELAY).await;
    loop {
        let s = live.get();
        if !s.bool("crawler.sweep.enabled") {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        }
        let every = Duration::from_secs(3600 * s.int("crawler.sweep.interval_hours").max(1) as u64);
        let started = std::time::Instant::now();
        let hours = s.int("crawler.sweep.hours");
        let max_pages = s.int("crawler.sweep.max_pages") as u32;
        let threshold = s.int("crawler.hot_threshold") as i32;
        let jump = s.int("crawler.heat_scan.jump") as i32;
        let (mut boards_n, mut pages, mut bumped, mut missing) = (0u32, 0u32, 0u64, 0u64);
        match db::sweep_boards(&pool, hours).await {
            Ok(boards) => {
                let cutoff = chrono::Utc::now() - chrono::Duration::hours(hours);
                for b in boards {
                    if !ptt::valid_board(&b.name) {
                        continue;
                    }
                    boards_n += 1;
                    match scan_heat(&pool, &client, &b, cutoff, max_pages, threshold, jump, Some(SWEEP_MIN_AGE_HOURS)).await {
                        Ok((p, n, m)) => {
                            pages += p;
                            bumped += n;
                            missing += m;
                        }
                        Err(e) => warn!(board = %b.name, error = %e, "全面掃描失敗"),
                    }
                }
            }
            Err(e) => warn!(error = %e, "讀取全面掃描看板失敗"),
        }
        info!(boards = boards_n, pages, bumped, missing, hours, secs = started.elapsed().as_secs(), "全面掃描完成");
        tokio::time::sleep(every.saturating_sub(started.elapsed()).max(Duration::from_secs(600))).await;
    }
}

/// 一個看板：從最新一頁往回翻到 cutoff 之前發的文章（或頁數上限）。
/// any_change_hours：全面掃描用，見 db::bump_from_index。
/// 回傳（頁數, 因推文數提早複查篇數, 列表上不見了而提早複查的篇數）。
#[allow(clippy::too_many_arguments)]
async fn scan_heat(
    pool: &sqlx::PgPool,
    client: &ptt::Client,
    b: &db::Board,
    cutoff: chrono::DateTime<chrono::Utc>,
    max_pages: u32,
    threshold: i32,
    jump: i32,
    any_change_hours: Option<i32>,
) -> Result<(u32, u64, u64)> {
    let mut path = ptt::index_path(&b.name);
    let (mut pages, mut bumped) = (0u32, 0u64);
    // 翻過的連續頁面上看到的文章，與它們的時間範圍（判斷哪些已從列表消失）
    let mut seen: Vec<String> = Vec::new();
    let mut span: Option<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)> = None;
    for _ in 0..max_pages {
        let html = match client.get(&path).await? {
            ptt::Fetched::Ok(h) => h,
            ptt::Fetched::NotFound => bail!("看板不存在"),
        };
        pages += 1;
        let page = ptt::parse_index(&html);
        let (ids, nrecs): (Vec<String>, Vec<i32>) =
            page.entries.iter().filter_map(|e| e.nrec.map(|n| (e.ptt_id.clone(), n))).unzip();
        bumped += db::bump_from_index(pool, b.id, &ids, &nrecs, threshold, jump, any_change_hours).await?;
        for e in &page.entries {
            if let Some(t) = ptt::id_timestamp(&e.ptt_id) {
                span = Some(span.map_or((t, t), |(lo, hi)| (lo.min(t), hi.max(t))));
                seen.push(e.ptt_id.clone());
            }
        }
        // 這一頁最舊的文章已經早於 cutoff：不用再往回翻
        let oldest = page.entries.iter().filter_map(|e| ptt::id_timestamp(&e.ptt_id)).min();
        match (oldest, page.prev_path) {
            (Some(t), Some(prev)) if t >= cutoff => path = prev,
            _ => break,
        }
    }
    let missing = match span {
        Some((lo, hi)) => db::bump_missing_from_index(pool, b.id, &seen, lo, hi).await?,
        None => 0,
    };
    Ok((pages, bumped, missing))
}

// 索引從新到舊掃描。僅在寫完一頁後推進游標，遇到錯誤或停機可重掃該頁。
struct DiscoveryScan {
    source: String,
    covered_until: chrono::DateTime<chrono::Utc>,
    started_at: chrono::DateTime<chrono::Utc>,
    path: String,
}

impl DiscoveryScan {
    async fn load(pool: &sqlx::PgPool, source: &str) -> Result<Self> {
        let (covered_until, started_at, next_path): (_, _, Option<String>) = sqlx::query_as(
            r"SELECT coalesce(c.covered_until, (SELECT max(last_scan_at) FROM archive.boards
                          WHERE (($1 = 'ALLPOST' AND enabled) OR name = $1)),
                          now() - interval '1 day'),
                     CASE WHEN c.next_path IS NULL THEN now() ELSE c.scan_started_at END,
                     c.next_path
                FROM (VALUES (1)) singleton(n)
                LEFT JOIN archive.discovery_cursor c ON c.source = $1",
        ).bind(source).fetch_one(pool).await?;
        Ok(Self { source: source.into(), covered_until, started_at,
            path: next_path.unwrap_or_else(|| ptt::index_path(source)) })
    }

    async fn record_failure(&self, pool: &sqlx::PgPool, reset_now: bool) -> Result<()> {
        let reset: Option<bool> = sqlx::query_scalar(
            r"UPDATE archive.discovery_cursor
                 SET next_path = CASE WHEN $2 OR consecutive_failures >= 2 THEN NULL ELSE next_path END,
                     consecutive_failures = CASE WHEN $2 OR consecutive_failures >= 2 THEN 0 ELSE consecutive_failures + 1 END
               WHERE source = $1 AND next_path = $3 RETURNING next_path IS NULL",
        ).bind(&self.source).bind(reset_now).bind(&self.path).fetch_optional(pool).await?;
        if reset == Some(true) {
            warn!(source = %self.source, "索引續掃頁已失效，下輪從最新頁重新往回掃");
        }
        Ok(())
    }

    async fn fetch_page(&self, pool: &sqlx::PgPool, client: &ptt::Client) -> Result<ptt::IndexPage> {
        let page = match client.get(&self.path).await {
            Ok(ptt::Fetched::Ok(html)) => ptt::parse_index(&html),
            Ok(ptt::Fetched::NotFound) => {
                self.record_failure(pool, true).await?;
                bail!("索引頁不存在");
            }
            Err(error) => {
                self.record_failure(pool, false).await?;
                return Err(error);
            }
        };
        if !page.has_listing || page.prev_path.as_deref() == Some(self.path.as_str()) {
            self.record_failure(pool, false).await?;
            bail!("索引頁缺少文章列表或上一頁指向自己");
        }
        Ok(page)
    }

    fn next_path(&self, page: &ptt::IndexPage) -> Option<String> {
        // 故意重疊五分鐘，處理 ALLPOST 收錄延遲。整頁都比界線早才算掃完。
        let boundary = self.covered_until - chrono::Duration::minutes(5);
        let newest = page.entries.iter().filter_map(|e| ptt::id_timestamp(&e.ptt_id)).max();
        if newest.is_some_and(|t| t < boundary) { return None; }
        page.prev_path.clone()
    }

    async fn advance(&mut self, pool: &sqlx::PgPool, page: &ptt::IndexPage) -> Result<bool> {
        let next = self.next_path(page);
        if next.as_deref() == Some(self.path.as_str()) {
            bail!("索引的上一頁指向自己");
        }
        let covered = if next.is_none() { self.started_at.max(self.covered_until) } else { self.covered_until };
        sqlx::query(
            r"INSERT INTO archive.discovery_cursor(source, covered_until, scan_started_at, next_path)
              VALUES ($1, $2, $3, $4)
              ON CONFLICT (source) DO UPDATE SET covered_until = EXCLUDED.covered_until,
                  scan_started_at = EXCLUDED.scan_started_at, next_path = EXCLUDED.next_path, consecutive_failures = 0",
        ).bind(&self.source).bind(covered).bind(self.started_at).bind(&next).execute(pool).await?;
        if let Some(path) = next {
            self.path = path;
            Ok(false)
        } else {
            Ok(true)
        }
    }
}

/// ALLPOST：全站新文章彙整。每趟最多翻設定頁數，未完成的範圍留到下一趟。
/// 連結直接指向原看板，所以看板名稱與文章代碼都從連結取得；沒見過的看板自動加入（從現在開始備份）。
async fn scan_allpost(pool: &sqlx::PgPool, client: &ptt::Client, max_pages: u32, cache: &mut BoardCache) -> Result<()> {
    if cache.1.elapsed() > Duration::from_secs(3600) {
        cache.0.clear();
        cache.1 = std::time::Instant::now();
    }
    let mut scan = DiscoveryScan::load(pool, "ALLPOST").await?;
    let mut complete = false;
    let (mut found, mut new_boards) = (0, 0);
    for _ in 0..max_pages {
        let page = scan.fetch_page(pool, client).await?;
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
            }
        }
        complete = scan.advance(pool, &page).await?;
        if complete { break; }
    }
    if complete { db::touch_all_boards(pool).await?; }
    if found > 0 || new_boards > 0 {
        info!(found, new_boards, "ALLPOST 發現新文章");
    }
    Ok(())
}

/// 掃描單一看板，遇到已知文章也繼續掃到上一輪的界線。
async fn scan_board(pool: &sqlx::PgPool, client: &ptt::Client, b: &db::Board, max_pages: u32) -> Result<()> {
    let mut scan = DiscoveryScan::load(pool, &b.name).await?;
    let mut complete = false;
    let mut found = 0;
    for _ in 0..max_pages {
        let page = scan.fetch_page(pool, client).await?;
        for e in &page.entries {
            let Some(posted) = ptt::id_timestamp(&e.ptt_id) else { continue };
            if posted < b.started_at {
                continue;
            }
            if db::insert_discovered(pool, b.id, e, posted).await? {
                found += 1;
            }
        }
        complete = scan.advance(pool, &page).await?;
        if complete { break; }
    }
    if complete { db::touch_board(pool, b.id).await?; }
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
    // 公式排程的負載倍率：每 5 分鐘依「下一小時到期的複查數」重算（與上次平均，避免忽大忽小）
    let mut load_scale = 1.0f64;
    let mut load_checked: Option<std::time::Instant> = None;
    loop {
        if load_checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(300)) {
            load_checked = Some(std::time::Instant::now());
            let s = live.get();
            if s.bool("crawler.formula.enabled") {
                match db::due_next_hour(&pool).await {
                    Ok(due) => {
                        let target = schedule::Policy::from_settings(&s).load_scale_for(due, s.int("crawler.request_gap_ms"));
                        let new = (0.5 * load_scale + 0.5 * target).clamp(1.0, 4.0);
                        if (new - load_scale).abs() >= 0.05 {
                            info!(due, scale = format!("{new:.2}"), "公式排程負載倍率");
                        }
                        load_scale = new;
                    }
                    Err(e) => warn!(error = %e, "估算負載失敗"),
                }
            } else {
                load_scale = 1.0;
            }
        }
        let jobs = match db::claim_due(&pool, 10).await {
            Ok(j) => j,
            Err(e) => {
                warn!(error = %e, "領取工作失敗");
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        };
        if jobs.is_empty() {
            // 空閒：替補舊文從 PTT 抓一篇（每次只一個請求，抓完回頭先看有沒有到期的工作）
            let s = live.get();
            let policy = schedule::Policy::from_settings(&s);
            match backfill::ptt_step(&pool, &client, &cipher, &policy, &s).await {
                Ok(true) => {}
                Ok(false) => tokio::time::sleep(Duration::from_secs(5)).await,
                Err(e) => {
                    warn!(error = %e, "補舊文（PTT）失敗");
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
            continue;
        }
        let mut policy = schedule::Policy::from_settings(&live.get());
        policy.load_scale = load_scale;
        for job in jobs {
            // 單篇失敗（例如 PTT 網頁版 500）延後 2 小時再試，避免 15 分鐘後又立刻卡死佇列
            if let Err(e) = process(&pool, &client, &cipher, &policy, &job).await {
                warn!(board = %job.board, id = %job.ptt_id, error = %e, "處理失敗，延後 2 小時重試");
                let _ = db::defer_check(&pool, job.id, chrono::Duration::hours(2)).await;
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
            let outcome = db::record_fetch(pool, cipher, policy, job, &art, None).await?;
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

#[tokio::test]
async fn discovery_resumes_after_a_failed_page_or_page_limit() -> Result<()> {
    let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
    let _guard = db_tests::LOCK.lock().await;
    let pool = sqlx::PgPool::connect(&url).await?;
    anyhow::ensure!(
        sqlx::query_scalar::<_, bool>("SELECT to_regclass('meta.test_database') IS NOT NULL")
            .fetch_one(&pool).await?,
        "只接受隔離的測試資料庫",
    );
    let source = "TestDiscoveryResume";
    sqlx::query("DELETE FROM archive.discovery_cursor WHERE source=$1").bind(source).execute(&pool).await?;
    sqlx::query("DELETE FROM archive.articles WHERE board_id IN (SELECT id FROM archive.boards WHERE name=$1)")
        .bind(source).execute(&pool).await?;
    let board = db::ensure_board(&pool, source).await?.0;
    let initial = DiscoveryScan::load(&pool, source).await?;
    let boundary = initial.covered_until;
    sqlx::query("INSERT INTO archive.discovery_cursor(source,covered_until,scan_started_at) VALUES($1,$2,now())")
        .bind(source).bind(boundary).execute(&pool).await?;
    for (n, suffix) in [(3, "123"), (2, "124"), (1, "125")] {
        let mut scan = DiscoveryScan::load(&pool, source).await?;
        let path = if n == 3 { ptt::index_path(source) } else { format!("/bbs/{source}/index{n}.html") };
        assert_eq!(scan.path, path);
        assert_eq!(scan.covered_until, boundary);
        // 第二頁第一次擷取失敗：不應寫入任何進度，下次從同頁重新抓。
        if n == 2 {
            scan = DiscoveryScan::load(&pool, source).await?;
            assert_eq!(scan.path, path);
        }
        let posted = chrono::Utc::now() - chrono::Duration::minutes(4 - n);
        let entry = ptt::IndexEntry {
            board: source.into(), ptt_id: format!("M.{}.A.{suffix}", posted.timestamp()),
            title: "test article".into(), author: "fixture".into(), nrec: None,
        };
        db::insert_discovered(&pool, board, &entry, posted).await?;
        let page = ptt::IndexPage {
            entries: vec![entry], has_listing: true,
            prev_path: (n > 1).then(|| format!("/bbs/{source}/index{}.html", n - 1)),
        };
        assert_eq!(scan.advance(&pool, &page).await?, n == 1);
    }
    let scan = DiscoveryScan::load(&pool, source).await?;
    assert_eq!(scan.path, ptt::index_path(source));
    assert!(scan.covered_until > boundary);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM archive.articles WHERE board_id=$1")
        .bind(board).fetch_one(&pool).await?;
    assert_eq!(n, 3);
    sqlx::query("DELETE FROM archive.discovery_cursor WHERE source=$1").bind(source).execute(&pool).await?;
    sqlx::query("DELETE FROM archive.articles WHERE board_id=$1").bind(board).execute(&pool).await?;
    sqlx::query("DELETE FROM archive.boards WHERE id=$1").bind(board).execute(&pool).await?;
    Ok(())
}

#[tokio::test]
async fn http_failures_reset_discovery_to_head_without_advancing_watermark() -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    let Ok(url) = std::env::var("PINTT_TEST_DB") else { return Ok(()) };
    let _guard = db_tests::LOCK.lock().await;
    let pool = sqlx::PgPool::connect(&url).await?;
    anyhow::ensure!(
        sqlx::query_scalar::<_, bool>("SELECT to_regclass('meta.test_database') IS NOT NULL")
            .fetch_one(&pool).await?, "只接受隔離的測試資料庫",
    );
    let board = "TestDiscoveryHttp";
    sqlx::query("DELETE FROM archive.discovery_cursor WHERE source IN ($1,'ALLPOST')").bind(board).execute(&pool).await?;
    sqlx::query("DELETE FROM archive.articles WHERE board_id IN (SELECT id FROM archive.boards WHERE name=$1)")
        .bind(board).execute(&pool).await?;
    let (id, _, _) = db::ensure_board(&pool, board).await?;
    let started_at = chrono::Utc::now() - chrono::Duration::hours(2);
    sqlx::query("UPDATE archive.boards SET started_at=$1 WHERE id=$2")
        .bind(started_at).bind(id).execute(&pool).await?;
    let board_info = db::Board { id, name: board.into(), started_at };
    let posted = chrono::Utc::now().timestamp();
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let base = Box::leak(format!("http://{}", listener.local_addr()?).into_boxed_str());
    let client = ptt::Client::for_test(base)?;
    let stopped = Arc::new(AtomicBool::new(false));
    let done = stopped.clone();
    let server = std::thread::spawn(move || {
        while !done.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_err() { continue; }
            let (status, body) = if line.contains("/index404.html") {
                ("404 Not Found", String::new())
            } else if line.contains("/index500.html") {
                ("500 Internal Server Error", String::new())
            } else {
                let suffix = if line.contains("/ALLPOST/") { "132" } else { "131" };
                ("200 OK", format!(r#"<div class="r-list-container"><div class="r-ent">
                    <div class="title"><a href="/bbs/{board}/M.{posted}.A.{suffix}.html">fixture</a></div>
                    <div class="author">tester</div></div></div>"#))
            };
            let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    let result: Result<()> = async {
        let boundary = chrono::Utc::now() - chrono::Duration::minutes(20);
        let mut cache = (std::collections::HashMap::from([(board.into(), (id, true, started_at))]), std::time::Instant::now());
        for (source, code, rounds) in [(board, 404, 1), ("ALLPOST", 500, 3)] {
            let retry_path = format!("/bbs/{source}/index{code}.html");
            sqlx::query("INSERT INTO archive.discovery_cursor(source,covered_until,scan_started_at,next_path) VALUES($1,$2,now(),$3)")
                .bind(source).bind(boundary).bind(&retry_path).execute(&pool).await?;
            for _ in 0..rounds {
                let result = if source == "ALLPOST" {
                    scan_allpost(&pool, &client, 1, &mut cache).await
                } else {
                    scan_board(&pool, &client, &board_info, 1).await
                };
                assert!(result.is_err());
            }
            let resumed = DiscoveryScan::load(&pool, source).await?;
            assert_eq!(resumed.path, ptt::index_path(source));
            assert_eq!(resumed.covered_until.timestamp(), boundary.timestamp());
            if source == "ALLPOST" {
                scan_allpost(&pool, &client, 1, &mut cache).await?;
            } else {
                scan_board(&pool, &client, &board_info, 1).await?;
            }
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM archive.articles WHERE board_id=$1")
            .bind(id).fetch_one(&pool).await?;
        assert_eq!(count, 2);
        Ok(())
    }.await;
    stopped.store(true, Ordering::Relaxed);
    server.join().unwrap();
    sqlx::query("DELETE FROM archive.discovery_cursor WHERE source IN ($1,'ALLPOST')").bind(board).execute(&pool).await?;
    sqlx::query("DELETE FROM archive.articles WHERE board_id=$1").bind(id).execute(&pool).await?;
    sqlx::query("DELETE FROM archive.boards WHERE id=$1").bind(id).execute(&pool).await?;
    result
}

#[test]
fn discovery_covers_three_pages_of_delayed_allpost_items() {
    let time = chrono::Utc::now();
    let scan = DiscoveryScan {
        source: "ALLPOST".into(), covered_until: time, started_at: time,
        path: "/bbs/ALLPOST/index.html".into(),
    };
    let entries = (0..45).map(|n| ptt::IndexEntry {
        board: "Test".into(),
        ptt_id: format!("M.{}.A.{n:03X}", time.timestamp() - i64::from(n) * 6),
        title: "test".into(), author: "tester".into(), nrec: None,
    }).collect::<Vec<_>>();
    for (i, chunk) in entries.chunks(20).enumerate() {
        let path = format!("/bbs/ALLPOST/index{}.html", 100 - i);
        let page = ptt::IndexPage { entries: chunk.to_vec(), has_listing: true, prev_path: Some(path.clone()) };
        assert_eq!(scan.next_path(&page).as_deref(), Some(path.as_str()));
    }
    let old = ptt::IndexEntry {
        ptt_id: format!("M.{}.A.001", time.timestamp() - 301), ..entries[0].clone()
    };
    let page = ptt::IndexPage { entries: vec![old], has_listing: true, prev_path: Some("/bbs/ALLPOST/index96.html".into()) };
    assert!(scan.next_path(&page).is_none());
}
