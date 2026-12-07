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
 內網／VPN ──9443/9444──▶ admin-web（Caddy）
                         │  :9443 後台（自有憑證）      → admin-web 靜態檔 + /api/* → admin-api:8081
                         │  :9444 公開站內網預覽        ┐
                         │  :8080 公開站 tunnel 入口    ├→ /api/m/* → member-api:8083；其他 → public-web:3000
                         │  :8081 後台 tunnel 入口（需有 Access 標頭）→ 同 :9443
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
| `ops` | 通知佇列、異常狀態、備份紀錄、瀏覽紀錄、異地備份圖片 | 各服務 | admin-api、notifier |
| `mail` | 客服信件（加密）、寄信佇列、各資料夾收信進度 | notifier、admin-api（回覆排入佇列） | admin-api |

角色：`pintt_owner`（只給 migrate）、`pintt_crawler`、`pintt_public`、`pintt_imager`、`pintt_admin`、`pintt_member`、
`pintt_notifier`、`pintt_backup`。密碼各自一個檔案（`secrets/db_*_pw`）。

### 敏感資料

- 應用層加密：XChaCha20-Poly1305（`crates/common/src/crypto.rs`），格式是 `nonce || 密文`。
  `*_aad` 版本把「這筆資料屬於什麼」綁進去（例如 `secret_aad(key)`、`pintt-mail:message`），密文被搬到別的欄位就解不開。
- 金鑰檔：`ip_key`（文章 IP、瀏覽紀錄 IP）、`totp_key`（管理員 TOTP）、`member_key`（會員 Email／IP 雜湊、TOTP）、
  `secrets_key`（`config.secrets`、客服信件）、`backup_key`（備份檔）。**換掉任何一個，舊資料就解不開。**
- Email、IP 需要比對時只存帶金鑰的雜湊（HMAC），不存原文。
- PTT 文章系統行裡的 IP，爬蟲擷取時就換成 `⟦ip:N⟧` 標記，原值加密另存。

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
- 異常偵測（爬蟲停擺、磁碟、登入失敗暴增…）在 notifier：開始時通知一次、持續時依設定間隔提醒、恢復時再通知。

## 爬蟲（crawler）

1. **發現**：預設掃 ALLPOST（全站新文章彙整），從最新一頁往回翻到已知文章為止；也可以改成逐一掃描已啟用的看板。
2. **擷取**：抓文章頁，解析標題、作者、內文、推文。
   - 系統行的 IP 換成 `⟦ip:N⟧`。
   - 作者在推文之間用修改內文補的文字，前面加上 `⟦push:N⟧`（出現在第 N 則推文之後）；
     public-api／member-api 的 `split_replies()` 把它拆出來，前端插回推文之間。
   - 簽名檔依 PTT ID 另外存，公開頁不顯示、裡面的圖片不抓（`ptt_text.rs`）。
3. **複查**：依推文速度分 5 級決定下次什麼時候查（`crawler.tiers.*`），另有固定檢查點；冷門文章整個觀察期只抓少數幾次。
   時程以時間為準：服務中斷後不補跑錯過的複查。
4. **爆文**：淨推文（推 − 噓）達 `crawler.hot_threshold` 就**立刻公開**。
   `crawler.publish_after_hours`（預設 72）是「定案」：在這之前作者刪文會從公開頁移除，之後就保留。
5. **修改與刪除**：內容變了存新版本（`article_versions`）與快照；文章消失時到看板列表找原本位置判斷原因
   （作者自刪、板主刪除、過期、原因不明，見 `deletion.rs`）。
6. 對 PTT 的請求間隔最少 1 秒（程式底線），User-Agent 是 `pintt-mirror/0.1 (+https://pintt.cc)`，**不偽裝瀏覽器**。

## 圖片（imager）

- 只抓白名單圖床（`archive.image_hosts`），只連公網位址，轉址不能離開白名單（SSRF 防護）。
- 移除中繼資料；一般版 200KB 以上轉 WebP、長邊 2048；文章變爆文後另抓高畫質版。
- 以內容雜湊存放（本機 volume 或 S3 相容儲存），近似重複的圖會合併。
- 某些圖床從正式機連不上時，可以設定 `imager.catch.*` 改由另一台機器的 [pintt-catch](https://github.com/pintt-cc/pintt-catch) 代抓。
- 被限流（HTTP 429）時，依「直連／代抓」分開冷卻，冷卻時間指數增加。
- 公開頁的圖片是**直接連原始圖床**；備份的圖片只給後台與有權限的會員看。

## 公開站與會員

- **public-web** 是 Next.js 伺服器端渲染，每頁向 public-api 發一次請求（`/api/home`、`/api/a/{board}/{pid}`、`/api/site`、`/api/sitemap`）。
- public-api 只讀 `pub.*`：公開期間（`site.public_days`）、遮蔽、ID 遮字都已在檢視表或 API 內處理，**不會把 IP 或未公開內容送到前端**。
- 會員功能直接由瀏覽器呼叫 `/api/m/*`（member-api）：註冊（Turnstile + Email 驗證）、登入（密碼 + TOTP）、收藏、閱讀。
- **會員能看到什麼**（`member-api/src/reading.rs`）：公開期間內的爆文，或者（是爆文，或有「整個看板」權限）且符合該文章分類的權限
  （還在 PTT 上未滿／已滿 3 天、已刪除的各種原因）。每位會員的權限在後台個別調整，新會員用 `member.default.*`。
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

## 備份

- 每天 `backup.hour`（台灣時間）用 pg_dump 備份，邊讀邊切成 32 MB 一段，每段用 `backup_key` 加密，存本機或 R2。
- 異地備份（`offsite.*`，WebDAV，例如 Koofr）：每份備份完成後再複製一份；圖片在背景逐張加密上傳，檔名是 HMAC 雜湊。
- 還原方式見 [deploy.md](deploy.md)；主機整台不見時，只要 `backup_key` 就能從異地檔案還原，不需要資料庫。
