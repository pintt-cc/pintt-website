//! 網站設定。
//!
//! - 每個設定在這裡登記：型別、範圍、預設值、說明。資料庫（config.settings）只存「改過的值」。
//! - 各服務每 60 秒重新讀取，不必重啟。
//! - 範圍上下限是資安／禮貌底線（例如爬蟲最快 1 秒一次、下載上限最多 50MB），後台也改不過去。
//! - 刻意不做成設定的：IP 永不公開、Cookie 安全旗標、密碼雜湊強度、稽核紀錄不可改、SSRF 防護。

use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Kind {
    Bool,
    Int { min: i64, max: i64 },
    Text { max_len: usize },
    /// 遞增的整數清單（例如複查時程）
    IntList { min: i64, max: i64, max_items: usize },
    /// IP 或 CIDR 清單
    IpList { max_items: usize },
    /// RFC 3339 時間或 null
    OptTime,
}

#[derive(Debug, Serialize)]
pub struct Def {
    pub key: &'static str,
    pub category: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    /// JSON 字面值
    #[serde(skip)]
    pub default: &'static str,
}

macro_rules! def {
    ($key:literal, $cat:literal, $label:literal, $help:literal, $kind:expr, $default:literal) => {
        Def { key: $key, category: $cat, label: $label, help: $help, kind: $kind, default: $default }
    };
}

use Kind::*;

pub static DEFS: &[Def] = &[
    // ---------- 爬蟲 ----------
    def!("crawler.scan_interval_secs", "爬蟲", "看板掃描間隔（秒）", "多久掃一次各看板的最新列表", Int { min: 15, max: 3600 }, "60"),
    def!("crawler.max_back_pages", "爬蟲", "每次最多往回翻幾頁", "", Int { min: 1, max: 50 }, "10"),
    def!("crawler.request_gap_ms", "爬蟲", "對 PTT 的請求間隔（毫秒）", "最少 1000（禮貌底線）；另加 0～500 毫秒隨機", Int { min: 1000, max: 60000 }, "1000"),
    def!("crawler.schedule_hours", "爬蟲", "複查時程（自發現起的小時數）", "遞增；最後一個時間點之後凍結",
        IntList { min: 1, max: 2160, max_items: 60 },
        "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,48,72,168,336,504,672]"),
    def!("crawler.use_allpost", "爬蟲", "用 ALLPOST 發現新文章（全部看板）", "關閉時改為逐一掃描已啟用的看板；不想收的看板可在資料庫停用", Bool, "true"),
    def!("crawler.tiered", "爬蟲", "依熱度分級觀察", "依推文速度分 5 級決定下次複查；關閉時改用上面的固定時程", Bool, "true"),
    def!("crawler.tiers.velocity", "爬蟲", "分級門檻：每小時新推文數（第 2～5 級）", "由低到高 4 個數字，例如 [1,5,20,60]：≥1 第 2 級、≥5 第 3 級、≥20 第 4 級、≥60 第 5 級；低於第一個是第 1 級（冷門）", IntList { min: 1, max: 100000, max_items: 4 }, "[1,5,20,60]"),
    def!("crawler.tiers.interval_minutes", "爬蟲", "分級間隔（分鐘，第 5～2 級）", "由短到長 4 個數字，依序是第 5、4、3、2 級；第 1 級只在固定檢查點查", IntList { min: 15, max: 10080, max_items: 4 }, "[60,120,360,1440]"),
    def!("crawler.tiers.probe_minutes", "爬蟲", "新文章試探複查（發文後幾分鐘）", "剛發文時還沒有推文，第一次擷取一定被分到第 1 級；在這些時間點各多查一次，用當時的推文速度重新分級，才不會漏掉很快就爆的文章", IntList { min: 5, max: 1440, max_items: 6 }, "[30,120]"),
    def!("crawler.tiers.checkpoints_hours", "爬蟲", "固定檢查點（自發現起的小時數）", "每一級都一定會查；須包含公開時間，最後一個之後凍結", IntList { min: 1, max: 2160, max_items: 20 }, "[24,72,672]"),
    def!("crawler.publish_after_hours", "爬蟲", "存活幾小時後定案", "爆文一變爆就公開；在這之前作者刪文，會從公開頁移除；之後刪文，仍保留公開。不能超過複查時程的最後一個時間點", Int { min: 1, max: 2160 }, "72"),
    def!("crawler.hot_threshold", "爬蟲", "爆文門檻（淨推文數）", "推 − 噓 達到這個值就進入公開層", Int { min: 1, max: 100000 }, "100"),
    // ---------- 圖片 ----------
    def!("imager.per_host_gap_ms", "圖片", "同一圖床的請求間隔（毫秒）", "最少 500", Int { min: 500, max: 60000 }, "1000"),
    def!("imager.rate_limit_pause_minutes", "圖片", "圖床回 429（請求太多）時暫停多久（分鐘）", "整個圖床暫停，期間不送請求、不算重試次數；連續被擋時每次加倍（最多 1 天），抓到一張成功就恢復。避免對限制我們的圖床一直送注定失敗的請求", Int { min: 5, max: 1440 }, "60"),
    def!("imager.catch.addr", "圖片", "代抓服務（pintt-catch）位址", "IP:埠，例如 100.64.1.2:8790。本機連某些圖床有網路問題時，改由另一台機器上的 pintt-catch 代抓；下面的「代抓網域」也要填才會生效。留空 = 不使用", Text { max_len: 64 }, "\"\""),
    def!("imager.catch.hosts", "圖片", "改由代抓服務抓取的網域", "以逗號分隔；包含子網域（填 imgur.com 也涵蓋 i.imgur.com）。這些網域仍必須在圖床白名單內。代抓服務連不上時，該圖床暫停 10 分鐘、不算重試次數。留空 = 全部直接抓", Text { max_len: 1000 }, "\"\""),
    def!("imager.max_download_mb", "圖片","單張下載上限（MB）", "最多 50", Int { min: 1, max: 50 }, "20"),
    def!("imager.min_free_gb", "圖片", "剩餘空間低於多少 GB 暫停抓圖", "", Int { min: 1, max: 1000 }, "5"),
    def!("imager.std.compress_over_kb", "圖片", "一般版：超過多少 KB 轉 WebP", "0 = 全部都轉（轉完反而變大的保留原檔）", Int { min: 0, max: 20480 }, "0"),
    def!("imager.std.max_edge", "圖片", "一般版：最長邊（像素）", "", Int { min: 320, max: 8192 }, "2048"),
    def!("imager.std.quality", "圖片", "一般版：WebP 品質", "一律使用 sharp YUV（減少文字邊緣顏色暈開）", Int { min: 30, max: 100 }, "75"),
    def!("imager.std.png_quality", "圖片", "一般版：PNG 來源的 WebP 品質", "PNG 多半是截圖，品質高一點保住小字", Int { min: 30, max: 100 }, "85"),
    def!("imager.gif.max_edge", "圖片", "一般版：動圖最長邊（像素）", "動圖縮小後轉動態 WebP", Int { min: 160, max: 2048 }, "640"),
    def!("imager.gif.quality", "圖片", "一般版：動圖 WebP 品質", "", Int { min: 30, max: 100 }, "60"),
    def!("imager.hq.max_kb", "圖片", "爆文高畫質：上限（KB）", "", Int { min: 500, max: 20480 }, "5120"),
    def!("imager.hq.max_edge", "圖片", "爆文高畫質：最長邊（像素）", "", Int { min: 640, max: 16383 }, "4096"),
    def!("imager.hq.quality", "圖片", "爆文高畫質：WebP 品質", "", Int { min: 50, max: 100 }, "90"),
    def!("imager.skip_boards", "圖片", "不備份圖片的看板", "以逗號分隔的看板名稱（不分大小寫）。這些看板的文章與推文照收，圖片只留原始連結、不下載；已存的圖若沒有其他看板引用會自動刪除。用來排除以色情內容為主的看板", Text { max_len: 1000 }, "\"japanavgirls, sex, H-GAME\""),
    def!("imager.r2.enabled", "圖片存放", "圖片存放位置：Cloudflare R2", "開＝新圖存 R2；關＝新圖存本機。兩邊的舊圖都讀得到（設定在後台「儲存與備份」頁）", Bool, "false"),
    def!("imager.r2.account_id", "圖片存放", "R2 帳號 ID", "Cloudflare 帳號 ID（32 位十六進位）", Text { max_len: 32 }, "\"\""),
    def!("imager.r2.bucket", "圖片存放", "R2 bucket 名稱", "", Text { max_len: 63 }, "\"\""),
    def!("imager.r2.migrate_local", "圖片存放", "自動把既有圖片搬到目前的存放位置", "空檔時逐批搬移，確認寫入成功後才刪除原處的檔案；搬回本機時保留至少 imager.migrate_min_free_gb 的剩餘空間", Bool, "true"),
    def!("imager.local_keep_days", "圖片存放", "冷備份：本機（或 R2）只保留最近幾天的圖", "已打包上傳到異地備份（WebDAV）的圖，超過這個天數就從本機／R2 刪掉，只留冷備份；要看時再從異地取回（幾十秒）。0 = 不刪，一直保留", Int { min: 0, max: 3650 }, "0"),
    def!("imager.migrate_min_free_gb", "圖片存放", "搬回本機時至少保留的剩餘空間（GB）", "剩餘空間低於這個值就暫停搬回本機", Int { min: 1, max: 1000 }, "5"),
    def!("backup.enabled", "備份", "每天自動備份資料庫", "", Bool, "true"),
    def!("backup.r2", "備份", "備份存放位置：Cloudflare R2", "開＝存 R2（bucket 內 backups/）；關＝存本機。備份檔一律加密", Bool, "false"),
    def!("backup.hour", "備份", "每天幾點備份（台灣時間）", "", Int { min: 0, max: 23 }, "4"),
    def!("backup.keep", "備份", "保留最近幾份", "存放位置的舊備份超過這個數量就刪除（只刪同一個存放位置的）", Int { min: 1, max: 365 }, "14"),
    def!("offsite.enabled", "備份", "異地備份（WebDAV，例如 Koofr）", "開＝把資料庫備份與備份圖片加密後，另外上傳一份到 WebDAV 空間。帳號密碼在後台「儲存與備份」頁設定", Bool, "false"),
    def!("offsite.url", "備份", "WebDAV 網址", "Koofr 是 https://app.koofr.net/dav/Koofr；Nextcloud 是 https://<主機>/remote.php/dav/files/<帳號>", Text { max_len: 300 }, "\"https://app.koofr.net/dav/Koofr\""),
    def!("offsite.folder", "備份", "WebDAV 上的資料夾", "所有檔案放在這個資料夾底下（不存在會自動建立）", Text { max_len: 100 }, "\"pintt-backup\""),
    def!("offsite.images", "備份", "異地備份也包含圖片", "每張圖個別加密上傳，檔名也是加密過的雜湊；圖片被刪除（下架、不備份看板）時異地的那份也會刪除", Bool, "true"),
    def!("offsite.keep", "備份", "異地保留最近幾份資料庫備份", "", Int { min: 1, max: 365 }, "7"),
    def!("imager.dedup.enabled", "圖片", "合併近似重複的圖片", "畫面相同、檔案不同（不同圖床、重新編碼）的圖只存一份", Bool, "true"),
    def!("imager.dedup.max_hamming", "圖片", "近似重複：感知雜湊最多差幾位元", "越小越保守", Int { min: 0, max: 4 }, "2"),
    def!("imager.dedup.max_thumb_diff", "圖片", "近似重複：縮圖平均差上限（×10）", "30 = 每像素平均差 3（0–255）", Int { min: 5, max: 50 }, "30"),
    def!("imager.dedup.trash_days", "圖片", "被合併的檔案在回收區保留幾天", "這段期間內誤合併還救得回來", Int { min: 1, max: 365 }, "14"),
    def!("imager.dedup.max_block_diff", "圖片", "近似重複：全圖任一區塊的差異上限", "擋下同模板、只差幾個字的圖；實測真重複都在 12 以下、不同圖在 20 以上", Int { min: 1, max: 20 }, "10"),
    // ---------- 後台登入 ----------
    def!("auth.max_failed_logins", "後台登入", "連續失敗幾次鎖定", "", Int { min: 3, max: 20 }, "5"),
    def!("auth.lock_minutes", "後台登入", "鎖定時間（分鐘）", "", Int { min: 1, max: 1440 }, "15"),
    def!("auth.session_idle_minutes", "後台登入", "閒置幾分鐘登出", "", Int { min: 5, max: 120 }, "15"),
    def!("auth.session_absolute_hours", "後台登入", "登入最長幾小時", "", Int { min: 1, max: 24 }, "12"),
    def!("auth.reauth_minutes", "後台登入", "重新驗證有效時間（分鐘）", "敏感操作前輸入 TOTP 後的有效時間", Int { min: 1, max: 30 }, "5"),
    // ---------- 網站 ----------
    def!("site.maintenance.enabled", "網站", "維護模式", "開啟後公開站與會員端顯示維護頁；後台、爬蟲不受影響", Bool, "false"),
    def!("site.maintenance.message", "網站", "維護訊息", "", Text { max_len: 500 }, "\"系統維護中，請稍後再來。\""),
    def!("site.maintenance.starts_at", "網站", "維護開始時間", "留空 = 立即（開啟維護模式時）", OptTime, "null"),
    def!("site.maintenance.ends_at", "網站", "維護結束時間", "留空 = 手動關閉", OptTime, "null"),
    def!("site.maintenance.allow_ips", "網站", "維護中仍可進入的 IP", "IP 或 CIDR", IpList { max_items: 50 }, "[]"),
    def!("site.public_days", "網站", "公開站顯示幾天內的爆文", "超過就從公開站下架（搜尋引擎也會移除），會員依權限仍看得到；0 = 永久公開", Int { min: 0, max: 3650 }, "30"),
    def!("site.mask_ids", "網站", "公開站遮蔽 PTT ID", "例如 octobird → octXXXXX；作者、推文、引用行都遮，暱稱不顯示。會員與後台看完整 ID", Bool, "true"),
    def!("site.mask_keep", "網站", "遮蔽時保留前幾個字", "", Int { min: 1, max: 8 }, "3"),
    def!("site.indexable", "網站", "開放搜尋引擎收錄", "正式公開時打開：robots.txt 開放爆文與看板頁、提供 sitemap.xml、頁面不再加 noindex（會員、登入、申請等頁面一律不收錄）", Bool, "false"),
    def!("site.source_url", "網站", "原始碼網址", "公開站頁尾的「原始碼」連結（AGPL：讓使用者能取得原始碼）；留空不顯示", Text { max_len: 200 }, "\"\""),
    def!("site.nav.total", "網站", "導覽列最多幾個看板", "", Int { min: 1, max: 20 }, "8"),
    def!("site.nav.fixed", "網站", "導覽列固定給長期大板的名額", "依近 30 天爆文數；其餘名額給近期熱門看板", Int { min: 0, max: 20 }, "3"),
    def!("site.nav.window_hours", "網站", "近期熱門的計算時間（小時）", "例如棒球比賽期間，棒球板會因近期爆文多而排到前面", Int { min: 6, max: 720 }, "48"),
    def!("site.page_size", "網站", "列表每頁幾篇", "", Int { min: 5, max: 100 }, "20"),
    def!("site.rate_limit_per_min", "網站", "每個 IP 每分鐘最多幾次請求", "防爬蟲大量抓取", Int { min: 30, max: 100000 }, "240"),
    // ---------- 會員 ----------
    def!("member.signup.enabled", "會員", "開放註冊", "", Bool, "true"),
    def!("member.base_url", "會員", "網站網址（驗證信裡的連結用）", "例如 https://pintt.cc；內網測試時填內網網址", Text { max_len: 200 }, "\"https://pintt.cc\""),
    def!("member.email.from", "寄信（Resend）", "寄件者", "需是 Resend 已驗證網域的地址", Text { max_len: 200 }, "\"PinTT <verify@pintt.cc>\""),
    def!("member.email.daily_limit", "寄信（Resend）", "每天最多寄幾封信", "Resend 免費方案每天 100 封；和 Resend 一樣以 UTC 日曆日計（台灣時間每天早上 8 點重置）。用完就暫停註冊與線上申請的「立即處理」，審核通知信延後寄。0 = 不限制", Int { min: 0, max: 1000000 }, "100"),
    def!("member.email.monthly_limit", "寄信（Resend）", "每月最多寄幾封信", "Resend 免費方案每月 3000 封；以 UTC 日曆月計。0 = 不限制", Int { min: 0, max: 10000000 }, "3000"),
    def!("member.email.reply_to", "寄信（Resend）", "回覆地址（Reply-To）", "收件人按「回覆」時寄到這裡（例如客服信箱）；留空 = 不設定", Text { max_len: 200 }, "\"support@pintt.cc\""),
    def!("member.turnstile.site_key", "防機器人（Turnstile）", "Cloudflare Turnstile site key", "公開的那一把；secret key 在同一區設定。留空 = 不檢查（只適合內網測試）", Text { max_len: 100 }, "\"\""),
    def!("member.session_idle_days", "會員", "閒置幾天登出", "", Int { min: 1, max: 365 }, "30"),
    def!("member.event_retention_days", "會員", "登入／註冊事件保留天數", "防濫用用", Int { min: 7, max: 365 }, "90"),
    def!("member.default.alive_new", "會員權限預設", "還在 PTT 上、未滿 3 天", "新註冊會員的預設值；每位會員可在後台個別調整", Bool, "false"),
    def!("member.default.alive_old", "會員權限預設", "還在 PTT 上、滿 3 天", "", Bool, "true"),
    def!("member.default.del_expired", "會員權限預設", "已刪除：過期（PTT 文章數上限）", "", Bool, "true"),
    def!("member.default.del_self", "會員權限預設", "已刪除：作者自刪", "", Bool, "false"),
    def!("member.default.del_mod", "會員權限預設", "已刪除：板主刪除", "", Bool, "false"),
    def!("member.default.del_unknown", "會員權限預設", "已刪除：原因不明", "", Bool, "false"),
    def!("member.default.images", "會員權限預設", "看我們備份的圖片", "", Bool, "false"),
    def!("member.default.board", "會員權限預設", "看整個看板（不只爆文）", "", Bool, "true"),
    def!("request.instant.enabled", "線上申請", "開放「立即處理」", "申請人驗證 Email 後立刻從公開站隱藏／遮蔽（可還原），管理員之後確認或駁回", Bool, "true"),
    def!("request.review.enabled", "線上申請", "開放「審核處理」", "不驗證 Email，管理員審核通過才生效；有留 Email 的會收到通過通知", Bool, "true"),
    def!("request.verify_hours", "線上申請", "驗證信有效時間（小時）", "", Int { min: 1, max: 72 }, "24"),
    def!("request.max_per_email_day", "線上申請", "同一個 Email 每天最多幾件", "防濫用", Int { min: 1, max: 100 }, "5"),
    def!("request.proof_retention_days", "線上申請", "證明圖片保留天數", "案件結案（通過、駁回、撤銷、逾期）後幾天刪除證明圖片", Int { min: 1, max: 3650 }, "90"),
    def!("request.max_per_ip_day", "線上申請", "同一個 IP 每天最多幾件", "防濫用", Int { min: 1, max: 1000 }, "10"),
    def!("privacy.pageview_retention_days", "隱私", "文章瀏覽紀錄保留天數", "僅供自保與防止濫用", Int { min: 1, max: 365 }, "30"),
    // ---------- 通知 ----------
    def!("notify.ntfy.enabled", "通知", "啟用 ntfy 通知", "", Bool, "false"),
    def!("notify.ntfy.url", "通知", "ntfy 伺服器", "", Text { max_len: 200 }, "\"https://ntfy.sh\""),
    def!("notify.ntfy.topic", "通知", "ntfy 主題", "請用一長串亂數", Text { max_len: 64 }, "\"\""),
    def!("notify.event.admin_login", "通知", "管理員登入時通知", "", Bool, "true"),
    def!("notify.event.lockout", "通知", "帳號被鎖定時通知", "", Bool, "true"),
    def!("notify.event.service_restart", "通知", "從後台重啟服務時通知", "", Bool, "true"),
    def!("notify.event.takedown", "通知", "文章撤下／清除時通知", "", Bool, "false"),
    def!("notify.event.request", "通知", "收到線上申請時通知", "立即處理的案件在 Email 驗證後通知；審核處理的案件在送出時通知", Bool, "true"),
    def!("notify.event.mail", "通知", "客服信箱收到新信時通知", "通知內容只有寄件人與主旨", Bool, "true"),
    // ---------- 客服信箱 ----------
    def!("mail.enabled", "客服信箱", "啟用客服信箱（收信與回覆）", "密碼（應用程式密碼）在同一區輸入", Bool, "false"),
    def!("mail.address", "客服信箱", "信箱地址", "也是登入帳號與回信的寄件人", Text { max_len: 100 }, "\"support@pintt.cc\""),
    def!("mail.from_name", "客服信箱", "回信顯示的寄件人名稱", "", Text { max_len: 50 }, "\"PinTT\""),
    def!("mail.imap_host", "客服信箱", "IMAP 伺服器", "收信用（SSL，埠 993）。Lark：imap.larksuite.com", Text { max_len: 100 }, "\"imap.larksuite.com\""),
    def!("mail.smtp_host", "客服信箱", "SMTP 伺服器", "寄信用（SSL，埠 465）。Lark：smtp.larksuite.com", Text { max_len: 100 }, "\"smtp.larksuite.com\""),
    def!("mail.poll_seconds", "客服信箱", "多久檢查一次新信（秒）", "", Int { min: 30, max: 3600 }, "60"),
    def!("mail.import_days", "客服信箱", "第一次連線時匯入幾天內的舊信", "之後只收新信", Int { min: 0, max: 365 }, "30"),
    // ---------- 異常偵測 ----------
    def!("ops.alert.scan_stale_minutes", "異常偵測", "爬蟲多久沒掃描看板就警告（分鐘）", "", Int { min: 5, max: 1440 }, "15"),
    def!("ops.alert.overdue_max", "異常偵測", "逾期未複查的文章超過幾篇就警告", "爬不完、落後太多", Int { min: 10, max: 1000000 }, "300"),
    def!("ops.alert.disk_free_gb", "異常偵測", "磁碟剩餘低於多少 GB 就警告", "", Int { min: 1, max: 10000 }, "8"),
    def!("ops.alert.mem_available_mb", "異常偵測", "可用記憶體低於多少 MB 就警告", "", Int { min: 50, max: 1000000 }, "300"),
    def!("ops.alert.load_per_cpu", "異常偵測", "每顆 CPU 的 15 分鐘負載超過多少（×100）就警告", "200 = 負載是 CPU 數的 2 倍", Int { min: 50, max: 10000 }, "200"),
    def!("ops.alert.login_failures_10m", "異常偵測", "10 分鐘內後台登入失敗超過幾次就警告", "可能有人在猜密碼", Int { min: 3, max: 10000 }, "20"),
    def!("ops.alert.repeat_minutes", "異常偵測", "問題持續時每隔多久再提醒（分鐘）", "", Int { min: 10, max: 10080 }, "360"),
    def!("ops.notification_retention_days", "異常偵測", "通知紀錄保留天數", "", Int { min: 1, max: 365 }, "60"),
];

pub fn def(key: &str) -> Option<&'static Def> {
    DEFS.iter().find(|d| d.key == key)
}

fn valid_ip_or_cidr(s: &str) -> bool {
    let (ip, bits) = match s.split_once('/') {
        Some((ip, b)) => (ip, Some(b)),
        None => (s, None),
    };
    let Ok(ip) = ip.parse::<std::net::IpAddr>() else { return false };
    match bits {
        None => true,
        Some(b) => b.parse::<u8>().is_ok_and(|b| b <= if ip.is_ipv4() { 32 } else { 128 }),
    }
}

/// 檢查單一設定值。回傳錯誤訊息。
pub fn validate(key: &str, v: &Value) -> Result<(), String> {
    let d = def(key).ok_or_else(|| format!("未知的設定：{key}"))?;
    match &d.kind {
        Bool => v.as_bool().map(|_| ()).ok_or("必須是 true/false".into()),
        Int { min, max } => match v.as_i64() {
            Some(n) if n >= *min && n <= *max => Ok(()),
            _ => Err(format!("必須是 {min}～{max} 的整數")),
        },
        Text { max_len } => match v.as_str() {
            Some(s) if s.chars().count() <= *max_len && !s.chars().any(|c| c.is_control() && c != '\n') => Ok(()),
            _ => Err(format!("必須是最多 {max_len} 字的文字")),
        },
        IntList { min, max, max_items } => {
            let arr = v.as_array().ok_or("必須是整數清單")?;
            if arr.is_empty() || arr.len() > *max_items {
                return Err(format!("要有 1～{max_items} 個值"));
            }
            let mut prev = i64::MIN;
            for x in arr {
                let n = x.as_i64().filter(|n| n >= min && n <= max).ok_or(format!("每個值必須是 {min}～{max}"))?;
                if n <= prev {
                    return Err("必須遞增".into());
                }
                prev = n;
            }
            Ok(())
        }
        IpList { max_items } => {
            let arr = v.as_array().ok_or("必須是清單")?;
            if arr.len() > *max_items {
                return Err(format!("最多 {max_items} 個"));
            }
            for x in arr {
                if !x.as_str().is_some_and(valid_ip_or_cidr) {
                    return Err(format!("不是合法的 IP 或 CIDR：{x}"));
                }
            }
            Ok(())
        }
        OptTime => match v {
            Value::Null => Ok(()),
            Value::String(s) if chrono::DateTime::parse_from_rfc3339(s).is_ok() => Ok(()),
            _ => Err("必須是 RFC 3339 時間或 null".into()),
        },
    }
}

/// 跨設定的一致性檢查（套用新值前，對「改完後的整組設定」呼叫）
pub fn check_consistency(s: &Settings) -> Result<(), String> {
    let hours = s.int_list("crawler.schedule_hours");
    let publish = s.int("crawler.publish_after_hours");
    if hours.last().is_none_or(|&last| publish > last) {
        return Err("公開時間不能晚於複查時程的最後一個時間點".into());
    }
    let v = s.int_list("crawler.tiers.velocity");
    if v.len() != 4 {
        return Err("分級門檻必須是 4 個數字".into());
    }
    if s.int_list("crawler.tiers.interval_minutes").len() != 4 {
        return Err("分級間隔必須是 4 個數字".into());
    }
    let cps = s.int_list("crawler.tiers.checkpoints_hours");
    if !cps.contains(&publish) {
        return Err("固定檢查點必須包含公開時間".into());
    }
    if s.int("imager.std.compress_over_kb") > s.int("imager.hq.max_kb") {
        return Err("一般版的壓縮門檻不能大於高畫質版上限".into());
    }
    if catch_addr(s.text("imager.catch.addr")).is_err() {
        return Err("代抓服務位址必須是「IP:埠」（例如 100.64.1.2:8790）或留空".into());
    }
    Ok(())
}

/// 代抓服務位址：空字串 = 不使用；否則必須是 IP:埠（不接受網域名稱，避免被 DNS 導到別處）
pub fn catch_addr(s: &str) -> Result<Option<std::net::SocketAddr>, ()> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    match s.parse::<std::net::SocketAddr>() {
        Ok(a) if a.port() != 0 && !a.ip().is_unspecified() && !a.ip().is_multicast() => Ok(Some(a)),
        _ => Err(()),
    }
}

/// `host` 是否屬於代抓網域清單（逗號分隔，含子網域）
pub fn catch_host_matches(list: &str, host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    list.split([',', ' ', '\n'])
        .map(|d| d.trim().trim_matches('.').to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .any(|d| host == d || host.ends_with(&format!(".{d}")))
}

/// 一組設定值（預設值 + 資料庫裡改過的值）
#[derive(Debug, Clone)]
pub struct Settings {
    values: HashMap<&'static str, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        let values = DEFS
            .iter()
            .map(|d| (d.key, serde_json::from_str(d.default).expect("預設值必須是合法 JSON")))
            .collect();
        Settings { values }
    }
}

impl Settings {
    /// 套用資料庫的值；不合法的值略過（沿用預設），回傳被略過的鍵。
    pub fn with_overrides(rows: impl IntoIterator<Item = (String, Value)>) -> (Settings, Vec<String>) {
        let mut s = Settings::default();
        let mut bad = Vec::new();
        for (k, v) in rows {
            match def(&k) {
                Some(d) if validate(d.key, &v).is_ok() => {
                    s.values.insert(d.key, v);
                }
                _ => bad.push(k),
            }
        }
        // 組合起來不一致：整組退回預設，避免半套設定
        if check_consistency(&s).is_err() {
            bad.push("（一致性檢查失敗，全部使用預設值）".into());
            return (Settings::default(), bad);
        }
        (s, bad)
    }

    pub fn set(&mut self, key: &str, v: Value) -> Result<(), String> {
        let d = def(key).ok_or_else(|| format!("未知的設定：{key}"))?;
        validate(key, &v)?;
        self.values.insert(d.key, v);
        Ok(())
    }

    pub fn value(&self, key: &str) -> &Value {
        self.values.get(key).unwrap_or_else(|| panic!("程式使用了未登記的設定 {key}"))
    }
    pub fn int(&self, key: &str) -> i64 {
        self.value(key).as_i64().expect("型別已驗證")
    }
    pub fn bool(&self, key: &str) -> bool {
        self.value(key).as_bool().expect("型別已驗證")
    }
    pub fn text(&self, key: &str) -> &str {
        self.value(key).as_str().unwrap_or("")
    }
    pub fn int_list(&self, key: &str) -> Vec<i64> {
        self.value(key).as_array().map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default()
    }
    pub fn str_list(&self, key: &str) -> Vec<String> {
        self.value(key)
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    }
    pub fn opt_time(&self, key: &str) -> Option<chrono::DateTime<chrono::Utc>> {
        self.value(key).as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|t| t.to_utc())
    }
}

/// 從資料庫讀取（需要 SELECT config.settings）
pub async fn load(pool: &sqlx::PgPool) -> anyhow::Result<Settings> {
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value::text FROM config.settings").fetch_all(pool).await?;
    let parsed = rows.into_iter().filter_map(|(k, v)| serde_json::from_str(&v).ok().map(|v| (k, v)));
    let (s, bad) = Settings::with_overrides(parsed);
    if !bad.is_empty() {
        tracing::warn!(?bad, "部分設定值不合法，已改用預設值");
    }
    Ok(s)
}

/// 共用的設定快取：背景每 60 秒重讀一次
#[derive(Clone)]
pub struct Live(Arc<RwLock<Arc<Settings>>>);

impl Live {
    pub async fn start(pool: sqlx::PgPool) -> anyhow::Result<Live> {
        let live = Live(Arc::new(RwLock::new(Arc::new(load(&pool).await?))));
        let l = live.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                match load(&pool).await {
                    Ok(s) => *l.0.write().unwrap() = Arc::new(s),
                    Err(e) => tracing::warn!(error = %e, "重新讀取設定失敗，沿用舊值"),
                }
            }
        });
        Ok(live)
    }

    pub fn get(&self) -> Arc<Settings> {
        self.0.read().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_are_valid_and_consistent() {
        let s = Settings::default();
        for d in DEFS {
            assert!(validate(d.key, s.value(d.key)).is_ok(), "{} 的預設值不合法", d.key);
        }
        check_consistency(&s).unwrap();
        assert_eq!(s.int_list("crawler.schedule_hours").len(), 30);
    }

    #[test]
    fn floors_and_types() {
        assert!(validate("crawler.request_gap_ms", &json!(999)).is_err(), "不能比 1 秒快");
        assert!(validate("imager.max_download_mb", &json!(51)).is_err());
        assert!(validate("crawler.schedule_hours", &json!([1, 3, 2])).is_err());
        assert!(validate("crawler.schedule_hours", &json!([])).is_err());
        assert!(validate("site.maintenance.allow_ips", &json!(["10.0.0.0/8", "::1"])).is_ok());
        assert!(validate("site.maintenance.allow_ips", &json!(["10.0.0.0/33"])).is_err());
        assert!(validate("site.maintenance.ends_at", &json!("2026-12-04T00:00:00Z")).is_ok());
        assert!(validate("site.maintenance.message", &json!("a\u{0}b")).is_err());
        assert!(validate("nope", &json!(1)).is_err());
    }

    #[test]
    fn bad_overrides_fall_back() {
        let (s, bad) = Settings::with_overrides([
            ("crawler.hot_threshold".to_string(), json!(50)),
            ("crawler.request_gap_ms".to_string(), json!(10)),
        ]);
        assert_eq!(s.int("crawler.hot_threshold"), 50);
        assert_eq!(s.int("crawler.request_gap_ms"), 1000);
        assert_eq!(bad, vec!["crawler.request_gap_ms".to_string()]);
        // 不一致：公開時間晚於最後一次複查 → 整組用預設
        let (s, bad) = Settings::with_overrides([("crawler.publish_after_hours".to_string(), json!(2000))]);
        assert_eq!(s.int("crawler.publish_after_hours"), 72);
        assert!(!bad.is_empty());
    }

    #[test]
    fn catch_settings() {
        assert_eq!(catch_addr(""), Ok(None));
        assert_eq!(catch_addr(" 100.64.1.2:8790 "), Ok(Some("100.64.1.2:8790".parse().unwrap())));
        assert!(catch_addr("[fd00::1]:8790").unwrap().is_some());
        for bad in ["catch.local:8790", "100.64.1.2", "100.64.1.2:0", "0.0.0.0:8790", "http://100.64.1.2:8790"] {
            assert!(catch_addr(bad).is_err(), "{bad} 應不合法");
        }
        let mut s = Settings::default();
        s.set("imager.catch.addr", json!("nope")).unwrap();
        assert!(check_consistency(&s).is_err());

        assert!(catch_host_matches("imgur.com", "i.imgur.com"));
        assert!(catch_host_matches(" foo.com , IMGUR.com ", "imgur.com"));
        assert!(!catch_host_matches("imgur.com", "notimgur.com"));
        assert!(!catch_host_matches("imgur.com", "imgur.com.evil.net"));
        assert!(!catch_host_matches("", "imgur.com"));
    }
}
