# 維運手冊

日常操作與出問題時怎麼查。第一次部署、搬家、備份還原的完整步驟在 [deploy.md](deploy.md)。

## 日常

- **後台「維運」頁**：各服務狀態、主機資源、日誌、重啟（白名單內的服務、每個 60 秒內只能重啟一次）、ntfy 設定。
- **後台「儲存與備份」頁**：最近的備份、立即備份、R2／WebDAV 金鑰、冷儲存連線測試。
- **ntfy 通知**：爬蟲停擺、複查落後、磁碟／記憶體、容器異常、登入失敗暴增、備份失敗、稽核鏈異常、新的刪除申請、客服新信。
  沒收到預期的通知時，見下面「通知沒來」。

## 部署更新

正式機不放原始碼、不編譯：在建置機建好映像檔再傳過去（`scripts/ship.sh`，見 deploy.md）。

1. 建置機：`git pull`（或同步檔案，注意 [建置陷阱](development.md#-建置陷阱改了程式碼映像檔卻還是舊的)）。
2. `scripts/test.sh`；有改前端就確認 `docker compose build public-web admin-web` 成功。
3. 有新的 migration：先把檔案放到正式機 `db/migrations/`，`docker compose up -d migrate`，看 `docker logs <專案>-migrate-1`。
4. `scripts/ship.sh <ssh 目標> <服務…>`（或 `docker save | ssh … docker load` 再 `docker compose up -d --no-build <服務>`，
   之後在正式機執行 `scripts/release.sh tag <commit> <映像檔…>` 留下版本）。
5. **確認新程式真的上線**：打新的 API／頁面，或在映像檔裡 grep 新字串。
   出問題時 `scripts/release.sh rollback <舊 commit> <服務…>` 切回舊版（見 deploy.md「回退到舊版」）。
6. 改了 `crates/common/src/settings.rs` → 所有 Rust 服務都要重建、部署。

## 對外公開的設定

| 項目 | 在哪裡 | 注意 |
|---|---|---|
| 公開網域 | Cloudflare tunnel Public Hostname → `http://admin-web:8080` | `.env` 的 `PUBLIC_ORIGINS` 要有這個網址 |
| 後台網域（選用） | → `http://admin-web:8081` | **一定要先加 Cloudflare Access**；`ADMIN_ORIGINS` 要有這個網址 |
| 搜尋引擎 | 後台 `site.indexable` | 打開後到 Google Search Console 提交 `https://<網域>/sitemap.xml` |
| 網址 | 後台 `member.base_url` | 驗證信連結、robots／sitemap 用；不從請求的 Host 標頭取 |
| 原始碼連結 | 後台 `site.source_url` | AGPL 要求；關於頁與頁首顯示 |
| 防機器人 | 後台「網站設定 → 防機器人（Turnstile）」：site key 與 secret key 在同一區 | site key 留空就不檢查，只適合內網測試 |

確認方式（從外面）：

```sh
curl -sI https://<後台網域>/ | head -3     # 應該是 302 到 <團隊>.cloudflareaccess.com
curl -s https://<網域>/robots.txt          # indexable 開啟時有 Allow 與 Sitemap
curl -s https://<網域>/api/m/config        # 註冊設定：turnstile_site_key 應該有值
```

## 客服信箱

1. 信箱服務（例如 Lark）產生 IMAP／SMTP「應用程式密碼」。
2. 後台「網站設定 → 客服信箱」：輸入應用程式密碼，確認位址與 IMAP／SMTP 主機，打開 `mail.enabled`。
4. 第一次會匯入 `mail.import_days` 天內的舊信（不逐封通知）。

新網域寄來的信常被判成垃圾信：系統也會收垃圾信匣（後台標「垃圾信」），但最好在信箱服務把寄件人標成「不是垃圾信」。

## 冷儲存（WebDAV）

1. 例如 Koofr：帳號設定產生「應用程式密碼」（不是登入密碼）。
2. 後台「儲存與備份」填 WebDAV 帳號、密碼，按「測試連線」（寫入、讀回、刪除）。
3. 「網站設定」→「備份」打開 `offsite.enabled`。下一次每日備份完成後會複製過去，圖片在背景陸續上傳。

改用冷儲存、不再用 R2 存資料庫備份後，R2 上舊的資料庫備份可以這樣刪掉（只刪 `backups/` 底下，圖片不受影響）：

```sh
docker compose run --rm --no-deps backup delete-r2-backups
```

**`secrets/backup_key` 一定要另外離線保存。** 沒有它，所有備份（本機、R2、冷儲存）都解不開。

## 出問題時怎麼查

### 通知沒來

1. `ops.notifications` 有沒有這筆？沒有 → 是發通知的那段程式失敗了，看該服務日誌（常見原因：`source` 不是 `event`／`alert`／`test`）。
2. 有但 `sent_at` 是空的 → notifier 送不出去：看「維運」頁 ntfy 設定（伺服器、主題、token）、notifier 日誌。
3. 已送出但手機沒響 → 優先度低的通知（例如垃圾信）本來就不響；檢查手機 ntfy 的訂閱與通知設定。

### 新程式沒生效

見 [development.md 的建置陷阱](development.md#-建置陷阱改了程式碼映像檔卻還是舊的)。先確認映像檔裡有新字串，再確認容器用的是新映像（`docker compose up -d --no-build <服務>` 之後看建立時間）。

### 日誌一直出現「不認識的設定」

資料庫裡有新版定義的設定，但這個服務是舊版編譯的。把所有 Rust 服務重建部署即可。

### 圖片抓不到

- 後台文章頁看該圖的錯誤。HTTP 429 是被限流：imager 會自動退避（冷卻時間指數增加），不要手動狂重試。
- 某個圖床從正式機整個連不上（路由問題）：用 [pintt-catch](https://github.com/pintt-cc/pintt-catch) 代抓，設定 `imager.catch.*`（見 deploy.md）。
- 新圖床要加進白名單（`archive.image_hosts`），前端的直連規則在 `web/public/lib/format.ts`。

### 冷儲存連線測試失敗

- 「HTTP 401」：帳號或應用程式密碼錯誤。
- 「逾時」：先從正式機 `curl -sI <WebDAV 網址>` 確認連得到；連得到就再按一次測試（服務端偶爾很慢）。
- 測試成功但沒有冷儲存：`offsite.enabled` 沒打開。

### Google Search Console 顯示 sitemap「無法擷取」

剛提交時常先顯示這個，通常幾小時到一兩天內會變成「成功」。持續失敗時：
確認 `curl -s https://<網域>/sitemap.xml` 回 200 與 XML、`site.indexable` 已打開、公開網域沒有被 Cloudflare Access 擋住；
也可以用 Search Console 的「網址審查」測試首頁，確認 Googlebot 抓得到。

### 資料庫成長

```sql
SELECT pg_size_pretty(pg_database_size('pintt'));
SELECT relname, pg_size_pretty(pg_total_relation_size(oid)) FROM pg_class
 WHERE relkind = 'r' ORDER BY pg_total_relation_size(oid) DESC LIMIT 10;
```

推文（`archive.pushes`）佔最多。2026 年 12 月約每天新增 4,000 多篇文章、70 MB。
長大後的對策（依序）：增量備份、推文表依月份分區、加硬碟、訂定「非爆文保存多久」的規則。
