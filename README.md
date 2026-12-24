# PinTT

PinTT 整理 PTT 上的熱門文章，提供更好讀的閱讀介面：熱度曲線、推噓統計、推文整理、討論串、話題、梗圖牆、BBS 風格、迷你原文預覽。
這是個人的學習專案，非營利、不放廣告；與 PTT（ptt.cc）無任何關聯。正式站：<https://pintt.cc>

相關專案：

- [pintt-viewer](https://github.com/pintt-cc/pintt-viewer)：瀏覽 App（<https://viewer.pintt.cc>）。內容相同，換頁不用等、返回留在原位、看過的離線也能讀。
- [pintt-app](https://github.com/pintt-cc/pintt-app)：PTT 客戶端（可登入、發文）。
- [pintt-catch](https://github.com/pintt-cc/pintt-catch)：圖片代抓服務。

> 本 repo 的**程式碼**以 AGPL-3.0-or-later 授權釋出；網站上的**文章與推文**著作權屬於原作者，不在本授權範圍內。

## 申請刪除文章或遮蔽推文

原作者或當事人請使用線上申請：**<https://pintt.cc/request>**

- 可以刪除整篇文章、遮蔽某篇文章裡某個 ID 的推文，或遮蔽某個 ID 在全站的文章與推文。
- 選「立即處理」並驗證 Email 後立即生效；選「審核處理」由人工依順序審核。
- 線上申請無法使用時，才寄信到備用信箱 support@pintt.cc（請附文章網址與理由）。

詳細規則見[服務條款第四條](https://pintt.cc/about#takedown)。自行架設的站台請在自己的網站提供對應的申請管道。

## 功能

**公開網站**（不用登入）

- 公開資格：成為爆文（淨推文達 `crawler.hot_threshold`，預設 100），或淨推文超過 5 的文章，符合就公開（不用等）。作者或板主在 PTT 刪除的補回舊文不公開；被申請隱藏、作者被遮蔽的不公開。
- 公開期限：`site.public_days`，程式預設 30 天，0 = 永久公開（pintt.cc 目前設成 0）。大於 0 時，發文超過那個天數的文章從公開頁面下架（文章頁回 410，列表、sitemap、IndexNow 也不再列）。
- 首頁預設「即時熱門」：依最近一小時推文增加量排序，還沒爆的也列；另有只列爆文的「最爆」「最新爆文」。
- 每篇附 PTT 原文連結；PTT ID 只顯示部分字元、不顯示 IP。作者用修改內文回覆推文時，回覆會插回推文之間對應的位置。
- 所有看板列表（中英文搜尋）、各板近期爆文、跑馬燈、BBS 風格。
- 文章頁：
  - 內文裡的圖片、影片直接顯示（由讀者的瀏覽器向原網站載入），YouTube 顯示影片卡片，X 貼文用官方嵌入。
  - 連結預覽卡片（標題、說明、縮圖）。先看對方的 robots.txt：允許就把縮圖存在本站，不允許就由讀者的瀏覽器載入；被限流時那個網站自動暫停。
  - 討論串（原文與 Re: 回文）、同板上一篇／下一篇、同話題的其他文章、爬升最快的文章。
  - 「鄉民怎麼說」：推文夠多的文章，用 AI 整理推文重點（選用，可關；有每月費用上限）。
  - 推文彈幕、凸顯同一人的推文、推文時間分佈。
- 列表頁：年／月／日爆文、看板全部文章、話題頁、熱門話題。
- 梗圖牆：推文裡被很多篇文章用到的圖。每張圖有自己的頁面（圖上的文字、用在哪些文章、各圖床網址），不同圖床上的同一張圖會合併；可檢舉，後台可隱藏。
- 搜尋：標題與內文、同義詞、可限定看板。
- 可以加到手機主畫面（PWA）。
- 搜尋引擎：收錄可在後台開關（robots.txt、sitemap.xml 依設定產生）。只有爆文或有推文重點的文章給搜尋引擎收錄，其餘照常公開但標 noindex。文章下架時通知搜尋引擎（IndexNow）。
- 給 App 用的 API（`/api/app/*`、`/api/viewer/*`）。

**會員**（Email 驗證、密碼＋TOTP）

- 收藏文章、梗圖與連結（不登入也能收藏，存在瀏覽器；登入後匯入帳戶、多裝置同步）；依管理員給的權限看到更多內容，例如整個看板（不只爆文）、已被刪除的文章、備份的圖片。

**後台**（只開在內網，或經 Cloudflare Access）

- 文章管理（版本、快照、瀏覽紀錄）、刪除申請審核、推文遮蔽、會員與權限、網站設定（有修改歷史）、稽核紀錄。
- 客服信箱：IMAP 收信（含垃圾信匣）、在後台看信與回覆，有新信發 ntfy 通知。
- 維運：服務狀態、日誌、重啟、備份與冷儲存、ntfy 通知。

## 架構

全部服務以 Docker Compose 執行，容器一律唯讀、移除所有 capabilities、以非 root 身分執行；資料庫只在內部網路。

| 服務 | 語言 | 用途 |
|---|---|---|
| `crawler` | Rust | 從 ALLPOST 發現新文章、依熱度分級複查、記錄快照、修改與刪除原因 |
| `imager` | Rust | 依白名單抓圖、移除中繼資料、壓縮成 WebP、合併近似重複；可存本機或 S3 相容儲存（Cloudflare R2） |
| `public-api` / `public-web` | Rust / Next.js | 公開網站（伺服器端渲染） |
| `member-api` | Rust | 會員帳號、收藏、依權限閱讀；線上刪除申請 |
| `admin-api` / `admin-web` | Rust / Next.js + Caddy | 後台；Caddy 同時是內網入口（自有憑證）與 Cloudflare Tunnel 入口 |
| `backup` | Rust | 每日資料庫備份（本機或 R2）、冷儲存到 WebDAV（例如 Koofr）；一律先加密再上傳 |
| `notifier` | Rust | ntfy 通知、異常偵測、客服信箱（IMAP／SMTP） |
| `seo` | Rust | sitemap 與 IndexNow、話題、推文重點與梗圖文字辨識（AI 功能都可關，網站運作不依賴 AI） |
| `viewer-web`（選用） | Caddy | [pintt-viewer](https://github.com/pintt-cc/pintt-viewer) 的靜態檔；映像檔由該專案建置 |
| `ops-agent` | Rust | 唯一能存取 Docker 的元件（無網路）：主機狀態、日誌、重啟白名單內的服務 |
| `tunnel`（選用） | cloudflared | Cloudflare Tunnel：主機不用對外開任何連接埠 |
| `db` | PostgreSQL 17 | 每個服務各自一個資料庫角色，只給需要的欄位權限；搭配 Row-Level Security |

### 爬取原則

- 對 PTT 的請求間隔最少 1 秒（程式內建下限，設定改不掉），User-Agent 標明本專案，不偽裝成瀏覽器。
- 依推文速度分 5 級決定複查頻率；冷門文章整個觀察期只抓 4 次。
- 只抓公開看板；文章被刪除後記錄原因（作者自刪、板主刪除、過期、原因不明）。
- 某些圖床從正式機連不上時，可以改由另一台機器上的代抓服務 [pintt-catch](https://github.com/pintt-cc/pintt-catch) 抓取（見 docs/deploy.md）。

### 安全設計

- 後台：密碼（Argon2id）＋強制 TOTP、敏感操作需重新驗證、CSRF 防護、Session token 只存雜湊；對外入口必須經過 Cloudflare Access。
- 稽核紀錄以雜湊鏈串接，資料庫層禁止修改與刪除。
- 敏感資料（IP、TOTP 金鑰、第三方金鑰、客服信件、申請的證明圖片）以 XChaCha20-Poly1305 應用層加密；Email 與 IP 只存帶金鑰的雜湊。
- 抓圖有 SSRF 防護：只連公網位址、白名單圖床、轉址不能離開白名單。
- 公開 API 與會員閱讀都有流量限制；註冊與線上申請有 Turnstile 防機器人驗證。
- 所有可調整的規則都是網站設定（存在資料庫、有修改歷史）；安全底線寫在程式裡、設定改不掉。

## 部署

完整說明（單機、建置機＋正式機、Cloudflare Tunnel、搬家、備份還原、代抓服務）見 [docs/deploy.md](docs/deploy.md)。以下是單機的最短步驟。

所有文件（架構、開發指南、維運手冊）見 [docs/README.md](docs/README.md)。

需求：Docker（含 Compose v2 與 BuildKit）、OpenSSL。

```sh
cp .env.example .env            # 填入要綁定的內網 IP、允許的網址
scripts/gen-secrets.sh          # 產生資料庫密碼與各種金鑰（secrets/，不進版本控制）
scripts/gen-admin-cert.sh <內網 IP> [其他 IP…]   # 後台與內網預覽用的 HTTPS 憑證（自有 CA）
scripts/deploy.sh               # 建置並啟動全部服務（帶入版本資訊）
docker compose run --rm admin-api bootstrap <帳號>   # 建立第一位超級管理員（印出一次性初始密碼）
scripts/setup-tunnel.sh         # （選用）對外公開：貼上 Cloudflare Tunnel token
```

- 後台：`https://<內網 IP>:9443`；公開站內網預覽：`https://<內網 IP>:9444`；pintt-viewer 內網預覽：`https://<內網 IP>:9445`（要先建 `pintt-viewer-web:dev` 映像檔）
- **`secrets/backup_key` 請另外離線保存一份**：主機壞掉時沒有它就無法還原備份。
- 第三方服務的金鑰都在後台輸入，加密存進資料庫，不寫在設定檔裡：
  - 「網站設定」裡各自的分類：「防機器人（Turnstile）」、「寄信（Resend）」、「客服信箱」（金鑰和同一個服務的設定放在一起）
  - 「儲存與備份」：R2、WebDAV（冷儲存）
  - 「維運」：ntfy（token、伺服器、主題、通知事件）
- 正式機不想編譯時，在另一台電腦建置後用 `scripts/ship.sh <ssh 目標>` 傳過去（見 docs/deploy.md）。

### 正式公開前的檢查清單

1. 網域接上 Cloudflare Tunnel，先加 Cloudflare Access 只讓自己進，確認一切正常。
2. `.env` 的 `PUBLIC_ORIGINS`（與要用的話 `ADMIN_ORIGINS`）加上正式網址。
3. 後台「網站設定」：
   - `member.base_url` 填正式網址（驗證信連結、sitemap 用）
   - `site.source_url` 填你的原始碼網址（AGPL 要求，關於頁與頁首會顯示）
   - Turnstile site key、Resend 寄件者
4. 修改關於頁（`web/public/pages/about.tsx`）的服務條款與隱私權政策，內容要符合你實際的做法與聯絡方式。
5. 拿掉公開網域的 Access（後台網域要保留），打開 `site.indexable`，到 Google Search Console 提交 `/sitemap.xml`。

### 資料庫變更

在 `db/migrations` 加一個新的編號檔案；已套用過的檔案不要修改。`migrate` 服務每次啟動時依序套用，已套用的會跳過。

## 測試

```sh
scripts/test.sh          # 全部 Rust 單元測試
scripts/e2e-admin.sh     # 後台 API 端對端測試（獨立的暫時資料庫）
scripts/e2e-member.sh    # 會員 API 端對端測試
scripts/test-s3.sh       # 物件儲存用戶端（SeaweedFS）
```

## 授權

程式碼：[GNU AGPL-3.0-or-later](LICENSE)。

依 AGPL，如果你修改本專案並架設成網路服務，必須讓該服務的使用者取得你修改後的原始碼
（在後台「網站設定 → 網站 → 原始碼網址」填入連結，關於頁與頁首會顯示）。

網站名稱與標誌不在授權範圍內；自行架設請使用自己的名稱。文章與推文內容的著作權屬於原作者，不在本授權範圍內。

安全性問題請見 [SECURITY.md](SECURITY.md)。
