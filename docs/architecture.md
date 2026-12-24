# 架構

這份文件說明 PinTT 各部分怎麼接在一起、資料怎麼流動、為什麼這樣設計。
程式細節以各檔案開頭的 `//!` 註解為準；這裡只講跨檔案、跨服務的部分。

文件索引見 [docs/README.md](README.md)。

## 服務與網路

```
                     Cloudflare（Access、Turnstile）
                              │ tunnel（主機不開任何對外連接埠）
                         cloudflared（選用，profile tunnel）
                              │ edge 網路
 內網／VPN ──9443/9444/9445──▶ admin-web（Caddy）
                         │  :9443 後台（自有憑證）      → admin-web 靜態檔 + /api/* → admin-api:8081
                         │  :9444 公開站內網預覽        ┐
                         │  :8080 公開站 tunnel 入口    ├→ /api/m/* → member-api:8083；其他 → public-web:3000
                         │  :8081 後台 tunnel 入口（需有 Access 標頭）→ 同 :9443
                         │  :9445 pintt-viewer 內網預覽 ┐
                         │  :8082 pintt-viewer tunnel 入口 ┴→ /api/* → public-web:3000；其他 → viewer-web:8080（靜態檔）
                              │ backend 網路（internal，不能連外）
   public-web（Next.js SSR）──▶ public-api:8082
   public-api / member-api / admin-api / crawler / imager / backup / notifier ──▶ db（PostgreSQL）
                              │ egress 網路（可連外）
   crawler（PTT）、imager（圖床）、member-api（Resend、Turnstile）、backup（R2、WebDAV）、notifier（ntfy、IMAP/SMTP）
   ops-agent：沒有網路，只開 Unix socket（ops-sock volume）給 admin-api、notifier；唯一掛 Docker socket 的容器
```

- **只有 admin-web 對主機開連接埠**，而且只綁內網 IP（`.env` 的 `ADMIN_BIND_*`）。
- **用戶端 IP**：每個入口自己決定 IP 來源，再用 `X-Real-IP` 帶給後端（會覆蓋用戶端自己帶的值）。
  內網入口用連線來源；tunnel 入口用 `CF-Connecting-IP`（只有 tunnel 連得到 :8080／:8081，所以可以信任）。
- **後台 tunnel 入口 :8081** 沒有 `Cf-Access-Jwt-Assertion` 標頭就回 403。這只是防止 Access 被誤刪的保險，不驗簽章，不能取代 Access。
- 容器共同設定（`x-hardened`）：唯讀根目錄、移除所有 capabilities、`no-new-privileges`、非 root（65532）。

## 資料庫

PostgreSQL 17。每個服務有自己的資料庫角色，**只給需要的表與欄位權限**；機密用 Row-Level Security 再隔一層。
結構全部在 `db/migrations`，由 `migrate` 服務依編號套用。

| schema | 內容 | 誰寫 | 誰讀 |
|---|---|---|---|
| `archive` | 看板、文章、版本、快照、推文、圖片、簽名檔、遮蔽規則 | crawler、imager、admin-api（撤下／遮蔽） | 透過檢視表 |
| `pub` | **檢視表**：公開站能看到的文章／推文／圖片／熱度（已套用公開期間、遮蔽、ID 遮字） | — | public-api（`pintt_public`） |
| `mem` | **檢視表**：會員閱讀用（帶分類欄位，權限在 member-api 判斷） | — | member-api |
| `members` | 會員帳號、Session、收藏、事件、寄信額度 | member-api | admin-api（部分欄位） |
| `requests` | 線上刪除申請、證明圖片（加密） | member-api | admin-api |
| `admin` | 管理員、Session、稽核紀錄（雜湊鏈，禁止 UPDATE／DELETE） | admin-api | admin-api、notifier（驗鏈） |
| `config` | `settings`（改過的設定值）、`settings_history`、`secrets`（加密的第三方金鑰） | admin-api | 各服務（secrets 依 RLS 只讀得到自己的） |
| `ops` | 通知佇列、異常狀態、備份紀錄、瀏覽紀錄、冷儲存圖片 | 各服務 | admin-api、notifier |
| `mail` | 客服信件（加密）、寄信佇列、各資料夾收信進度 | notifier、admin-api（回覆排入佇列） | admin-api |

角色：`pintt_owner`（只給 migrate）、`pintt_crawler`、`pintt_public`、`pintt_imager`、`pintt_admin`、`pintt_member`、
`pintt_notifier`、`pintt_backup`。密碼各自一個檔案（`secrets/db_*_pw`）。

### 敏感資料

- 應用層加密：XChaCha20-Poly1305（`crates/common/src/crypto.rs`），格式是 `nonce || 密文`。
  `*_aad` 版本把「這筆資料屬於什麼」綁進去（例如 `secret_aad(key)`、`pintt-mail:message`），密文被搬到別的欄位就解不開。
- 金鑰檔：`ip_key`（文章 IP、瀏覽紀錄 IP）、`totp_key`（管理員 TOTP）、`member_key`（會員 Email／IP 雜湊、TOTP）、
  `secrets_key`（`config.secrets`、客服信件）、`backup_key`（備份檔）。**換掉任何一個，舊資料就解不開。**
- Email、IP 需要比對時只存帶金鑰的雜湊（HMAC），不存原文。
- PTT 文章系統行裡的 IP，爬蟲擷取時就換成 `⟦ip:N⟧` 標記，原值加密另存。內文裡文字形式的推文行（「推 帳號: 內容 IP 時間」，例如作者引用的推文）的 IP 也一樣處理。
  public-api 與 member-api 輸出內文時，這種行的 IP 一律拿掉、帳號照 `site.mask_ids` 遮蔽（舊資料裡若還有明碼 IP 也不會送出）。

## 網站設定

- 定義在 `crates/common/src/settings.rs`：`def!(key, 分類, 標題, 說明, 型別與範圍, 預設值)`。
  資料庫只存**改過的值**；後台「網站設定」頁依定義自動產生表單。
- 各服務每 60 秒重讀，不必重啟。範圍上下限是安全底線（例如爬蟲最快 1 秒一次），後台改不過去。
- 刻意**不**做成設定的：IP 永不公開、Cookie 安全旗標、密碼雜湊強度、稽核紀錄不可改、SSRF 防護。
- 所有 Rust 服務都編譯進同一份定義：**新增或改名設定後，所有 Rust 服務都要重建**，
  否則舊版服務讀到不認識的 key 會一直警告。

## 第三方金鑰（config.secrets）

- 後台輸入、加密存放、存了之後讀不回來（只顯示更新時間與更新者）。
- 每個服務只讀得到自己的：`config.secrets` 有 RLS 政策，例如 notifier 只看得到 `notify.*`、`mail.*`，imager 只看得到 `r2.*`，member-api 只看得到 `resend.*`、`turnstile.*`。
- 新增一種金鑰要改三處：admin-api `ops.rs` 的 `SECRET_KEYS`、讀它的服務的 RLS 政策（migration）、
  後台輸入欄位（`web/admin/components/SecretKeys.tsx`，或「儲存與備份」頁）。

## 通知（ntfy）

- 任何服務呼叫 `pintt_common::notify::enqueue(...)` 寫進 `ops.notifications`；notifier 每 15 秒送出。
- **`source` 只能是 `event`、`alert`、`test`**（資料表 CHECK 限制）。`kind` 格式是 `^[a-z0-9_.]{1,64}$`，
  習慣上寫成 `event.xxx`／`alert.xxx`。寫錯 source 會讓整個 INSERT 失敗，曾經因此漏掉客服信與備份失敗的通知。
- ntfy 會把 tags 裡的表情符號代碼顯示在標題前；notifier 送出時會拿掉標題開頭的表情符號，避免重複兩次。
- 異常偵測（爬蟲停擺、磁碟、登入失敗暴增…）在 notifier：開始時通知一次、持續時依設定間隔提醒、恢復時再通知。

## 爬蟲（crawler）

1. **發現**：預設掃 ALLPOST（全站新文章彙整），從最新一頁往回翻到已知文章為止；也可以改成逐一掃描已啟用的看板。
2. **擷取**：抓文章頁，解析標題、作者、內文、推文。
   - 系統行的 IP 換成 `⟦ip:N⟧`。
   - 作者編輯過文章時，PTT 網頁版把編輯紀錄之後的推文當成普通文字（不在 `div.push` 裡）：這種行照原本的順序轉回推文（`promote_text_pushes`）。
   - 作者在推文之間用修改內文補的文字，前面加上 `⟦push:N⟧`（出現在第 N 則推文之後）；
     public-api／member-api 的 `split_replies()` 把它拆出來，前端插回推文之間。
   - 簽名檔依 PTT ID 另外存，公開頁不顯示、裡面的圖片不抓（`ptt_text.rs`）。
3. **複查**：依推文速度分 5 級決定下次什麼時候查（`crawler.tiers.*`），另有固定檢查點；冷門文章整個觀察期只抓少數幾次。
   時程以時間為準：服務中斷後不補跑錯過的複查。
4. **爆文**：淨推文（推 − 噓）達 `crawler.hot_threshold` 就**立刻公開**。
   `crawler.publish_after_hours`（預設 72）是「定案」：在這之前作者刪文會從公開頁移除，之後就保留。
5. **修改與刪除**：內容變了存新版本（`article_versions`）與快照；文章消失時到看板列表找原本位置判斷原因
   （作者自刪、板主刪除、過期、原因不明，見 `deletion.rs`）。
6. **看板中文名**：常見看板用固定對照表（`common/src/board_names.rs`）；其他看板由爬蟲每週讀一次 PTT 分類看板（`/cls/`）
   取得中文簡稱（`board_dir.rs`，存在 `archive.board_directory`）。對照表優先，因為板主會把簡稱改成玩笑字。
7. **補舊文**（`backfill.rs`、`pttweb.rs`，設定 `backfill.*`）：獨立的背景工作，從 pttweb.cc 由新往舊補開站前的文章，
   用自己的連線與節流（`backfill.pttweb_gap_ms`），不佔用對 PTT 的請求額度。
   - pttweb 的看板列表 `/bbs/<看板>/page?n=<n>`：n 從最舊（25）起算、每頁 25 篇；除了 PTT 目前還在的，也保留它開始收錄
     （約 2017 年底）之後被 PTT 回收（過期）或刪除的文章。各看板輪流往舊翻（`backfill_boards.next_page` 存 n），`*` = 所有已收錄的看板。
   - 文章頁轉回 PTT 的 HTML 格式，交給 `ptt::parse_article`（IP 遮蔽、推文之間的補充、簽名檔都照舊）。
     pttweb 只放前後各約 40 則推文；被截斷而 PTT 上還在的改抓 PTT，不在了就留部分推文（`pushes_partial`）。
   - 「已回收」→ 已刪除：過期（`ptt_delete_reason = expired`）；「已刪文」→ 已刪除：原因不明（`vanished`，`state = deleted`）。
     來源記在 `source`（只在後台顯示）。
   - 補回的文章 `backfill_at` 不為 NULL：只抓一次、直接定案、不複查，不抓文章圖片與連結預覽的縮圖
     （imager 依 `backfill_at` 略過；預覽的文字與縮網址照做），「變爆時間」記成發文時間；`pub.articles` 排除它們。
   - 分六階段（0100，設定 `backfill.staged`）：① 小板全收 → 大板的列表只翻一次，整頁壓縮存進 `archive.backfill_lists`，
     再依推文數 ② 50 以上 ③ 30～49 ④ 10～29 ⑤ 其餘排入（`db::release_list`，待抓的不到 5,000 篇就補）→
     ⑥ 買賣、徵求類看板（`backfill.last_boards`）。翻列表時每 4 個請求留 1 個抓文章；一頁的四級都排完就刪掉那一列。
     階段門檻：小板還有沒翻完的（包括退避中的）就不取大板存下來的文章，平常補滿與 pttweb 空閒時提前取都一樣（`backfill::refill`）；
     最後一批看板要等前面的看板全部完成才開始，還沒探測過的也一樣。連續讀不出列表 8 次的看板當成卡住，不再擋後面的階段。
     待抓的水位看「PTT 能抓的」（5,000 篇），只能從 pttweb 抓的積再多也不擋 PTT 補進文章；兩者合計到 10,000 就不再取下一頁。
     讀完一頁要寫入時先確認游標還在那一頁：晚到的回應（兩個工作者、部署時新舊重疊）不會把游標倒退。
     待抓水位的 10,000 是「要不要再取下一頁」的目標，不是硬上限（整頁排入，最後一頁可以超過；空閒時提前取不看它）。
     一頁只記「還沒排的最高一級」，同頁有 50 推以上沒取時它的低推文也取不到，pttweb 可能暫時空等：這是維持高推文先的取捨。
     列表頁讀不到（403、連續 500、重試用完的連線錯誤、404、看不出下一頁）都記在那個看板上退避（1 小時起、加倍、最長一天），
     下一步換別的看板；讀成功就歸零。取出存頁時先鎖看板那一列，同一個看板一次只有一個工作者在取，完成記號不會漏標。
     **備份與還原**：`backfill_lists` 和待抓的文章（`archive.articles`）都不在每小時的網站資料備份裡，只在完整備份裡。
     補舊文的進度**只能用完整備份還原**。只用網站資料備份還原時，文章全部不在、看板的游標卻還在，
     已經排入還沒抓的文章不會自己回來，要手動把補舊文歸零、從頭重補（已有的文章不會重複排入）：
     `DELETE FROM archive.backfill_lists; UPDATE archive.backfill_boards SET next_page = NULL, stage2_start_page = NULL,
     list_done_at = NULL, done_at = NULL, queued = 0, tier_found = '{0,0,0,0}', tier_queued = '{0,0,0,0}', list_fails = 0, list_retry_at = NULL;`
     另外爬蟲啟動時會自動處理「只有存頁不見」的情況：找到的比排入的多、卻沒有存頁的看板，改回從 `stage2_start_page` 重翻（`db::rewind_lost_lists`）。
     開始存列表之後不能退回 0100 以前的爬蟲版本（舊版看不懂存下來的列表），要退先關掉 `backfill.enabled`。
   - 開站後才發、但當時漏抓的文章不算補檔，直接交給一般流程。資料庫超過 `backfill.max_db_gb` 自動暫停。
8. 對 PTT 的請求間隔最少 1 秒（程式底線），User-Agent 是 `pintt-mirror/0.1 (+https://pintt.cc)`，**不偽裝瀏覽器**。

## 舊文冷儲存（0047，`crates/backup/src/archive.rs`）

`archive.keep_days` 預設為 0，一般文章保留在伺服器，補回的舊文搬到冷儲存（WebDAV）。設定為正數時，一般文章超過該發文天數也會搬移。

- **搬移**（backup 服務，每 10 分鐘一輪）：已擷取、停止觀察的回填文章，以及開啟依天數搬移時已超過保留天數的一般文章，一批最多 2,000 篇。
  每篇組成 JSON（原本的文章 id、看板、代碼、內文、推文、推噓、刪除分類、熱度、版本、連結、預覽…）→ deflate → backup_key 加密，
  打成約 48 MB 一包（格式同圖片包）放在 `archive/packs/<年>/<月>/`，回讀第一筆確認後，索引項目先暫存在 `ops.archive_pending`，
  在同一個交易裡記錄並呼叫 `archive.evict()` 整筆刪除。
- **索引**（0048、0051）：同一看板月份累積 5,000 篇或放滿 7 天，就寫成「看板＋月份」的索引段；一輪寫出的所有段合成一個
  索引包 `archive/idx/<年>/<月>/…pack`（格式同文章包），`ops.archive_segments` 記每段的位置，讀的時候用 HTTP Range 只抓那一段。
  同一看板月份的小段累積到 8 段就合併；沒有段指到的索引包刪掉。不會在冷儲存上產生大量小檔或資料夾。
- **讀**：會員打開舊文 → member-api 排入 `ops.archive_requests` 並回 202（前端顯示「正在從冷儲存還原…」每 10 秒再問）
  → backup 服務一次處理一個：讀那個月的索引段、用 HTTP Range 只抓那一篇 → 放進 `ops.archive_cache`（上限 `archive.cache_mb`）。
  權限、遮蔽規則（依文章 id）在讀取時套用。已搬到冷儲存的內容透過會員 API 依權限提供。
- **舊文搜尋**：會員指定看板與年份，取回那一年各月份的索引（標題、作者、時間、推文數、分類）放進快取後比對。不搜內文、不能一次搜全站。
- **收藏、遮蔽規則、申請**不再以外鍵連到文章（文章整筆刪除時不連帶刪除），一律用原本的文章 id；收藏另外記下標題等顯示用的資料。
  刪除申請遇到冷儲存的文章時先排入取回，取回後 `requests.find_article` 從快取找得到，流程照舊。
- **從冷儲存刪除**（後台「儲存與備份」或清除申請）：記在 `ops.archive_gone`，立刻不再提供；backup 服務重寫所在的包與指到它的索引段，舊檔刪掉。
- **抽查**：每週隨機抽幾段索引、各抽幾篇取回解密確認；**重建索引**：`backup rebuild-archive-index` 重新讀每一包（每筆自帶身分）重寫索引段；
  **不靠資料庫**：`backup decrypt-archive <archive/packs>` 解開所有舊文（每篇一行 JSON）。
- 冷儲存上的舊文只有一份；要更安全請自行備份 WebDAV 空間。

## 圖片（imager）

- 只抓白名單圖床（`archive.image_hosts`），只連公網位址，轉址不能離開白名單（SSRF 防護）。
- 特殊網址（`crates/imager/src/target.rs`）：
  - imgur 單張頁面直接換成 i.imgur.com；
  - ibb.co 分享頁是「一張圖一個網頁」，先抓網頁讀 `og:image`，真正的圖片網址（必須也在白名單，i.ibb.co）記在 `image_sources.direct_url`，網站用它顯示原圖；
  - YouTube 影片連結備份影片的預覽圖（i.ytimg.com，先試 maxresdefault，沒有就用 hqdefault）。網站卡片用預覽圖當封面，內文仍顯示影片卡片。
- 移除中繼資料；一般版 200KB 以上轉 WebP、長邊 2048；文章變爆文後另抓高畫質版。
- 以內容雜湊存放（本機 volume 或 S3 相容儲存），近似重複的圖會合併。
- 某些圖床從正式機連不上時，可以設定 `imager.catch.*` 改由另一台機器的 [pintt-catch](https://github.com/pintt-cc/pintt-catch) 代抓。
- 被限流（HTTP 429）時，依「直連／代抓」分開冷卻，冷卻時間指數增加。
- 公開頁的圖片是**直接連原始圖床**；備份的圖片只給有「看備份圖片」權限的會員，在原圖載入失敗時顯示。
- **首頁卡片縮圖**（0054、`crates/imager/src/thumbs.rs`）：公開文章卡片上的前 4 張（imgur 用 imgur 自己的縮小版、YouTube 用 YouTube 的預覽圖、
  動圖與本來就小的圖除外），imager 每 5 分鐘從已備份的圖做一張 WebP（短邊 480、長邊 960，太細長的先從中間裁到 5:2），
  放在 `thumbs` volume、記在 `archive.image_thumbs`。依發文時間超過 `imager.thumb.keep_days`（預設 14）天、或文章不再公開就刪掉。
  public-api `/api/th/<雜湊>.webp`（public-web 轉交）只給 `pub.image_thumbs` 查得到的，快取一天；首頁 API 的 `thumbs` 和 `images` 同順序。
  原圖已只在冷儲存的不做（不為縮圖去取回）。點開放大、文章內文仍連原圖床。
- **冷儲存**（backup 服務的 `packs.rs`）：圖片逐張加密（backup_key），約 48 MB 打成一包上傳到 WebDAV（例如 Koofr），
  不會在雲端硬碟留下上百萬個小檔；包放在 `images/packs/<年>/<月>/`，每個資料夾最多幾百個檔。早期逐張上傳的單檔會在重新打包後自動刪除。
  打包順序依圖片所屬文章的發文時間，同一篇文章的圖盡量在同一包，還原一篇文章通常只需要讀一包。`ops.offsite_images` 記錄每張在哪一包、哪個位置，取回時用 HTTP Range 只下載那一段。
  - `imager.local_keep_days` > 0 時，已打包、超過天數的圖由 imager 從本機／R2 刪掉，`archive.images.storage` 改成 `offsite`。
  - 會員看只在冷儲存的圖：member-api `/api/m/img/{id}` 排入 `ops.image_restores` 並回 202，前端顯示「正在從冷儲存還原…」並每 10 秒再問；
    backup 服務取回後放進 `image-cache` volume（member-api 唯讀），閒置 7 天後清掉。
  - 圖片被刪除後，包裡那筆標上 `gone_at`，7 天後重寫那一包把它拿掉（和隱私權政策的「備份中最長約 14 天」一致）。
  - 主機整台不見時：把 WebDAV 上的 `images/` 整個下載回來，`backup decrypt-images` 會解開 `.pack` 與舊的逐張 `.enc`，不需要資料庫。

## 公開站與會員

- **public-web** 是 Next.js 伺服器端渲染，每頁向 public-api 發一次請求（`/api/home`、`/api/a/{board}/{pid}`、`/api/site`、`/api/sitemap`、`/api/search`）。
- **搜尋**（`/search`）：只搜標題，空白分隔的關鍵字都要出現（`pintt_common::search`，ILIKE）。沒登入走 public-api（公開爆文）；登入後瀏覽器改呼叫 member-api `/search`，依會員權限過濾（同 `visible_sql!`）。資料量變大、變慢時再考慮全文索引。
- public-api 只讀 `pub.*`：公開期間（`site.public_days`）、遮蔽、ID 遮字都已在檢視表或 API 內處理，**不會把 IP 或未公開內容送到前端**。
- 會員功能直接由瀏覽器呼叫 `/api/m/*`（member-api）：註冊（Turnstile + Email 驗證）、登入（密碼 + TOTP）、收藏、閱讀。
- **收藏不用登入**（`web/public/lib/bookmarks.ts`）：沒登入時文章、梗圖、連結的編號存在瀏覽器（localStorage `pintt.bookmarks.v1`，每種 500 筆），清單的標題與縮圖向 public-api `POST /api/bookmarks` 查（只讀 `pub.*`，不公開的只回「已移除」，什麼都不存）。登入後第一次用到收藏時，瀏覽器把那一份送到 member-api `POST /bookmarks/import`（`members.bookmark_import`），成功才清掉；之後以帳戶為準。會員收藏的連結（`members.link_bookmarks`）只存編號，內容一樣由 public-api 回。pintt-viewer 是另一個網域，不顯示收藏按鈕。
- **轉貼排行把一模一樣的預覽併成一張**（`public-api/src/links.rs` 的 `merge`）：同網站、同標題、同說明、同一張圖，而且至少在同一篇文章裡一起出現過才併（只看長相會把「Login • Instagram」底下成千上萬個網址併在一起）。代表是編號最小的；其他編號的連結頁 308 到代表，也不進 sitemap。
- **會員能看到什麼**（`member-api/src/reading.rs`）：公開期間內的爆文，或者（是爆文，或有「整個看板」權限）且符合該文章分類的權限
  （還在 PTT 上未滿／已滿 3 天、已刪除的各種原因）。每位會員的權限在後台個別調整，新會員用 `member.default.*`。
- 會員看不到某篇時，member-api 回 403 並說明原因（例如「發文滿 3 天後才能檢視」與預計時間），不回標題與內文；
  未登入只顯示「請註冊並登入以解鎖更多文章」，不說文章存不存在。
- 會員閱讀每人每分鐘 120 次上限；公開 API 每 IP 每分鐘 `site.rate_limit_per_min` 次。
- `site.indexable` 關閉時：robots.txt 全擋、sitemap 404、頁面加 noindex。內網預覽（:9444）永遠 noindex。

## 後台

- 登入：密碼（Argon2id）+ 強制 TOTP；敏感操作需重新驗證；CSRF 用 Origin 檢查（`.env` 的 `ADMIN_ORIGINS`）。
- 角色：Observer < Reviewer < Super（`admin-api/src/auth.rs` 的 `Role`）。例如看瀏覽紀錄統計要 Reviewer，解密瀏覽者 IP 要 Super 並寫稽核紀錄。
- 每個會改資料的操作都寫稽核紀錄（`audit::log`），稽核紀錄以雜湊鏈串接，notifier 每小時驗證。

## 客服信箱

- notifier 用 IMAP（993）收「收件匣」與「垃圾信匣」（找 `\Junk` 屬性或常見名稱），用 SMTP（465）寄出後台排入的回覆。
  只實作需要的最小指令集（`notifier/src/mail.rs`）；信件解析用 mail-parser。
- 信件整封加密存放；後台只顯示純文字，不載入 HTML 與外部圖片。
- 同一封信以 Message-ID 雜湊去重；從垃圾信匣移回收件匣只改資料夾。各資料夾的收信進度在 `mail.cursors`。
- 收件匣新信發一般通知，垃圾信匣新信發低優先度通知（手機不響）。

## 社群（0104）

三件事。前兩件預設關閉，後台「社群」頁看結果、「網站設定」開關；第三件是它們共用的紀錄。

1. **每日素材**（`crates/seo/src/social.rs`，設定 `social.*`）：站長手動貼到 Threads／Instagram／Facebook 用，後台不代發。
   - 每天到 `social.generate_hour`（台北時間）之後，或後台按「現在產生」，seo 服務挑 `social.daily_count` 篇有「鄉民怎麼說」的爆文
     （36 小時內、不含例行文與補回的舊文、同看板最多 2 篇），加上兩天內最多人用的梗圖、當天討論最熱的連結各一則（可關）。
     挑過的不會再挑（`seo.social_items` 的 `UNIQUE (kind, ref)`）。
   - 全部候選一次送給 Claude（`social.model`），每則拿回 Threads、Facebook、Instagram 三段文字、標籤，以及「需不需要先確認」。
     送出去的只有標題、看板、推噓數與推文重點；不送內文、作者、推文者。費用記在 `seo.usage` 的 `social`，受 `seo.budget.monthly_usd` 限制。
   - 文案不合格（有網址、@、作者 ID、hashtag、長度不對）就不收，下一分鐘重試，最多 3 次。
   - 連結不交給模型寫：後台依平台加上（`crates/admin-api/src/social.rs` 的 `final_text`）。Threads／Facebook 加
     `?utm_source=<平台>&utm_medium=social` 的網址；Instagram 改寫「連結在個人檔案」並附標籤。公開站的 canonical 不受這些參數影響。
   - `social.confirm_boards` 的看板與模型判斷敏感的，標成「需確認」，後台預設收合，不會消失。
   - 圖片：文章用分享圖卡（`/api/og/a/<看板>/<代碼>.png`）。後台經 `/pubimg/…`（admin-web 轉給 public-web，只開 og、th、lp 三種路徑）
     同源顯示與下載，CSP 不必放寬。
   - 「已發到 X」只是紀錄（`seo.social_posts`）。訪客來源目前沒有統計：`ops.pageviews` 沒有來源欄位，這次沒有加。
2. **頻道推播**（`crates/notifier/src/feed.rs`，設定 `feed.*`）：文章上到首頁「即時熱門」第一頁時（不論是不是爆文），
   發到 Telegram 頻道（Bot API）與 Discord 頻道（Webhook）。
   - 每分鐘看一次 `pub.feed_articles`（上過首頁即時熱門、仍公開、非補回）：上榜時間在「開啟推播之後」、6 小時內，
     不在 `feed.exclude_boards`。開啟當下不補發之前的；服務重啟只回看 10 分鐘。訊息裡有目前的推噓數與上榜時一小時內增加的推文。
   - 每篇每個頻道一列（`ops.feed_posts` 主鍵），送出前先記「送出時中斷」、送完才改成已送：寧可少發、不重發。
   - 每小時上限 `feed.max_per_hour`（預設 12，保險用：2026-12-21～24 實測每天 40～61 篇上榜，單一小時最多 7 篇）：
     超過時留推文最多的，其餘記成略過，不排隊。安靜時段（`feed.quiet_from`～`feed.quiet_to`）的也略過。
   - Telegram 先試附分享圖卡（`sendPhoto`），被拒絕就改純文字；Discord 用 embed，`allowed_mentions` 清空。
   - 429 照對方給的秒數等；連線失敗與 5xx 退避重試，最多 4 次；其他 4xx 不重試。錯誤訊息不含網址（token 在網址裡）。
   - 文章下架（不在 `pub.feed_articles` 了）就刪掉發出去的訊息（30 天內的，每 5 分鐘看一次，盡力而為）。
   - 憑證 `feed.telegram.bot_token`、`feed.telegram.chat_id`、`feed.discord.webhook_url` 在「網站設定 → 頻道推播」輸入，加密存在
     `config.secrets`，只有 notifier 讀得到（RLS `notifier_feed`）。Webhook 只接受 `https://discord.com/api/webhooks/<數字>/<token>`。
   - 後台「傳送測試訊息」排入 `ops.feed_tests`，notifier 約 15 秒內送出並寫回結果；不必先開啟推播。
3. **上過首頁即時熱門的文章**（`archive.trend_seen`，`crates/public-api/src/feeds.rs` 的 `trend_loop`）：
   - public-api 每 90 秒拿首頁預設畫面（即時熱門第一頁，`home_default`：和訪客開首頁同一段程式、同一份 30 秒快取，排名規則不另外寫一份），
     把一小時內推文有增加的文章經 `pub.record_trending` 記下第一次上榜的時間。函式會再確認文章公開、不是補回的舊文。
     首頁的排名規則改了，這份紀錄自動跟著改。
   - 用它的地方：頻道推播（上面）、全站 RSS（`/rss.xml`：最近上榜的 30 篇，`pubDate` 是上榜時間；紀錄還空著時先用原本的清單）、
     每日素材挑文章時優先。看板與話題的 RSS 不變。

## 備份

- 每天 `backup.hour`（台灣時間）用 pg_dump 做**完整備份**（伺服器只有近期文章，所以不大），邊讀邊切成 32 MB 一段、每段用 `backup_key` 加密，
  開了冷儲存就直接上傳冷儲存（保留 `offsite.keep` 份），失敗才暫存本機並通知。
- **網站資料備份**（不含文章、推文、版本、快照、連結、圖片紀錄）：本機每天一份（`backup.keep`）；開了冷儲存時每小時上傳一份（`backup.site_offsite_keep`）。
- 舊文在冷儲存的 `archive/`（見上），圖片在 `images/packs/`；這兩者本身就是冷儲存上的那一份，不在每天的備份裡。
- 還原方式見 [deploy.md](deploy.md)；主機整台不見時，只要 `backup_key` 就能從冷儲存檔案還原資料庫、解開舊文與圖片，不需要原本的資料庫。

## pintt-viewer（瀏覽 App）

`viewer-web` 是另一個專案 pintt-viewer 建出來的靜態檔（React＋一小塊 WebAssembly），這個 repo 只提供它需要的東西：

- **入口**：admin-web 的 `:8082`（tunnel，例如 viewer.pintt.cc）與 `:9445`（內網）。`/api/*` 轉給 public-web，其餘給 viewer-web。
  `/api/m/*` 直接回 401（App 沒有會員功能，不碰 member-api）。整個網域帶 `X-Robots-Tag: noindex, follow`：內容和公開站重複，不給搜尋引擎收錄。
- **API**（public-web 的 `pages/api/viewer/`）：`/api/viewer/a/{board}/{pid}` 是文章頁的完整資料；`/api/viewer/boards` 是看板清單。
  列表與搜尋沿用 `/api/app/home`、`/api/app/search`。
- **預先載入不算瀏覽**：App 會在讀者點之前先把文章拿回去（`?peek=1`），public-api 這時不寫 `ops.pageviews`；讀者真的打開時 App 會再要一次。
- **讀者裝置上的資料**：App 把看過的文章存在讀者的瀏覽器（IndexedDB），最多 300 篇、3 天沒向伺服器確認就刪；伺服器回 404／410 時立刻刪。
  所以下架、遮蔽後，讀者裝置上的舊內容最晚 3 天內消失（有連線時，下次打開那一篇就會消失）。改這個行為要同時改關於頁的隱私權政策。
- **頁面只有一份**：App 直接執行網站的頁面元件（`web/public/pages/` 的 default export），不另外寫一份。
  - `views/routes.ts` 是「網址 → 頁面」的對照表，App 與下面的 API 共用。新增頁面時在表裡加一行，App 就有；
    不在表裡的頁面（會員、申請刪除）App 會開一般網頁版。
  - `/api/viewer/page?path=…` 回傳那一頁 `getServerSideProps` 的結果（狀態碼相同；轉址回 `{ redirect }`）。
  - App 建置前用它的 `scripts/sync-shared.sh` 把 `pages/`、`views/`、`components/`、`lib/`、`styles/` 複製過去，
    並把 `components/Layout.tsx`（網站版面）與 `lib/api.ts`（伺服器端取資料）換成自己的版本。
  - 所以寫頁面時：畫面不要直接依賴 `Layout` 以外的網站外框；可以用 `next/link`、`next/router`（`pathname`、`asPath`、`query`、`push`），
    不要在元件裡用 `next/head`、`next/image`、`next/dynamic`（要用就放進 `Layout`）。
  - 文章頁例外：畫面在 `views/ArticleView.tsx`（主欄、側欄分開），App 用自己的文章 API（預先載入、離線、推文分段畫）。
  - 熱門列表（`/`、`/b/{board}`）App 用自己的精簡列表（`/api/app/home`），其餘列表都是網站的頁面。
- 映像檔 `pintt-viewer-web:dev` 不在這裡建置；沒有它時其他服務照常，viewer 網域回 502。
