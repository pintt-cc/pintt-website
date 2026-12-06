# PinTT

PinTT 整理 PTT 上的熱門文章，提供更好讀的閱讀介面（熱度曲線、推噓統計、推文整理、BBS 風格）。
本專案是 PinTT 客戶端 App 的伺服器端，也是個人的學習專案：非營利、不放廣告。

- 公開頁面只展示發文 30 天內的熱門文章，期滿自動下架。
- 每篇都附 PTT 原文連結；不顯示 IP，PTT ID 只顯示部分字元，圖片只連結到原始圖床。
- 原作者或當事人可以申請刪除文章、遮蔽推文：support@pintt.cc

> 本 repo 的**程式碼**以 AGPL-3.0-or-later 授權釋出；網站上的**文章與推文**著作權屬於原作者，不在本授權範圍內。

## 架構

全部服務以 Docker Compose 執行，容器一律唯讀、移除所有 capabilities、以非 root 身分執行；資料庫只在內部網路。

| 服務 | 語言 | 用途 |
|---|---|---|
| `crawler` | Rust | 從 ALLPOST 發現新文章、依熱度分級複查、記錄快照與刪除原因 |
| `imager` | Rust | 依白名單抓圖、移除中繼資料、壓縮成 WebP、合併近似重複；可存本機或 S3 相容儲存（Cloudflare R2） |
| `public-api` / `public-web` | Rust / Next.js | 公開網站（伺服器端渲染） |
| `member-api` | Rust | 會員帳號：Email 驗證、密碼＋TOTP、權限 |
| `admin-api` / `admin-web` | Rust / Next.js | 後台：文章管理、刪除申請、推文遮蔽、會員、網站設定、稽核紀錄、維運 |
| `backup` | Rust | 每日資料庫備份（本機或 R2）、異地備份到 WebDAV（例如 Koofr）；一律先加密再上傳 |
| `notifier` | Rust | ntfy 通知、異常偵測 |
| `ops-agent` | Rust | 唯一能存取 Docker 的元件（無網路）：主機狀態、日誌、重啟白名單內的服務 |
| `db` | PostgreSQL 17 | 每個服務各自一個資料庫角色，只給需要的欄位權限；搭配 Row-Level Security |

### 爬取原則

- 對 PTT 的請求間隔最少 1 秒（程式內建下限，設定改不掉）。
- 依推文速度分 5 級決定複查頻率；冷門文章整個觀察期只抓 4 次。
- 只抓公開看板；文章被刪除後會記錄原因（作者自刪、板主刪除、過期、原因不明）。

### 安全設計

- 後台：密碼（Argon2id）＋強制 TOTP、敏感操作需重新驗證、CSRF 防護、Session token 只存雜湊。
- 稽核紀錄以雜湊鏈串接，資料庫層禁止修改與刪除。
- 敏感資料（IP、TOTP 金鑰、第三方 API 金鑰）以 XChaCha20-Poly1305 應用層加密；Email 與 IP 只存帶金鑰的雜湊。
- 抓圖有 SSRF 防護：只連公網位址、白名單圖床、轉址不能離開白名單。
- 所有可調整的規則都是網站設定（存在資料庫、有修改歷史）；安全底線寫在程式裡、設定改不掉。

## 部署

完整說明（單機、建置機＋正式機、搬家、備份還原）見 [docs/deploy.md](docs/deploy.md)。以下是單機的最短步驟。

需求：Docker（含 Compose v2 與 BuildKit）、OpenSSL。

```sh
cp .env.example .env            # 填入要綁定的內網 IP、允許的網址
scripts/gen-secrets.sh          # 產生資料庫密碼與各種金鑰（secrets/，不進版本控制）
scripts/gen-admin-cert.sh <內網 IP> [其他 IP…]   # 後台與內網預覽用的 HTTPS 憑證（自有 CA）
scripts/deploy.sh               # 建置並啟動全部服務（帶入版本資訊）
docker compose run --rm admin-api bootstrap <帳號>   # 建立第一位超級管理員（印出一次性初始密碼）
```

- 後台：`https://<內網 IP>:9443`；公開站內網預覽：`https://<內網 IP>:9444`
- 第三方服務的金鑰在後台輸入，加密存進資料庫：Resend、Turnstile 在「網站設定」；R2、WebDAV 在「儲存與備份」；ntfy（token 與伺服器、主題、通知事件）在「維運」。
- 正式機不想編譯時，在另一台電腦建置後用 `scripts/ship.sh <ssh 目標>` 傳過去（見 docs/deploy.md）。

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
（可在後台「網站設定 → 網站 → 原始碼網址」填入連結，公開站頁尾會顯示）。

文章與推文內容的著作權屬於原作者，不在本授權範圍內。

安全性問題請見 [SECURITY.md](SECURITY.md)。
