# 給 AI 程式助手（以及所有開發者）

開始修改前，先讀：

1. [docs/development.md](docs/development.md)：開發原則、常見修改的步驟、建置陷阱。
2. [docs/architecture.md](docs/architecture.md)：服務、資料庫權限、加密、設定、通知怎麼接在一起。
3. 要動的檔案開頭的 `//!` 註解。

最重要的幾條：

- 關於頁的服務條款與隱私權政策要跟實際行為一致；改行為就同時改條款。
- 秘密不進 git；第三方金鑰只在後台輸入。不要把 token、密碼、內網位址寫進程式、測試或文件。
- 對 PTT 與圖床保持禮貌：請求間隔有底線、User-Agent 標明本專案、不偽裝瀏覽器、被限流就退避。
- 網站運作不依賴 AI。
- migration 已套用過就不能改；新表記得 GRANT；`ops.notifications.source` 只能是 event／alert／test。
- 改 `crates/common/src/settings.rs` 後所有 Rust 服務都要重建；部署後確認新程式真的在映像檔裡。
- 介面與註解用繁體中文。
- 改了行為就在同一個 commit 更新 docs/。
