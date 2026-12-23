# 部署指南

這份文件不靠任何工具或 AI，照著指令做就能架起來、更新、搬家。

## 兩種架法

| | 單機 | 建置機 ＋ 正式機 |
|---|---|---|
| 適合 | 一台記憶體 ≥ 8 GB 的主機 | 正式機是小 VPS，另外有一台電腦可以編譯（例如家裡的電腦） |
| 編譯在哪 | 同一台 | 建置機（需要原始碼與 git） |
| 執行在哪 | 同一台 | 正式機（**不需要原始碼**，只放 `compose.yaml`、`db/`、`.env`、`secrets/`） |
| 更新指令 | `scripts/deploy.sh` | 在建置機執行 `scripts/ship.sh <正式機>` |

Rust 第一次編譯要 20–40 分鐘、約 4 GB 記憶體與 10 GB 磁碟（之後有快取就快很多）。小 VPS 上邊編譯邊跑服務容易記憶體不足，所以才建議分開。

「哪台是建置機、哪台是正式機」**不是網站設定**：在哪台執行 `ship.sh`，那台就是建置機；`ship.sh` 傳過去的目標就是正式機。

## 設定放在哪裡

| 種類 | 例子 | 存放位置 | 怎麼改 |
|---|---|---|---|
| 跟機器有關 | 要綁定的 IP、允許的網址、docker 群組 ID | 正式機的 `.env` | 編輯後執行 `docker compose up -d` |
| 金鑰與密碼 | 資料庫密碼、加密金鑰、後台 HTTPS 憑證 | 正式機的 `secrets/` | `scripts/gen-secrets.sh` 產生一次，**之後不要改** |
| 網站行為 | 爬哪些看板、頻率、圖片、備份時間… | 資料庫（網站設定） | 後台「網站設定」，即時生效、有修改紀錄 |
| 第三方服務金鑰 | R2、Resend、Turnstile、ntfy、WebDAV | 資料庫（加密） | 後台（存了就讀不回來） |

網站設定都在資料庫裡，搬家時跟著資料庫一起搬，不用重設。

## 單機

```sh
git clone <repo> pintt-mirror && cd pintt-mirror
cp .env.example .env                      # 填入內網 IP 與允許的網址
scripts/gen-secrets.sh                    # 產生 secrets/
scripts/gen-admin-cert.sh <內網 IP>       # 後台 HTTPS 憑證
scripts/deploy.sh                         # 建置並啟動
docker compose run --rm admin-api bootstrap <帳號>   # 第一位超級管理員
```

更新：`git pull && scripts/deploy.sh`（只更新部分服務：`scripts/deploy.sh imager backup`）。

## 建置機 ＋ 正式機

### 1. 正式機（第一次）

1. 安裝 Docker Engine 與 Compose 外掛（依 Docker 官方文件，用官方 apt 套件庫）。
2. 建立目錄，只有 root 能讀：
   ```sh
   sudo install -d -m 700 /root/pintt/pintt-mirror
   ```
3. 防火牆：對外只開需要的埠。後台（9443）與內網預覽（9444）**不要對公網開放**；
   用 VPN（例如 Tailscale／Headscale）連線時，`.env` 的 `ADMIN_BIND_TS` 填 VPN 的 IP。
   注意：Docker 發布的埠會繞過 nftables／ufw 的 INPUT 規則，所以要靠 `.env` 把服務綁在 `127.0.0.1` 或 VPN IP，
   而不是靠防火牆擋。
4. SSH 只允許金鑰登入（`PasswordAuthentication no`）。

### 2. 建置機（第一次）

```sh
git clone <repo> pintt-mirror && cd pintt-mirror
scripts/gen-secrets.sh                              # 產生 secrets/
scripts/gen-admin-cert.sh <正式機的 VPN IP> 127.0.0.1
cp .env.example .env.prod                           # 寫正式機要用的 .env
```

把 `.env` 與 `secrets/` 複製到正式機（**不要**複製 `secrets/admin_ca.key`：那是簽憑證用的私鑰，只留在建置機）：

```sh
scp .env.prod root@<正式機>:/root/pintt/pintt-mirror/.env
tar -cf - --exclude=admin_ca.key --exclude=admin_ca.srl secrets | ssh root@<正式機> 'tar -C /root/pintt/pintt-mirror -xf -'
```

建置機要能用 SSH 金鑰登入正式機（`ssh-copy-id root@<正式機>`）。

### 3. 第一次啟動與日常更新

```sh
scripts/ship.sh root@<正式機>                  # 全部服務
scripts/ship.sh root@<正式機> imager backup    # 只更新改到的服務
ssh root@<正式機> 'cd /root/pintt/pintt-mirror && docker compose run --rm admin-api bootstrap <帳號>'   # 只有第一次
```

`ship.sh` 做的事：在建置機 `docker compose build` → 把 `compose.yaml`、`db/`、`scripts/` 同步過去 →
`docker save | gzip | ssh … docker load` 傳映像檔 → 正式機 `docker compose up -d --no-build`（資料庫遷移會自動先跑）
→ `scripts/release.sh tag <commit>` 把這版另外標上 commit 編號，每個服務保留最近 3 版。
不會動到正式機的 `.env` 與 `secrets/`。

### 回退到舊版

執行中的永遠是 `:dev` 標籤，舊版以 commit 編號留著。在正式機的專案目錄：

```sh
scripts/release.sh list                       # 每個服務留著哪些版本（★ = 執行中）與最近的部署
scripts/release.sh rollback 268023a crawler   # 只把 crawler 切回 268023a
scripts/release.sh rollback 268023a           # 所有留著這版的服務都切回去
```

資料庫遷移只會往前，回退不會還原資料庫。新版只是加欄位、加表時，舊版通常照常運作；
如果遷移刪除或改名了欄位，舊版會出錯，請修正後重新部署，不要回退。

用一般帳號登入正式機（需要 sudo）時：`PINTT_SUDO="sudo -n" scripts/ship.sh user@<正式機>`。
正式機目錄不同時設 `PINTT_DIR`。

## 對外公開（Cloudflare Tunnel）

公開站不對主機開放任何連接埠，而是由 Cloudflare Tunnel 從主機往外連：

```
瀏覽器 ──HTTPS──▶ Cloudflare ──tunnel──▶ cloudflared ──▶ admin-web 的 http://:8080 ──▶ public-web／member-api
```

- `admin-web`（Caddy）的 `:8080` 是給 tunnel 專用的入口：只在 `edge` 網路，沒有對主機開放，
  所以可以信任 Cloudflare 帶來的 `CF-Connecting-IP`（流量限制、防濫用用的是這個 IP）。
- 後台另有 tunnel 入口 `:8081`（例如 `admin.pintt.cc`）。**一定要先在 Cloudflare Access 只放行管理員**，
  後台自己的密碼＋驗證碼是第二道。不想從外面進後台就不要接，維持只開在內網（`:9443`）。

步驟：

1. Cloudflare 後台 → Zero Trust → Networks → Tunnels → 建立 tunnel（cloudflared），複製 token。
2. 在正式機的專案資料夾執行 `scripts/setup-tunnel.sh`，貼上 token（畫面不會顯示）。
   它會把 token 存到 `secrets/tunnel_token`、在 `.env` 加上 `COMPOSE_PROFILES=tunnel`，然後啟動 `tunnel` 服務
   （cloudflared，和其他容器一樣唯讀、移除 capabilities、非 root）。之後 `scripts/deploy.sh`、`docker compose up -d` 都會一起管理它。
   換 token：`scripts/setup-tunnel.sh --replace`。不用 tunnel 的話什麼都不用做，預設不會啟動。

   > 想讓 tunnel 獨立於網站（換 tunnel 不用動網站），也可以另開一個 compose 專案跑 cloudflared，
   > 接到 `pintt_edge` 網路（`networks: { pintt_edge: { external: true } }`），效果相同。

3. tunnel 的 Public Hostname：你的網域 → `http://admin-web:8080`；後台網域（要的話）→ `http://admin-web:8081`。
   `.env` 的 `PUBLIC_ORIGINS`、`ADMIN_ORIGINS` 要加上這兩個網址（例如 `https://pintt.cc`、`https://admin.pintt.cc`），
   否則登入、修改等請求會被擋（Origin 不符），改完 `docker compose up -d member-api admin-api`。
4. 正式上線前，網域先加 Cloudflare Access（只讓自己進），確認一切正常、法律文件都準備好再拿掉。

## 搬家（換一台主機）

資料都在三個 Docker volume：`pintt_dbdata`（資料庫）、`pintt_images`（存在本機的圖片；圖片放 R2 的話幾乎是空的）、`pintt_backups`（本機備份）。
**`secrets/` 必須跟著搬、而且內容不能變**，否則資料庫裡加密的資料（TOTP、第三方金鑰、IP）會解不開。

1. 新主機照上面「正式機（第一次）」準備好，放好 `.env`（改成新主機的 IP）與舊主機的 `secrets/`。
   新 IP 要重新簽後台憑證：在建置機 `scripts/gen-admin-cert.sh <新 IP> 127.0.0.1`，再把 `admin_tls_crt`、`admin_tls_key` 複製過去。
2. 新主機先 `scripts/ship.sh` 傳好映像檔，但先不要讓它跑起來寫資料：`ssh root@<新主機> 'cd /root/pintt/pintt-mirror && docker compose down'`。
3. 舊主機停機（全部服務，包括資料庫，確保資料一致）：
   ```sh
   cd /root/pintt/pintt-mirror && docker compose stop
   ```
4. 逐一複製 volume（在建置機或任何能 SSH 到兩台的機器上執行）：
   ```sh
   for v in dbdata images backups; do
     ssh root@<舊主機> "docker run --rm -v pintt_$v:/v:ro postgres:17.12-bookworm tar -C /v -cf - ." \
       | ssh root@<新主機> "docker volume create pintt_$v >/dev/null && docker run --rm -i -v pintt_$v:/v postgres:17.12-bookworm tar -C /v -xpf -"
   done
   ```
5. 新主機啟動：`docker compose up -d --no-build`，確認後台能登入、文章數量正確。
6. 到後台「網站設定」把 `member.base_url`（信件裡的連結）改成新網址。
7. 舊主機先保留幾天（`docker compose stop` 的狀態），確認新主機穩定後再刪除：`docker compose down -v`（**會刪掉資料**）。

## 備份與還原

- `archive.keep_days` 預設為 0，一般文章保留在伺服器。設定為正數時，超過該發文天數的一般文章會搬到冷儲存。
  補回的舊文照常搬到 `archive/`；有權限的會員可搜尋並排隊取回。冷儲存上的舊文只有一份（要更安全請自行備份 WebDAV 空間）。
  若需將 backup 退到 `72ff396` 之前，先將 `archive.keep_days` 設為 `3650`，以免啟動舊版後按預設 30 天搬走一般文章。
- 備份全部以 `secrets/backup_key` 加密：
  - **完整備份**（每天 `backup.hour`）：整個資料庫（包括伺服器上保留的文章與推文），直接上傳冷儲存（保留 `offsite.keep` 份），
    上傳失敗才暫存本機並通知。
  - **網站資料備份**：不含文章、推文、版本、快照、連結、圖片紀錄。本機每天一份（保留 `backup.keep` 份）；
    冷儲存每小時一份（保留 `backup.site_offsite_keep` 份）。資料庫壞了但硬碟還在時，用它讓網站先回來。
### 還原順序

1. 準備原版的 `secrets/` 與相容版本的 Compose 設定。另存異地副本，任何新增或更換後都要同步更新。
   - `backup_key` 用於備份，`ip_key` 用於封存的 IP 資料。
   - `member_key`、`totp_key` 用於會員和後台的既有驗證資料，`secrets_key` 用於資料庫裡的服務憑證。
   - 資料庫服務需要 `db_owner_pw`、`db_crawler_pw`、`db_public_pw`、`db_imager_pw`、`db_admin_pw`、
     `db_notifier_pw`、`db_member_pw`、`db_backup_pw`、`db_seo_pw`。正式入口另備 `admin_tls_crt`、`admin_tls_key`、`tunnel_token`。
2. 在隔離主機準備空資料庫，先跑初始化以建立所需角色。解開最新成功的完整備份成暫存檔，確認解包命令成功。
   使用與備份相容的 `pg_restore --exit-on-error --single-transaction`。若初始化順帶建立過資料表，依後台還原指令在隔離庫先清除衝突的 schema。
   解包或還原失敗時保留備份與錯誤紀錄，停止後續啟動。
3. 驗證公開與會員讀取、近期文章、備份紀錄及冷儲存文章和索引後，才規劃正式切換。寫入正式庫以前，先停掉網站入口以及會查詢或寫入資料的 PinTT 服務，
   包括 crawler、imager、backup、notifier、seo、admin-api、member-api、public-api，並另存當前正式庫以便回復。
4. 正式庫同樣使用 `pg_restore --exit-on-error --single-transaction`，確認成功後才套用後續遷移、啟動服務。
   核對網站、會員登入、冷儲存還原與備份排程，再移除暫存的解包檔。

索引段遺失時使用 `backup rebuild-archive-index`。有文章包缺失或截斷時，預設保留原索引並結束。
若需先救回可讀的文章，執行 `backup rebuild-archive-index --allow-missing`。它會重建可讀的包，保留仍指向不可讀包的索引，列出待修復的包並以非零結束碼回報不完整。找回缺包後，再用預設方式重建。
主機整台不見、只剩冷儲存檔案時，可用 `backup decrypt-archive` 離線取出舊文。
實際備份名稱與解包指令可查後台「儲存與備份」的「怎麼還原」。

## 某些圖床連不上：代抓服務（pintt-catch）

正式機連某個圖床有網路問題（路由不通、一直逾時）時，可以在另一台連得到的機器跑 [pintt-catch](https://github.com/pintt-cc/pintt-catch)（獨立的小專案，部署方式見它的 README），讓那些圖床的圖改由它代抓：

1. 在那台機器部署 pintt-catch，`.env` 的 `LISTEN` 只填內網／VPN 位址，`ALLOW_IPS` 填正式機的 IP。
2. 後台「網站設定 → 圖片」：
   - `imager.catch.addr`：pintt-catch 的 `IP:埠`
   - `imager.catch.hosts`：要改走代抓的網域（逗號分隔，含子網域，例如 `imgur.com`）
3. 約一分鐘內生效，不必重啟。清空任一個就恢復直接抓。

白名單、轉址判斷、去除中繼資料與壓縮都還是在 pintt-imager 做；代抓服務只負責連線。代抓服務連不上時該圖床暫停 10 分鐘，不算重試次數。
