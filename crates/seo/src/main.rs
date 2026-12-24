//! pintt-seo：SEO 背景工作。
//!
//! - IndexNow：每 10 分鐘把新公開的文章網址送給支援 IndexNow 的搜尋引擎（Bing 等），每篇只送一次。
//! - 話題標註（seo.tagger.enabled）：每 10 分鐘
//!   1. 檢查標註批次，完成的匯入並套用到話題字典；
//!   2. 沒有進行中的批次就送下一批（新文章優先，舊文章逐批補齊）；
//!   3. 新公開還沒標註的文章，先用字典比對標題；
//!   4. 每小時一次：審核模型審核達門檻的新話題；每週一次品質抽查。
//!   5. 整理推文重點（seo.digest.enabled，見 digest.rs）：上一批匯入了就送下一批。
//!   所有 Claude 呼叫都受每月預算限制（seo.budget.monthly_usd）。
//! - 社群素材（social.enabled，見 social.rs）：每分鐘看一次要不要準備今天的貼文素材、有沒有人按了重新產生。
//! - 試跑：`pintt-seo trial [篇數] [--rerun] [--no-thinking]`。

mod audit;
mod claude;
mod digest;
mod indexnow;
mod memes;
mod quality;
mod review;
mod social;
mod tagger;
mod topics;

// 標註與推文整理只處理最近 30 天的文章，獨立於冷儲存政策。
const AI_ARTICLE_AGE_DAYS: i32 = 30;

use anyhow::{bail, Context, Result};
use pintt_common::crypto::Cipher;
use pintt_common::settings::Live;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

pub struct Ctx {
    pub pool: PgPool,
    pub live: Live,
    pub cipher: Cipher,
    pub http: reqwest::Client,
}

fn env(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let pw_file = env("DB_PASSWORD_FILE", "/run/secrets/db_seo_pw");
    let pw = std::fs::read_to_string(&pw_file).with_context(|| format!("無法讀取 {pw_file}"))?;
    let opts = PgConnectOptions::new()
        .host(&env("DB_HOST", "db"))
        .database(&env("DB_NAME", "pintt"))
        .username(&env("DB_USER", "pintt_seo"))
        .password(pw.trim())
        .application_name("pintt-seo");
    // pintt_seo 最多 5 條連線：常駐服務用 4 條，手動跑的指令（trial、audit-aliases）只用 1 條，兩者可以同時跑
    let cli = std::env::args().nth(1).is_some();
    let pool = PgPoolOptions::new().max_connections(if cli { 1 } else { 4 }).connect_with(opts).await?;
    let ctx = Arc::new(Ctx {
        live: Live::start(pool.clone()).await?,
        pool,
        cipher: Cipher::from_file(&env("SECRETS_KEY_FILE", "/run/secrets/secrets_key"))?,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("pintt-seo/", env!("CARGO_PKG_VERSION")))
            .build()?,
    });

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => {}
        Some("trial") => {
            let n = args.iter().skip(1).find_map(|s| s.parse::<i64>().ok()).unwrap_or(200).clamp(1, 1000);
            let has = |f: &str| args.iter().any(|a| a == f);
            let opts = tagger::TrialOpts { n, rerun: has("--rerun"), thinking: !has("--no-thinking") };
            return tagger::trial(ctx, opts).await;
        }
        Some("audit-aliases") => {
            let n = args.iter().skip(1).find_map(|s| s.parse::<i64>().ok()).unwrap_or(100_000).max(1);
            return audit::run(ctx, n).await;
        }
        Some("digest-trial") => {
            let n = args.iter().skip(1).find_map(|s| s.parse::<i64>().ok()).unwrap_or(3).clamp(1, 20);
            return digest::trial(&ctx, n).await;
        }
        Some("meme-trial") => return memes::trial(&ctx, args.get(1).context("用法：meme-trial <目錄> [模型]")?, args.get(2).map(String::as_str)).await,
        Some(x) => bail!("不認得的指令：{x}（可用：trial [篇數] [--rerun] [--no-thinking]、audit-aliases [話題數]、digest-trial [篇數]、meme-trial <目錄> [模型]）"),
    }

    info!(version = env!("CARGO_PKG_VERSION"), commit = option_env!("GIT_COMMIT").unwrap_or("dev"), "pintt-seo 啟動");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut tick = tokio::time::interval(Duration::from_secs(600));
    // 啟動後等一分鐘，讓公開站先起來（搜尋引擎會馬上來讀金鑰檔）
    tick.reset_after(Duration::from_secs(60));
    // 社群素材：每分鐘看一次（後台按「現在產生」「重新產生」不用等十分鐘）
    let mut social_tick = tokio::time::interval(Duration::from_secs(60));
    social_tick.reset_after(Duration::from_secs(90));
    let mut n: u64 = 0;
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = social_tick.tick() => {
                if let Err(e) = social::run(&ctx).await { warn!("準備社群素材失敗：{e:#}"); }
            }
            _ = tick.tick() => {
                if let Err(e) = indexnow::run(&ctx).await { warn!("IndexNow 失敗：{e:#}"); }
                if let Err(e) = tagging(&ctx, n % 6 == 0).await { warn!("話題標註失敗：{e:#}"); }
                if let Err(e) = memes::run(&ctx).await { warn!("梗圖辨識失敗：{e:#}"); }
                n += 1;
            }
        }
    }
    Ok(())
}

async fn tagging(ctx: &Ctx, hourly: bool) -> Result<()> {
    if !ctx.live.get().bool("seo.tagger.enabled") {
        return Ok(());
    }
    let Some(key) = claude::api_key(ctx).await? else {
        warn!("已開啟話題標註，但還沒設定 Anthropic API Key");
        return Ok(());
    };
    if let Err(e) = tagger::poll(ctx, &key).await { warn!("匯入標註批次失敗：{e:#}"); }
    if let Err(e) = tagger::submit(ctx, &key).await { warn!("送出標註批次失敗：{e:#}"); }
    if let Err(e) = review::poll(ctx, &key).await { warn!("匯入話題審核批次失敗：{e:#}"); }
    if let Err(e) = digest::poll(ctx, &key).await { warn!("匯入推文重點批次失敗：{e:#}"); }
    // 推文重點（文章頁「鄉民怎麼說」）：上一批匯入了就送下一批（一批最多 200 篇，受每月預算限制）
    if let Err(e) = digest::submit(ctx, &key).await { warn!("送出推文重點批次失敗：{e:#}"); }
    match topics::local_match(ctx).await {
        Ok(k) if k > 0 => info!(n = k, "新文章已先用字典比對標題"),
        Ok(_) => {}
        Err(e) => warn!("字典比對失敗：{e:#}"),
    }
    if hourly {
        match topics::prune_gone(ctx).await {
            Ok(k) if k > 0 => info!(n = k, "已清掉指向已搬走文章的話題連結"),
            Ok(_) => {}
            Err(e) => warn!("清理話題連結失敗：{e:#}"),
        }
        if let Err(e) = digest::prune_gone(ctx).await { warn!("清理推文重點失敗：{e:#}"); }
        // 話題審核：每天送一次批次（半價），結果回來就套用
        if let Err(e) = review::submit(ctx, &key).await { warn!("送出話題審核批次失敗：{e:#}"); }
        if ctx.live.get().bool("seo.quality.weekly") {
            if let Err(e) = quality::weekly(ctx, &key).await { warn!("品質抽查失敗：{e:#}"); }
        }
    }
    Ok(())
}
