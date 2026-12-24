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
    def!("crawler.request_gap_ms", "爬蟲", "對 PTT 的請求間隔（毫秒）", "最少 1000（禮貌底線）", Int { min: 1000, max: 60000 }, "1000"),
    def!("crawler.schedule_hours", "爬蟲", "複查時程（自發現起的小時數）", "遞增；最後一個時間點之後凍結",
        IntList { min: 1, max: 2160, max_items: 60 },
        "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,48,72,168,336,504,672]"),
    def!("crawler.use_allpost", "爬蟲", "用 ALLPOST 發現新文章（全部看板）", "關閉時改為逐一掃描已啟用的看板；不想收的看板可在資料庫停用", Bool, "true"),
    def!("crawler.tiered", "爬蟲", "依熱度分級觀察", "依推文速度分 5 級決定下次複查；關閉時改用上面的固定時程", Bool, "true"),
    def!("crawler.tiers.velocity", "爬蟲", "分級門檻：每小時新推文數（第 2～5 級）", "由低到高 4 個數字，例如 [1,5,20,60]：≥1 第 2 級、≥5 第 3 級、≥20 第 4 級、≥60 第 5 級；低於第一個是第 1 級（冷門）", IntList { min: 1, max: 100000, max_items: 4 }, "[1,5,20,60]"),
    def!("crawler.tiers.interval_minutes", "爬蟲", "分級間隔（分鐘，第 5～2 級）", "由短到長 4 個數字，依序是第 5、4、3、2 級；第 1 級只在固定檢查點查", IntList { min: 15, max: 10080, max_items: 4 }, "[60,120,360,1440]"),
    def!("crawler.tiers.probe_minutes", "爬蟲", "新文章試探複查（發文後幾分鐘）", "剛發文時還沒有推文，第一次擷取一定被分到第 1 級；在這些時間點各多查一次，用當時的推文速度重新分級，才不會漏掉很快就爆的文章", IntList { min: 5, max: 1440, max_items: 6 }, "[30,120]"),
    def!("crawler.tiers.checkpoints_hours", "爬蟲", "固定檢查點（自發現起的小時數）", "每一級都一定會查；須包含公開時間，最後一個之後凍結", IntList { min: 1, max: 2160, max_items: 20 }, "[24,72,672]"),
    def!("crawler.tiers.cold_final_only", "爬蟲", "冷門文略過中間複查（只留第 28 天最終點）", "開＝第 1 級冷門非公開文章略過試探與 24h／72h 中間複查，直跳最後一個檢查點（第 28 天），熱門文章仍由熱度掃描自動喚醒；大幅騰出額度給補舊文", Bool, "true"),
    def!("crawler.hot_first_day_minutes", "爬蟲", "爆文發文後 24 小時內的複查間隔（分鐘）", "爆文在這段期間至少每隔這麼久查一次，熱度曲線與推文比較完整", Int { min: 15, max: 1440 }, "60"),
    def!("crawler.formula.enabled", "爬蟲", "依推文速度連續調整複查間隔（取代分級）", "開啟後不再用上面的 5 級門檻與間隔，改成「預計累積一定數量的新推文時再查」；固定檢查點、試探複查、爆文第一天規則照舊。關閉就回到分級", Bool, "false"),
    def!("crawler.formula.target_pushes", "爬蟲", "公式：每次複查預計的新推文數", "下次間隔 ＝ 這個數 ÷ 每小時新推文數。越大查得越少", Int { min: 1, max: 1000 }, "15"),
    def!("crawler.formula.min_minutes", "爬蟲", "公式：最短間隔（分鐘）", "", Int { min: 15, max: 1440 }, "15"),
    def!("crawler.formula.age_hours", "爬蟲", "公式：文章年齡分段（發文後小時數）", "由小到大，和下一項一一對應；超過最後一段後只在固定檢查點查", IntList { min: 1, max: 2160, max_items: 6 }, "[6,24,72]"),
    def!("crawler.formula.cap_minutes", "爬蟲", "公式：各年齡段的最長間隔（分鐘）", "有在推文的文章，最久隔這麼久一定再查；速度慢到連最長間隔都等不到預計推文數的文章，視為冷門，只在固定檢查點查", IntList { min: 15, max: 10080, max_items: 6 }, "[180,360,1440]"),
    def!("crawler.formula.load_percent", "爬蟲", "公式：請求量上限（佔最大處理量的百分比）", "預估下一小時的複查量超過這個比例時，自動把間隔等比例拉長（最多 4 倍）", Int { min: 10, max: 100 }, "70"),
    def!("crawler.heat_scan.enabled", "爬蟲", "用看板列表的推文數提早複查", "定期翻看板列表頁讀每篇的推文數（一頁 20 篇），推文數跳升或接近爆文門檻的文章立刻複查，不必等下一個檢查點", Bool, "true"),
    def!("crawler.heat_scan.interval_minutes", "爬蟲", "看板列表掃描間隔（分鐘）", "", Int { min: 10, max: 180 }, "30"),
    def!("crawler.heat_scan.hours", "爬蟲", "看板列表往回看幾小時內的文章", "", Int { min: 1, max: 48 }, "12"),
    def!("crawler.heat_scan.max_pages", "爬蟲", "每個看板最多翻幾頁", "八卦板 12 小時約 20 頁", Int { min: 1, max: 60 }, "25"),
    def!("crawler.heat_scan.boards", "爬蟲", "掃描幾個看板", "最近 7 天出過爆文的看板，爆文多的優先", Int { min: 1, max: 50 }, "15"),
    def!("crawler.heat_scan.jump", "爬蟲", "推文數比上次多幾則就提早複查", "列表上的淨推文數比我們上次擷取時多了這麼多；另外，一越過公開門檻（淨推文超過 5）也會立刻複查", Int { min: 1, max: 100 }, "10"),
    def!("crawler.sweep.enabled", "爬蟲", "全面掃描：推文數有變動的文章才複查", "定期翻過所有看板的列表頁（一頁 20 篇、一次請求），列表上的推文數和我們存的不一樣才去重抓那一篇。冷門文章略過中間複查時，靠它補上後來才有人推的文章", Bool, "true"),
    def!("crawler.sweep.interval_hours", "爬蟲", "全面掃描間隔（小時）", "72 小時內的文章約 1,000 頁列表；間隔越短、推文數越即時，補舊文能用的額度越少", Int { min: 1, max: 48 }, "6"),
    def!("crawler.sweep.hours", "爬蟲", "全面掃描往回看幾小時內的文章", "要補回更早漏掉的可以暫時調大（7 天約 2,000 頁）", Int { min: 12, max: 240 }, "72"),
    def!("crawler.sweep.max_pages", "爬蟲", "全面掃描每個看板最多翻幾頁", "八卦板 72 小時約 120 頁", Int { min: 1, max: 600 }, "200"),
    def!("crawler.publish_after_hours", "爬蟲", "存活幾小時後定案", "爆文一變爆就公開；在這之前作者刪文，會從公開頁移除；之後刪文，仍保留公開。不能超過複查時程的最後一個時間點", Int { min: 1, max: 2160 }, "72"),
    def!("crawler.hot_threshold", "爬蟲", "爆文門檻（淨推文數）", "推 − 噓 達到這個值就進入公開層", Int { min: 1, max: 100000 }, "100"),
    def!("backfill.enabled", "補舊文", "補舊文（從 pttweb 由新往舊）", "從 pttweb.cc 的看板列表由新往舊，把開站前的文章補進來（包括 PTT 上已過期回收或刪除的）。用自己的連線與速度，不佔用對 PTT 的請求額度。補回的文章只抓一次、不複查、不抓圖片（連結預覽只存文字、縮網址照查），公開站不顯示，只有權限會員看得到；pttweb 標「已刪文」的當作已刪除（原因不明）", Bool, "false"),
    def!("backfill.boards", "補舊文", "要補的看板", "以逗號分隔（不分大小寫）；* = 所有已收錄的看板（最近有人發文的）。各看板輪流，同時並進，從最新一頁翻到最舊", Text { max_len: 1000 }, "\"Gossiping, Baseball, C_Chat, Stock, NBA, HatePolitics\""),
    def!("backfill.min_push", "補舊文", "只補推文數至少這麼多的文章", "看板列表上的淨推文數：-100 = 全部；0 = 推噓相抵以上；100 = 只補爆文。低於這個數的，取出排入時略過，之後調低也不會回頭補", Int { min: -100, max: 100 }, "100"),
    def!("backfill.staged", "補舊文", "分階段自動補爬（小板 → 大板依推文數 → 買賣徵求類）", "開＝依序：① 剩餘篇數 ≤ 小板上限的看板由小到大全收；大板的列表只翻一次存起來，再依推文數 ② 50 以上 ③ 30～49 ④ 10～29 ⑤ 其餘；⑥ 最後才補的看板。關＝全部看板輪流、不分推文數", Bool, "true"),
    def!("backfill.small_board_max", "補舊文", "第 1 階段：小型看板篇數上限", "剩餘篇數小於等於此值的看板，優先由小到大全收不限推文數（0 = 跳過第 1 階段）", Int { min: 0, max: 500000 }, "10000"),
    def!("backfill.last_boards", "補舊文", "第 6 階段：最後才補的看板", "買賣、徵求、票券、租屋、打工這類看板，不管大小都排到最後。以逗號分隔（不分大小寫）；空白 = 沒有", Text { max_len: 1000 }, "\"Wanted, MacShop, Gamesale, mobilesales, BabyProducts, Drama-Ticket, HelpBuy, AllTogether, HardwareSale, part-time, give, DC_SALE, Rent_tao, Clothes, CarShop, equal_change, car-pool, SportsShop, BikerShop, Rent_apart, Perfume_Shop, BeautyMarket, HomeTeach, THSRshare, aqua-shop, job, model, littlegift, need_student, CPBL_ticket, barterbooks, Music-Sell, egg-exchange, photo-buy, LicenseShop, AC_Sale, bicycleshop, Rent_ya, TVCard, Free_box, memento\""),
    def!("backfill.pttweb_gap_ms", "補舊文", "對 pttweb 的請求間隔（毫秒）", "最少 1000。和對 PTT 的間隔分開計算", Int { min: 1000, max: 60000 }, "2000"),
    def!("backfill.moptt_enabled", "補舊文", "啟用 moptt.tw 歷史補爬分流", "開＝獨立以 moptt.tw 補 7 天前以上的歷史舊文（含完整推文與推文 IP，不抓圖片）；遇到 404 自動退回其他來源", Bool, "true"),
    def!("backfill.moptt_gap_ms", "補舊文", "對 moptt 的請求間隔（毫秒）", "最少 1000。和其他來源分開計算", Int { min: 1000, max: 60000 }, "1000"),
    def!("backfill.pttbest_enabled", "補舊文", "啟用 ptt.best（2025+）無損分流", "開＝獨立以 www.ptt.best 補 2025 年以後的文章（原版 HTML，含作者 IP 與完整推文，不抓圖片）；未收錄時自動退回其他來源", Bool, "true"),
    def!("backfill.pttbest_gap_ms", "補舊文", "對 ptt.best 的請求間隔（毫秒）", "最少 1000。和其他來源分開計算", Int { min: 1000, max: 60000 }, "1000"),
    def!("backfill.max_db_gb", "補舊文", "資料庫超過多少 GB 就暫停補檔", "保護硬碟：超過就停，調高或騰出空間後自動繼續", Int { min: 1, max: 10000 }, "30"),
    // ---------- 圖片 ----------
    def!("imager.per_host_gap_ms", "圖片", "同一圖床的請求間隔（毫秒）", "最少 500", Int { min: 500, max: 60000 }, "1000"),
    def!("imager.rate_limit_pause_minutes", "圖片", "圖床回 429（請求太多）時暫停多久（分鐘）", "整個圖床暫停，期間不送請求、不算重試次數；連續被擋時每次加倍（最多 1 天），抓到一張成功就恢復。避免對限制我們的圖床一直送注定失敗的請求", Int { min: 5, max: 1440 }, "60"),
    def!("imager.catch.addr", "圖片", "代抓服務（pintt-catch）位址", "IP:埠，例如 100.64.1.2:8790。本機連某些圖床有網路問題時，改由另一台機器上的 pintt-catch 代抓；下面的「代抓網域」也要填才會生效。留空 = 不使用", Text { max_len: 64 }, "\"\""),
    def!("imager.catch.hosts", "圖片", "改由代抓服務抓取的網域", "以逗號分隔；包含子網域（填 imgur.com 也涵蓋 i.imgur.com）。這些網域仍必須在圖床白名單內。代抓服務連不上時，該圖床暫停 10 分鐘、不算重試次數。留空 = 全部直接抓", Text { max_len: 1000 }, "\"\""),
    def!("imager.max_download_mb", "圖片", "單張下載上限（MB）", "壓縮前的原檔上限，只是保護記憶體（imager 容器 1 GB）；是否備份看壓縮後的大小（一般版壓縮後上限）。最多 100", Int { min: 1, max: 100 }, "50"),
    def!("imager.min_free_gb", "圖片", "剩餘空間低於多少 GB 暫停抓圖", "", Int { min: 1, max: 1000 }, "5"),
    def!("imager.std.compress_over_kb", "圖片", "一般版：超過多少 KB 轉 WebP", "0 = 全部都轉（轉完反而變大的保留原檔）", Int { min: 0, max: 20480 }, "0"),
    def!("imager.std.max_edge", "圖片", "一般版：最長邊（像素）", "", Int { min: 320, max: 8192 }, "2048"),
    def!("imager.std.quality", "圖片", "一般版：WebP 品質", "一律使用 sharp YUV（減少文字邊緣顏色暈開）", Int { min: 30, max: 100 }, "75"),
    def!("imager.std.max_kb", "圖片", "一般版：壓縮後上限（KB）", "先壓縮（必要時再降品質、縮尺寸）仍超過才不備份，標成「太大」", Int { min: 500, max: 20480 }, "10240"),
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
    def!("imager.local_keep_days", "圖片存放", "本機只保留最近幾天的圖（更舊的只放冷儲存）", "本機留近期的圖給網站與 App 直接讀取；已打包上傳到冷儲存（WebDAV）的圖，超過這個天數就從本機／R2 刪掉，只留冷儲存；要看時再從冷儲存取回（幾十秒）。0 = 不刪，一直保留", Int { min: 0, max: 3650 }, "0"),
    def!("imager.migrate_min_free_gb", "圖片存放", "搬回本機時至少保留的剩餘空間（GB）", "剩餘空間低於這個值就暫停搬回本機", Int { min: 1, max: 1000 }, "5"),
    def!("archive.enabled", "舊文冷儲存", "啟用舊文冷儲存", "將補回的舊文搬到冷儲存；一般文章依下方的保留天數設定搬移。會員可排隊取回已搬移的文章", Bool, "false"),
    def!("archive.keep_days", "舊文冷儲存", "一般文章保留天數", "0 = 不依發文時間搬移。正數至少 7 天，且比複查時程的最後一個檢查點多 2 天。補回的舊文照常搬到冷儲存", Int { min: 0, max: 3650 }, "0"),
    def!("archive.cache_mb", "舊文冷儲存", "取回的舊文與索引快取上限（MB）", "超過就先清最久沒人看的", Int { min: 10, max: 10000 }, "300"),
    def!("backup.site_offsite_keep", "備份", "網站資料備份：冷儲存保留幾份", "開了冷儲存時，網站資料（不含文章推文）每小時加密上傳一份", Int { min: 1, max: 720 }, "24"),
    def!("backup.enabled", "備份", "每天自動備份資料庫", "", Bool, "true"),
    def!("backup.r2", "備份", "備份存放位置：Cloudflare R2", "開＝存 R2（bucket 內 backups/）；關＝存本機。備份檔一律加密", Bool, "false"),
    def!("backup.hour", "備份", "每天幾點備份（台灣時間）", "", Int { min: 0, max: 23 }, "4"),
    def!("backup.keep", "備份", "保留最近幾份", "存放位置的舊備份超過這個數量就刪除（只刪同一個存放位置的）", Int { min: 1, max: 365 }, "14"),
    def!("offsite.enabled", "備份", "冷儲存（WebDAV，例如 Koofr）", "開＝把資料庫備份與備份圖片加密後，另外上傳一份到 WebDAV 空間。帳號密碼在後台「儲存與備份」頁設定", Bool, "false"),
    def!("offsite.url", "備份", "WebDAV 網址", "Koofr 是 https://app.koofr.net/dav/Koofr；Nextcloud 是 https://<主機>/remote.php/dav/files/<帳號>", Text { max_len: 300 }, "\"https://app.koofr.net/dav/Koofr\""),
    def!("offsite.folder", "備份", "WebDAV 上的資料夾", "所有檔案放在這個資料夾底下（不存在會自動建立）", Text { max_len: 100 }, "\"pintt-backup\""),
    def!("offsite.images", "備份", "冷儲存也包含圖片", "每張圖個別加密上傳，檔名也是加密過的雜湊；圖片被刪除（下架、不備份看板）時冷儲存的那份也會刪除", Bool, "true"),
    def!("offsite.keep", "備份", "冷儲存保留最近幾份資料庫備份", "", Int { min: 1, max: 365 }, "7"),
    def!("imager.dedup.enabled", "圖片", "合併近似重複的圖片", "畫面相同、檔案不同（不同圖床、重新編碼）的圖只存一份", Bool, "true"),
    def!("imager.dedup.max_hamming", "圖片", "近似重複：感知雜湊最多差幾位元", "越小越保守", Int { min: 0, max: 4 }, "2"),
    def!("imager.dedup.max_thumb_diff", "圖片", "近似重複：縮圖平均差上限（×10）", "30 = 每像素平均差 3（0–255）", Int { min: 5, max: 50 }, "30"),
    def!("imager.dedup.trash_days", "圖片", "被合併的檔案在回收區保留幾天", "這段期間內誤合併還救得回來", Int { min: 1, max: 365 }, "14"),
    def!("imager.dedup.max_block_diff", "圖片", "近似重複：全圖任一區塊的差異上限", "擋下同模板、只差幾個字的圖；實測真重複都在 12 以下、不同圖在 20 以上", Int { min: 1, max: 20 }, "10"),
    def!("imager.thumb.keep_days", "圖片", "公開首頁卡片縮圖保留幾天", "近期公開文章卡片上的前 4 張圖（imgur、YouTube、動圖、本來就小的圖除外），由本站從備份的圖做成小張 WebP 給首頁卡片用，放大與內文仍連原圖床；依發文時間超過這個天數就刪掉、卡片改回原圖。0 = 不做縮圖（已做的也刪掉）", Int { min: 0, max: 60 }, "14"),
    // ---------- 梗圖牆 ----------
    def!("memes.enabled", "梗圖牆", "開放梗圖牆", "公開站 /memes：整理最近 31 天推文裡反覆出現的圖，依多少人用過排行。關閉後梗圖牆與梗圖頁回 404、入口隱藏", Bool, "true"),
    def!("memes.exclude_boards", "梗圖牆", "不收哪些看板的推文", "以逗號分隔的看板名稱（不分大小寫）。預設排除政黑板，以及以真人照片或成人內容為主的看板", Text { max_len: 1000 }, "\"HatePolitics, Beauty, sex, japanavgirls, H-GAME\""),
    def!("memes.min_articles", "梗圖牆", "至少出現在幾篇文章才上牆", "數字越小圖越多，但越容易出現私人照片與一次性的截圖", Int { min: 2, max: 20 }, "3"),
    def!("memes.ai.enabled", "梗圖牆", "AI 辨識梗圖文字（Claude）", "讀出圖上的文字、取標題與說明，並判斷文字相同或畫面相近的圖是不是同一張。只送公開梗圖的縮圖。費用算在 SEO 的每月上限裡；沒辨識過的梗圖頁不給搜尋引擎收錄", Bool, "true"),
    def!("memes.ai.model", "梗圖牆", "辨識用的模型", "", Text { max_len: 64 }, "\"claude-haiku-5-5\""),
    def!("memes.min_users", "梗圖牆", "至少幾個人用過才上牆", "擋掉同一個人到處貼的圖", Int { min: 1, max: 20 }, "2"),
    // ---------- 後台登入 ----------
    def!("auth.max_failed_logins", "後台登入", "連續失敗幾次鎖定", "", Int { min: 3, max: 20 }, "5"),
    def!("auth.lock_minutes", "後台登入", "鎖定時間（分鐘）", "", Int { min: 1, max: 1440 }, "15"),
    def!("auth.session_idle_minutes", "後台登入", "閒置幾分鐘登出", "4320 = 3 天", Int { min: 5, max: 10080 }, "4320"),
    def!("auth.session_absolute_hours", "後台登入", "登入最長幾小時（之後要重新登入）", "72 = 3 天；登入的 cookie 也保留這麼久，關掉瀏覽器不會登出", Int { min: 1, max: 720 }, "72"),
    def!("auth.reauth_minutes", "後台登入", "重新驗證有效時間（分鐘）", "敏感操作前輸入 TOTP 後的有效時間", Int { min: 1, max: 30 }, "5"),
    // ---------- 連結預覽 ----------
    def!("links.preview_enabled", "連結預覽", "文章裡的連結顯示預覽卡片", "由 pintt-imager 讀取網頁的標題、說明和分享圖。圖片來源允許時儲存縮圖，其他圖片由讀者瀏覽器直接載入", Bool, "true"),
    def!("links.preview_hosts", "連結預覽", "要顯示預覽的網域", "以逗號或換行分隔；包含子網域（填 udn.com 也涵蓋 money.udn.com）。只處理最近 30 天出現的連結，同一網域每 3 秒最多一次", Text { max_len: 6000 }, "\"ltn.com.tw, udn.com, ettoday.net, setn.com, chinatimes.com, tvbs.com.tw, cna.com.tw, storm.mg, nownews.com, pts.org.tw, mirrormedia.mg, ctwant.com, ftvnews.com.tw, ebc.net.tw, cts.com.tw, ttv.com.tw, newtalk.tw, rti.org.tw, thenewslens.com, twreporter.org, businesstoday.com.tw, cw.com.tw, cnyes.com, technews.tw, bnext.com.tw, inside.com.tw, news.yahoo.com, tw.news.yahoo.com, tw.stock.yahoo.com, movie.yahoo.com.tw, sports.yahoo.com, gamer.com.tw, 4gamers.com.tw, wikipedia.org, bbc.com, cnn.com, reuters.com, nikkei.com, nytimes.com, theverge.com, github.com, x.com, twitter.com, news.nextapple.com, ctee.com.tw, epochtimes.com, hk01.com, store.steampowered.com, twitch.tv, nba.com, instagram.com, facebook.com, threads.net, threads.com, youtube.com, youtu.be, reddit.com, dcard.tw, mobile01.com, plurk.com, vocus.cc, medium.com, substack.com, bsky.app, bilibili.com, nicovideo.jp, tiktok.com, pixiv.net, soundcloud.com, spotify.com, upmedia.mg, taiwannews.com.tw, focustaiwan.tw, peopo.org, fountmedia.io, gvm.com.tw, commonhealth.com.tw, wealth.com.tw, businessweekly.com.tw, cool3c.com, techbang.com, ithome.com.tw, kpopn.com, today.line.me, apnews.com, theguardian.com, washingtonpost.com, wsj.com, bloomberg.com, cnbc.com, forbes.com, techcrunch.com, arstechnica.com, wired.com, ign.com, polygon.com, kotaku.com, eurogamer.net, famitsu.com, 4gamer.net, espn.com, mlb.com, f1.com, formula1.com, myanimelist.net, anilist.co, pchome.com.tw, momoshop.com.tw, books.com.tw, shopee.tw, amazon.com, amazon.co.jp, ruten.com.tw, coupang.com, stackoverflow.com, gitlab.com, huggingface.co, arxiv.org, npmjs.com, crates.io, pypi.org, apple.com, play.google.com\""),
    def!("links.preview_all", "連結預覽", "所有網站都顯示預覽", "開啟：抓文章裡所有網站的 HTTPS 連結預覽（圖床、縮網址服務、PTT 本站除外）。關閉：只抓清單內的網域。一般文章的預覽縮圖僅在圖片來源允許抓取時轉存，其他保留圖片網址；不備份網頁。", Bool, "false"),
    def!("links.shortlinks_enabled", "連結預覽", "還原縮網址", "由 pintt-imager 查出文章裡縮網址實際指向的網址並存下來，文章頁顯示在連結旁邊；只讀轉址回應，不下載目的網頁", Bool, "true"),
    def!("links.shorteners", "連結預覽", "縮網址服務的網域", "以逗號或換行分隔；包含子網域。同一網域每 3 秒最多查一次；還原後的網址若在預覽網域清單內，也會顯示預覽卡片", Text { max_len: 4000 }, "\"reurl.cc, bit.ly, tinyurl.com, goo.gl, lurl.cc, pse.is, ppt.cc, shorturl.at, lihi.cc, lihi1.cc, lihi1.com, lihi2.cc, lihi3.cc, is.gd, v.gd, lin.ee, forms.gle, t.co, ow.ly, buff.ly, cutt.ly, rebrand.ly, t.ly, tiny.cc, 0rz.tw, amzn.to, fb.me, dlvr.it, x.gd, s.id, shorturl.asia, b23.tv, da.gd, bely.cc, fb.watch, ig.me, pin.it, redd.it, spoti.fi, amzn.asia, a.co, g.co, goo.gle, maps.app.goo.gl, page.link, risu.io, wp.me, nyti.ms, bbc.in, reut.rs, apple.co, aka.ms, s.shopee.tw, shp.ee, momo.dm, r10.to, rb.gy, tiny.one, short.gy, dub.sh, url.tw, 4fun.tw, picsee.io, psee.io, pros.is, t.cn, xhslink.com, v.douyin.com, vm.tiktok.com, vt.tiktok.com\""),
    // ---------- 網站 ----------
    def!("site.maintenance.enabled", "網站", "維護模式", "開啟後公開站與會員端顯示維護頁；後台、爬蟲不受影響", Bool, "false"),
    def!("site.maintenance.message", "網站", "維護訊息", "", Text { max_len: 500 }, "\"系統維護中，請稍後再來。\""),
    def!("site.maintenance.starts_at", "網站", "維護開始時間", "留空 = 立即（開啟維護模式時）", OptTime, "null"),
    def!("site.maintenance.ends_at", "網站", "維護結束時間", "留空 = 手動關閉", OptTime, "null"),
    def!("site.maintenance.allow_ips", "網站", "維護中仍可進入的 IP", "IP 或 CIDR", IpList { max_items: 50 }, "[]"),
    def!("site.public_days", "網站", "公開站顯示幾天內的爆文", "超過就從公開站下架（搜尋引擎也會移除），會員依權限仍看得到；0 = 永久公開", Int { min: 0, max: 3650 }, "30"),
    def!("site.mask_ids", "網站", "公開站遮蔽 PTT ID", "例如 octobird → octXXXXX；作者、推文、引用行都遮，暱稱不顯示。會員與後台看完整 ID", Bool, "true"),
    def!("site.mask_keep", "網站", "遮蔽時保留前幾個字", "", Int { min: 1, max: 8 }, "3"),
    def!("site.indexable", "網站", "開放搜尋引擎收錄", "正式公開時打開：robots.txt 開放爆文與看板頁、提供 sitemap.xml；符合收錄規則的公開文章與列表才會開放收錄", Bool, "false"),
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
    // ---------- SEO ----------
    def!("seo.indexnow.enabled", "SEO", "新公開文章通知搜尋引擎（IndexNow）", "Bing、Yandex、Naver 等支援；Google 不支援。網站開放收錄（site.indexable）時才會送", Bool, "true"),
    def!("seo.tagger.enabled", "SEO", "自動標註話題（Claude）", "公開文章交給 Claude 抽出人名、名稱、事件、地點、物品（用批次處理，約 1 小時內完成；舊文章會逐批補齊），新話題再由審核模型決定啟用、合併或拒絕。金鑰在同一區設定", Bool, "false"),
    def!("seo.tagger.model", "SEO", "標註用的模型", "逐篇標註，量大，用便宜的模型", Text { max_len: 64 }, "\"claude-haiku-5-5\""),
    def!("seo.review.model", "SEO", "審核用的模型", "審核新話題（啟用／合併／拒絕）與每週品質抽查，量少，用較強的模型", Text { max_len: 64 }, "\"claude-opus-5-5\""),
    def!("seo.digest.enabled", "SEO", "整理推文重點（Claude）", "文章頁顯示「鄉民怎麼說」：Claude 整理推文的主要看法（發文 6 小時後、推文數達到下面的門檻，每篇一次，用批次）。不會把推文者的 ID 送給 Claude。要先開啟自動標註話題", Bool, "false"),
    def!("seo.digest.min_pushes", "SEO", "推文重點：至少幾則推文", "推文數（推＋噓＋→）達到這個數字的公開文章才整理，不限爆文。每篇約 0.0004 美元：門檻 50 約每天 290 篇、每月 3.5 美元；門檻 100 約每天 140 篇、每月 1.7 美元", Int { min: 30, max: 1000 }, "50"),
    def!("seo.quality.weekly", "SEO", "每週抽查標註品質", "審核模型每週評分 30 篇近期標註，結果在後台「話題」頁", Bool, "true"),
    def!("seo.budget.monthly_usd", "SEO", "每月費用上限（美元）", "依用量估算；本月超過就暫停所有 Claude 呼叫，下個月自動恢復", Int { min: 1, max: 1000 }, "30"),
    def!("seo.topics.min_articles", "SEO", "話題至少幾篇公開文章才產生頁面", "也是送審的門檻；太少的頁面對收錄不利", Int { min: 1, max: 100 }, "3"),
    // ---------- 社群素材（手動貼到 Threads／IG／FB） ----------
    def!("social.enabled", "社群素材", "每天準備社群貼文素材（Claude）", "每天挑幾則有「鄉民怎麼說」的爆文（加上當天的梗圖、最熱的連結），由 Claude 寫好 Threads、Facebook、Instagram 三種文案，到後台「社群」頁複製貼上。只送標題與推文重點給模型，不送內文與任何 ID。費用算在 SEO 的每月上限裡（一天不到 0.01 美元）", Bool, "false"),
    def!("social.daily_count", "社群素材", "每天挑幾篇文章", "同一個看板最多 2 篇；不夠就少給", Int { min: 1, max: 20 }, "6"),
    def!("social.generate_hour", "社群素材", "每天幾點準備（台北時間）", "到了這個整點之後準備當天的素材；也可以在「社群」頁按「現在產生」", Int { min: 0, max: 23 }, "9"),
    def!("social.include_memes", "社群素材", "加一張當天最多人用的梗圖", "AI 讀過、沒有疑慮的才會挑", Bool, "true"),
    def!("social.include_links", "社群素材", "加一個當天討論最熱的連結", "和「轉貼排行」的今日榜同一個標準", Bool, "true"),
    def!("social.confirm_boards", "社群素材", "一律標成「需確認」的看板", "以逗號分隔（不分大小寫）。這些看板的文章不會被藏起來，只是預設收合、提醒你先看過再決定要不要貼", Text { max_len: 300 }, "\"HatePolitics\""),
    def!("social.model", "社群素材", "寫文案用的模型", "", Text { max_len: 64 }, "\"claude-haiku-5-5\""),
    // ---------- 頻道推播（Telegram／Discord） ----------
    def!("feed.telegram.enabled", "頻道推播", "上首頁即時熱門的文章發到 Telegram 頻道", "只要上過首頁「即時熱門」第一頁就發一則，不論是不是爆文（近三天約每天 40～60 則）。要先設定機器人 token 與頻道 ID（在這個分類下方），並把機器人加為頻道管理員。開啟之後才上榜的文章才會發，不補發之前的", Bool, "false"),
    def!("feed.discord.enabled", "頻道推播", "上首頁即時熱門的文章發到 Discord 頻道", "和 Telegram 同一批文章。要先設定頻道的 Webhook 網址（在這個分類下方）。開啟之後才上榜的文章才會發，不補發之前的", Bool, "false"),
    def!("feed.max_per_hour", "頻道推播", "每個頻道每小時最多幾則", "保險用的上限：平常一小時最多 7 則左右上榜，預設不會被擋到。超過時留推文最多的，其餘略過，不排隊補發", Int { min: 1, max: 60 }, "12"),
    def!("feed.exclude_boards", "頻道推播", "不發哪些看板", "以逗號分隔（不分大小寫）", Text { max_len: 300 }, "\"HatePolitics\""),
    def!("feed.quiet_from", "頻道推播", "安靜時段：幾點開始（台北時間）", "安靜時段只發「最近一小時增加的推文」達到下面門檻的文章（半夜的地震文照發）；開始與結束相同 = 沒有安靜時段", Int { min: 0, max: 23 }, "0"),
    def!("feed.quiet_to", "頻道推播", "安靜時段：幾點結束（台北時間）", "", Int { min: 0, max: 23 }, "0"),
    def!("feed.quiet_min_gain", "頻道推播", "安靜時段：一小時增加幾則推文以上才發", "上榜後會持續看它的增加量，一衝過這個數就發；上榜超過 2 小時還沒到的就不發了。0 = 安靜時段一律不發", Int { min: 0, max: 1000 }, "30"),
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
    let ages = s.int_list("crawler.formula.age_hours");
    if ages.is_empty() || ages.len() != s.int_list("crawler.formula.cap_minutes").len() {
        return Err("公式的年齡分段與最長間隔數量必須相同".into());
    }
    if ages.windows(2).any(|w| w[0] >= w[1]) {
        return Err("公式的年齡分段必須由小到大".into());
    }
    let keep_days = s.int("archive.keep_days");
    if let Some(last) = s.int_list("crawler.tiers.checkpoints_hours").last() {
        if keep_days != 0 && (keep_days < 7 || keep_days * 24 < last + 48) {
            return Err("舊文冷儲存的保留天數要比複查時程的最後一個檢查點多 2 天以上".into());
        }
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
        assert_eq!(s.int("archive.keep_days"), 0);
    }

    #[test]
    fn floors_and_types() {
        assert!(validate("crawler.request_gap_ms", &json!(999)).is_err(), "不能比 1 秒快");
        assert!(validate("imager.max_download_mb", &json!(101)).is_err());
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
