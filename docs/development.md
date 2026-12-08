# 開發指南

給接手開發的人（不論是人或 AI）：寫程式前先讀這份與 [architecture.md](architecture.md)。
這裡記錄的是**從程式碼看不出來、但做錯會出事**的規則與陷阱。

## 原則

1. **條款要跟實際做法一致。** 關於頁（`web/public/pages/about.tsx`）的服務條款與隱私權政策描述的是系統真實行為。
   改了公開期間、保存方式、第三方服務、會記錄什麼資料，**同一個 commit 要一起改關於頁**。
2. **網站不依賴 AI 運作。** 不要加入需要呼叫 LLM 才能運作的功能；所有規則都是程式或網站設定。
3. **對外禮貌。** 對 PTT 的請求間隔至少 1 秒（程式底線）；User-Agent 寫明本專案（`pintt-mirror/0.1 (+https://pintt.cc)`），
   **不偽裝成瀏覽器**。被圖床限流時退避，不要換 IP 或偽裝繞過。
4. **秘密不進 git。** `secrets/`、`.env` 都在 `.gitignore`；第三方金鑰只在後台輸入（加密存資料庫）。
   測試與文件裡不要放真實的 token、密碼、內網位址、個人資料。
5. **不刪資料、不關服務，除非明確要做這件事。** 正式機上的資料刪除一律先確認。
6. **介面與註解用繁體中文**，用語跟現有程式一致（推、噓、爆文、看板、原文…）。

## 專案結構

```
crates/
  common/      共用：網站設定定義（settings.rs）、加密、通知佇列、PTT 內文結構、看板中文名
  crawler/ imager/ public-api/ member-api/ admin-api/ backup/ notifier/ ops-agent/
web/
  public/      公開站（Next.js，pages router，SSR）
  admin/       後台（Next.js 靜態輸出）＋ Caddyfile（所有入口）
db/migrations/ 資料庫結構（依編號套用）
scripts/       部署、測試、匯出公開版本
docs/          文件
Dockerfile     所有 Rust 服務共用的多階段建置（target 名稱 = 服務名稱）
compose.yaml   所有服務
```

## 常見修改的步驟

### 新增網站設定

1. 在 `crates/common/src/settings.rs` 加一行 `def!(...)`：key 用 `分類.名稱`，給型別、範圍、預設值、說明。
   範圍上下限要考慮安全（例如不能讓爬蟲更快）。
2. 程式裡用 `live.get().int("key")`／`.bool()`／`.text()` 讀（每 60 秒自動重讀）。
3. 後台設定頁會自動出現。**同一個外部服務的設定放同一個分類**（例如 Turnstile 的 site key 和 secret key 都在「防機器人（Turnstile）」）。
   分類順序與「放在別頁的分類」在 `web/admin/pages/settings.tsx` 的 `ORDER`、`ELSEWHERE`（通知、異常偵測在維運頁；備份、圖片存放在儲存與備份頁）。
4. **重建所有 Rust 服務**（它們都編譯進同一份定義），否則舊服務會對新 key 一直警告。
5. 設定會影響條款內容的（例如公開天數），關於頁要一起改，或讓關於頁讀設定值。

### 修改資料庫結構

1. 新增 `db/migrations/00NN_說明.sql`，編號接續；**已套用過的檔案絕對不要改**（migrate 依檔名判斷是否已套用）。
2. 新表要 `GRANT` 給需要的角色，只給需要的操作與欄位（例如 `GRANT UPDATE (folder) ON ...`）。
   沒給權限，服務會在執行時才出錯。
3. 有 RLS 的表（`archive.articles`、`config.secrets`），新角色要另外寫 `CREATE POLICY`。
4. 公開站要讀的資料一律經過 `pub.*` 檢視表；會員經過 `mem.*`。不要直接把 `archive` 的權限給 `pintt_public`。
5. CHECK 限制要注意，例如 `ops.notifications.source` 只能是 `event`／`alert`／`test`。
6. 正式機部署時，migration 檔要放到正式機的 `db/migrations/`，再 `docker compose up -d migrate`。

### 新增第三方金鑰

改三處：admin-api `ops.rs` 的 `SECRET_KEYS`、讀它的服務的 RLS 政策（新 migration）、
後台輸入欄位（`web/admin/components/SecretKeys.tsx` 的 `SECRETS`，指定它屬於哪個設定分類，會顯示在那一區）。讀取時用 `secret_aad(key)` 當 AAD 解密。

### 發通知

```rust
pintt_common::notify::enqueue(&pool, "event", "event.something", "標題", "內容", 3, &["tag"]).await?;
```

source 只能是 `event`、`alert`、`test`。通知失敗通常不該讓主要工作中斷（收信、備份…），請自己決定要不要 `?`。

### 新增公開頁面

- 頁面用 `Layout`，資料在 `getServerSideProps` 向 public-api 拿（一頁一次請求）。
- 不想被收錄的頁面（帳號、登入、申請…）加到 `web/public/pages/robots.txt.tsx` 的 Disallow。
- 外部連結只接受 `http(s)://`，加 `rel="noopener noreferrer"`；不要用 `dangerouslySetInnerHTML`。
- CSP 在 `web/admin/Caddyfile` 的 `public_site`：要載入新的外部資源得改 CSP（並想清楚是否必要）。
- 文章標題用 `titleOf()`（`lib/format.ts`），PTT 上有些文章沒有標題。

### sqlx

sqlx 0.9 的查詢字串必須是 `&'static str`：**不能用 `format!` 組 SQL**（也是防注入）。
需要共用片段時用 `concat!` 組成編譯期常數（例子：`member-api/src/reading.rs` 的 `visible_sql!`）。

## 建置與測試

```sh
scripts/test.sh                 # 全部 Rust 單元測試（在 rust 容器裡跑，快取在 pintt-build-* volume）
scripts/test.sh -p pintt-notifier   # 只跑一個 crate（參數直接交給 cargo test）
scripts/e2e-admin.sh            # 後台 API 端對端（暫時資料庫）
scripts/e2e-member.sh           # 會員 API 端對端
docker compose build <服務…>    # 建置映像檔
```

- `Cargo.lock` 有進版本控制，建置用 `--locked`。加相依套件後要更新 lock 檔，例如
  `cargo update -p <crate> --offline`（在 rust 容器裡）。
- 前端：`web/public`、`web/admin` 各自 `npm ci`；`npm audit` 應為 0。
- 安全檢查：`cargo audit`（目前只有 chrono「無人維護」的警告，沒有可升級版本）。

### ⚠ 建置陷阱：改了程式碼，映像檔卻還是舊的

cargo 用**檔案修改時間**判斷要不要重編，BuildKit 用**檔案內容**判斷快取。
如果把檔案複製到建置機時保留了舊的修改時間（例如 `tar x` 預設行為、`cp -p`），
cargo 可能認為不用重編，BuildKit 又把這個舊結果快取起來，之後怎麼 `touch` 都沒用。結果：建置顯示成功，執行檔裡卻沒有新程式。

- 同步檔案用 `tar xmf`（`m`：修改時間設成現在）或 `git pull`。
- **部署後確認新程式真的在映像檔裡**：例如打新的 API 路徑，或
  `docker create --name chk <映像>; docker cp chk:/ - | grep -a -c '<新程式裡的字串>'; docker rm chk`。
- 不在的話：`docker compose build --no-cache <服務>`。

### ⚠ 其他踩過的坑

- **Next.js 建置失敗會讓同一次 `docker compose build` 裡的其他映像檔都沒建**：錯誤訊息要看完，不要只看最後一行。
- **改了 `settings.rs` 只重建一個服務**：其他服務會一直警告「不認識的設定」（不影響運作，但會洗版日誌）。
- **Caddy 設定**：`caddy validate` 需要憑證檔存在；只檢查語法用 `caddy adapt --config Caddyfile`。
  Caddyfile 裡 `handle` 會依匹配規則排序，不是照書寫順序執行；不確定時實際打一次確認。
- **IMAP／SMTP、WebDAV 等外部連線**：每一步都要有逾時（連線、等回應），不能只有整體逾時，否則伺服器卡住時要等很久才知道。

## 發布公開版本（GitHub）

開發用的 repo 有內部歷史；公開 repo 用 `scripts/export-public.sh` 匯出：只取 HEAD 的檔案、
用不進版本控制的黑名單（`secrets/public-blocklist.txt`）擋掉內網位址等字串，再在公開 repo 新增一個 commit。

```sh
# 工作目錄要乾淨（先 commit）
PUBLIC_AUTHOR="PinTT <noreply@pintt.cc>" scripts/export-public.sh <公開 repo 目錄> "更新說明"
cd <公開 repo 目錄> && git show --stat   # 推送前自己再看一次
git push
```

- 公開 repo 的作者一律是專案身分，不要出現個人姓名、Email、帳號。
- 推送用專案專屬的 deploy key，不要用個人的 GitHub 金鑰。
- 黑名單擋到時會中止並列出命中的檔案；修掉再匯出，不要為了過關把黑名單改小。
