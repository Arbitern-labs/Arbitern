# Docker 部署

## 當前方案

應用版本遵循 [SemVer](https://semver.org/)：`MAJOR.MINOR.PATCH`，開發版本帶 `-dev.N` 後綴。唯一來源是 `web/control-ui/package.json`，`package-lock.json` 同步修改，界面原樣顯示 `v<版本>`。

- `dev`：版本爲下一個發佈目標加 `-dev.N`，每次提交 `N` 遞增 1，例如 `1.4.0-dev.4 → 1.4.0-dev.5`。按 SemVer 排序，`1.4.0-dev.N` 小於 `1.4.0`。
- 上線（`dev` 合入 `main`）：去掉後綴，`1.4.0-dev.N → 1.4.0`。之後 `dev` 的目標變爲下一個小版本，從 `1.5.0-dev.1` 開始。
- 線上緊急修復：直接在 `main` 上遞增 `PATCH`，例如 `1.4.0 → 1.4.1`，並合回 `dev`。
- 標籤：每次推送 `main` 都打帶註釋標籤 `v<版本>`（如 `v1.4.0`），與 `main` 一起推送；已發佈的標籤不移動、不覆蓋。
- `MAJOR`：只在有不兼容變更並明確決定時遞增，`dev` 目標改爲 `2.0.0-dev.N`。
- 發佈失敗後修復重推沿用同一發佈版本號。

版本隨前端靜態資源構建，瀏覽器顯示舊版本說明當前頁面仍在運行舊前端。

項目使用單個 Docker 鏡像和單個容器：Rust `arb-engine`、控制 API 和編譯後的 PWA 一起發佈。PWA 仍是獨立的前端構建產物；Cloudflare Access 是默認身份邊界，應用進程只管理可選 TOTP 及綁定後的 Session 與 CSRF，行情、賬戶、策略、Hedging、下單和賬本繼續由 Engine 運行時負責。

鏡像構建從 `package-lock.json` 的公共 npm registry 固定地址安裝 PWA 依賴，Rust release 的 Cargo 並行數在構建時按構建節點自動確定：取 CPU 核數與“可用內存（同時參考 cgroup 內存上限）÷ 2 GiB”中較小者，至少 1；2 GB 級節點仍爲單 job，專用的 16 核 / 64 GB 編譯服務器爲 16 job。需要固定時用構建參數 `CARGO_BUILD_JOBS=N` 覆蓋；默認值 `auto` 不變，計算結果不進入緩存鍵，切換構建機不會因此使 Rust 層失效。構建日誌的 `cargo jobs:` 行記錄實際取值。Dockerfile 使用 BuildKit cache mount 跨部署複用 npm、Cargo registry/git 與 release `target`，且前端產物不進入 Rust builder；因此純界面修改不會再觸發 Rust 編譯，Rust 源碼修改也會複用未變化的依賴產物。首次構建或構建緩存被清理後仍需完整編譯。這些 cache mount 保存在執行構建的那臺機器的 BuildKit 本地緩存裏，不隨代碼或鏡像遷移：換用新的構建服務器（如 Dokploy 的 Build Server）後第一次構建一定是冷構建，之後在同一臺構建服務器上纔會複用。

Rust 輸入僅複製 `Cargo.toml`、`Cargo.lock`、`apps/` 和 `crates/` 到 `/input`，構建時以 `rsync --checksum --no-times --delete` 同步至獨立的 `arbitern-cargo-workspace` 緩存 `/src`。內容未變的文件保留緩存中的修改時間，實際修改或回退的文件使用本次同步時間，刪除的源碼同步刪除；`/src/target/` 明確排除，繼續使用原有獨立 target 緩存。這樣遠端重新 checkout 不會僅因文件時間變化觸發所有本地 crate 重編譯。工作區與 target 掛載均使用 `sharing=locked`，同步、編譯及複製 `/out/arb-engine` 在同一個 `RUN` 中完成。`rsync` 只安裝在 Rust builder，不進入運行鏡像。

冷緩存仍完整編譯；首次採用源碼緩存時需要建立源碼副本並重編譯本地 crate，但原有 Cargo registry/git 與 target 緩存 ID 不變，已編譯的第三方依賴可繼續複用。熱緩存下，修改某個 crate 仍會按 Cargo 依賴關係重編譯該 crate 及其下游，並非所有 Rust 修改都能跳過主程序編譯。此緩存優化本身不改變 Cargo 並行度（並行度見上文自動取值）、不降低 release 優化等級，也不遷移到 GitHub Actions；若以後遷移，必須另外保存並恢復 BuildKit 的源碼與 target 緩存掛載，普通 Docker 層緩存不等價於這些緩存。

`.dockerignore` 使用 `**/target` 和 `**/node_modules` 排除任意深度的本地產物，避免把 `web/control-ui/node_modules` 複製進前端 builder、覆蓋 `npm ci` 安裝的依賴。原先不含 `**/` 的規則只排除根目錄同名路徑；本地已有依賴時也會增加構建上下文傳輸量。

2026-09-22 構建緩存優化驗證（未正式部署）：在既有 2 核、約 2 GB 的日本構建節點使用隔離源碼副本與測試鏡像，沿用單 job 和第三方依賴緩存。首次建立源碼緩存的 Rust 編譯爲 13 分 34 秒；立即重複構建整鏡像爲 6.18 秒，Rust 層 `CACHED`；純 CSS 修改爲 28.68 秒，Rust 層仍 `CACHED`。模擬全部 Rust 源碼重新 checkout 的時間戳並只修改不參與生產構建的 Playground 後，Cargo 無模塊重編譯，整鏡像爲 5.40 秒；再只修改主程序（測試註釋），僅 `arb-engine` 重編譯，Rust 爲 5 分 19 秒、整鏡像爲 5 分 25 秒，其餘 14 個本地模塊和第三方依賴均複用。這些數據代表本次修改範圍與緩存條件，不代表所有後端變更的固定耗時。

同長度內容修改、舊時間戳回退、源碼刪除和 target 保留的小型校驗通過；獨立 Docker 上下文實驗確認根目錄及嵌套 `node_modules/target` 均被排除。`docker build --check .` 仍對既有布爾開關 `ARBITERN_AUTH_REQUIRED=true` 報 `SecretsUsedInArgOrEnv`，未發現真實祕密；僅在驗證命令中跳過該規則後其餘檢查通過，Dockerfile 未全局禁用檢查。本次未觸發 Dokploy 部署或替換運行服務。後續緩存驗收應同時檢查重複構建的 `CACHED`、純 UI 修改跳過 Rust、重新 checkout 後僅重編譯受影響模塊，不能只比較總耗時。

默認 Compose 只把容器端口綁定到宿主機 loopback：

```text
http://127.0.0.1:8787
```

這是隻供 Cloudflare Tunnel 在本機回源的 HTTP 端口，不提供 TLS。生產域名必須先配置 Cloudflare Access 應用與 Allow Policy，並讓 Tunnel 在回源前驗證 Access Token；直接公開此端口既會傳輸明文 Session/控制請求，也會繞過 Cloudflare 身份准入。

## 啓動

在倉庫根目錄執行：

```bash
docker compose build
docker compose up -d
docker compose logs -f arbitern
```

第一次通過 Cloudflare Access 進入控制檯時，頁面會建議綁定 Google Authenticator、Microsoft Authenticator、1Password 或其他兼容 TOTP 的驗證器，但可以選擇“稍後設置”並直接進入。未綁定時只依賴 Cloudflare Zero Trust；綁定並確認首個 6 位動態碼後，應用才建立 12 小時會話，後續進入時要求 TOTP。設置頁可以隨時綁定或移除 TOTP。應用不再創建 `setup-token.txt`、本地用戶名或密碼。

從舊版本升級時，認證狀態會從 schema v1 原子遷移到 v2：已綁定的加密 TOTP Secret 會保留，用戶名、密碼摘要、初始化 Token 和舊會話會刪除；舊賬戶尚未綁定 TOTP 時繼續只使用 Cloudflare Zero Trust，並顯示可跳過的綁定建議。

Cloudflare 要求 origin 驗證 Access JWT；本應用不自行解析該 JWT，因此部署時必須在 `cloudflared` 的 Public Hostname/Tunnel 配置中啓用 **Protect with Access**。Cloudflare 對該選項和 JWT 驗證責任的說明見 [Origin parameters](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/configure-tunnels/origin-parameters/#access) 與 [Validate JWTs](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/)。

## 數據和密鑰

Docker Volume `arbitern-data` 保存加密賬戶文件、`ledger.sqlite3`、`spread-history.sqlite3`、認證狀態以及各自的 WAL/SHM 文件。生產環境應備份整個數據卷，並將備份加密存放在獨立位置。

生產部署應從祕密管理系統注入：

```text
ARBITERN_CONTROL_MASTER_KEY
ARBITERN_AUTH_MASTER_KEY
```

未注入時程序會在數據目錄生成本地密鑰，適合開發或單機測試，不適合作爲唯一的生產密鑰保管方式。

2026-09-11 發佈前備份：在應用卷之外的宿主機受限備份目錄保留加密歸檔，SQLite 使用在線 backup API 並通過 `quick_check`，其他文件保持原樣；不直接打包活動 WAL。歸檔爲 tar.gz，經 OpenSSL AES-256-CBC、PBKDF2（200000 次）加鹽加密，並驗證解密後的目錄可讀。解密口令使用備份時已有的 `ARBITERN_CONTROL_MASTER_KEY`，通過文件描述符傳給 OpenSSL，不寫入命令、日誌或倉庫。恢復時先解密到獨立目錄並校驗，在引擎停止後按原目錄恢復，不能覆蓋運行中的數據庫。該備份位於同一宿主機，不替代異地備份。

2026-09-15 發佈前備份：繼續使用上述加密流程，在應用數據卷之外生成完整歸檔；三份 SQLite（含卷內歷史備份）均通過在線 backup 與 `quick_check`，加密後重新解密並覈對歸檔 SHA-256 一致。此次發佈前檢查通過 909 項 workspace 測試（23 項忽略）、格式、嚴格 Clippy、執行合同、前端構建及完整 32 項隔離界面流程；生產四個賬戶鏡像均爲空倉，訂單均爲已成交狀態。該狀態只代表發佈前檢查時刻，不替代交易所實盤驗收。

2026-09-16 發佈前備份：爲交易模式與倉位階梯版本生成加密數據卷歸檔，三份 SQLite 均通過 `quick_check`，解密後的歸檔 SHA-256 與原始歸檔一致。持續寫入的歷史庫使用顯式只讀事務固定備份快照，避免分頁備份反覆從頭讀取；不停止應用或複製活動 WAL。發佈前賬戶鏡像顯示四個賬戶運行正常、無非零倉位和訂單，現有策略停用；切換繼續使用單副本 `stop-first`。

2026-09-16 自動盤口定量發佈前備份：再次生成獨立加密數據卷歸檔，所有 SQLite 在線快照通過 `quick_check`，解密後的歸檔 SHA-256 一致。發佈前四個賬戶運行正常、無非零倉位和訂單，策略仍停用；舊執行 JSON 單筆上下限讀取時忽略，新保存只寫最大倉位。回退到舊金額合同版本時需使用發佈前備份恢復控制配置。

2026-09-16 單選器 v0.1.76 發佈前備份：生成獨立加密數據卷歸檔，三份 SQLite 在線快照均通過 `quick_check`，解密後的歸檔 SHA-256 一致。發佈前四個賬戶運行正常，賬戶鏡像無非零倉位與未完成訂單，已有策略停用；僅修改前端控件和版本，沿用單副本 `stop-first` 與原構建緩存。


2026-09-17 訂單恢復 v0.1.77 發佈前備份：完整數據卷加密歸檔已生成，三份 SQLite 在線快照均通過 `quick_check`，解密後的歸檔 SHA-256 一致。發佈前四個賬戶運行正常，賬戶鏡像無非零倉位與未完成訂單，現有策略停用；929 項 workspace 測試、格式、嚴格 Clippy、執行合同、前端構建及 33 項隔離界面流程通過。保留單副本 `stop-first`、Cargo 單 job 與既有構建緩存。

2026-09-17 簡化選幣與幣名映射 v0.1.78 發佈前備份：生產完整數據卷已生成獨立加密歸檔，三份 SQLite 在線快照均通過 `quick_check`，解密後的歸檔 SHA-256 一致。發佈前賬戶鏡像無非零倉位和未完成訂單，四個賬戶運行正常，既有策略停用；沿用單副本 `stop-first`、Cargo 單 job 與既有 BuildKit 緩存。新增幣名映射表隨啓動遷移，既有策略繼續保存原生產品身份。發佈副本 932 項 Rust 測試、格式、嚴格 Clippy、執行合同、前端構建及 34 項完整隔離界面流程通過。

2026-09-17 對照審計 v0.1.79 發佈：提交審計資料與離線復現測試，生產交易邏輯未改；發佈前 `scripts/check.sh` 通過（937 項通過、23 項忽略），前端構建通過。生產數據卷已生成獨立加密歸檔，三份 SQLite 在線快照通過 `quick_check`，解密後的歸檔 SHA-256 一致；發佈前四個賬戶運行正常、無非零倉位和訂單，既有策略停用。部署繼續使用單副本 `stop-first`、Cargo 單 job 與既有 BuildKit 緩存。

2026-09-17 幣名映射置頂 v0.1.80 發佈前備份：生產數據卷已生成獨立加密歸檔，三份 SQLite 在線快照通過 `quick_check`，解密後的歸檔 SHA-256 一致。發佈前四個賬戶運行正常、無非零倉位和訂單，既有策略停用。本次僅調整頁面順序與分隔樣式；前端構建及 1058px/390px 佈局檢查通過，沿用單副本 `stop-first` 與既有 BuildKit 緩存。

2026-09-18 到達時間與停用卡提示 v0.1.81 發佈前備份：完整數據卷已生成獨立加密歸檔，三份 SQLite 在線快照通過 `quick_check`，重新解密後的歸檔 SHA-256 一致。發佈前四個賬戶運行正常，四張策略均停用，賬戶鏡像無非零倉位，訂單均爲 filled/expired 終態。發佈前 938 項 Rust 測試、格式、嚴格 Clippy、執行合同、前端構建及完整 34 項隔離界面流程通過。本版移除交易模式源時間門禁、修正共享接收差值截零，並取消停用卡的方向告警；沿用單副本 `stop-first`、Cargo 單 job 和既有 BuildKit 緩存。


2026-09-18 百分比卡片 v0.1.82 發佈前備份：完整生產數據卷已生成獨立加密歸檔，三份 SQLite 在線快照通過 `quick_check`，解密後的歸檔 SHA-256 一致。發佈前四個賬戶運行正常、四張策略停用、無非零倉位和未完成訂單；前端構建、完整 34 項隔離界面流程、938 項 Rust 測試（23 項既有忽略）、格式、嚴格 Clippy 與執行合同檢查通過。本次僅修改前端展示/輸入與文檔，保留單副本 `stop-first`、現有賬戶和策略配置以及 BuildKit 緩存；Rust 編譯層應直接複用緩存。

2026-09-18 策略複製與單輪運行 v0.1.83 發佈前備份：完整生產數據卷已生成獨立加密歸檔，三份 SQLite 在線快照通過 `quick_check`，解密後的歸檔 SHA-256 一致。發佈前四個賬戶運行正常、四張策略停用，無非零倉位和未完成訂單。本版新增策略複製及默認單輪運行，修正非 BBO 行情展示時效與空倉按鈕；舊執行配置缺少 `single_round` 時按單輪恢復，連續運行需顯式取消勾選。沿用單副本 `stop-first`、Cargo 單 job、現有數據卷和 BuildKit 緩存。

2026-09-18 空倉卡片 v0.1.84 發佈前備份：完整生產數據卷已生成獨立加密歸檔，三份 SQLite 在線快照通過 `quick_check`，解密後歸檔 SHA-256 一致。發佈前四個賬戶運行正常，賬戶鏡像無非零倉位和未完成訂單；1 張策略啓用、3 張停用，保留原狀態和配置。前端構建、完整 35 項隔離界面流程、939 項 Rust 測試（23 項既有忽略）、格式、嚴格 Clippy 與執行合同通過。本次僅調整空倉時“實開實清”的顯示條件，沿用單副本 `stop-first` 和既有 BuildKit 緩存，Rust 編譯層應直接複用緩存。

2026-09-18 修復與卡片 v0.1.85 發佈前備份：完整生產數據卷已生成獨立加密歸檔，三份 SQLite 在線快照通過 `quick_check`，解密後歸檔 SHA-256 一致。發佈前四個賬戶運行正常，無非零倉位和未完成訂單；六張策略中一張啓用、五張停用，保留原配置和狀態。本版刪除補倉反向回退、確保退出先雙腿平倉，支持普通策略負/零開倉閾值，並新增本輪淨利潤、隱藏內部組合鎖提示。942 項 Rust 測試（23 項既有忽略）、格式、嚴格 Clippy、執行合同、前端構建及完整 36 項隔離界面流程通過。沿用單副本 `stop-first`、Cargo 單 job、現有數據卷和 BuildKit 緩存；Rust 源碼變更需重新編譯應用並複用未變化的依賴。

2026-09-19 Bybit 合約隔離 v0.1.86 發佈準備：生產數據卷已生成獨立加密歸檔，三份 SQLite 在線快照通過 `quick_check`，解密後的歸檔 SHA-256 一致。發佈前 Bybit 合約因 TUSDT 單向而未完成初始化，其餘賬戶產品運行；兩個策略啓用、四個停用，賬戶鏡像有一筆既有 FR 非零倉位，所見訂單均已成交。本版按合約阻止單向下單，保留完整賬戶事實及原單恢復。沿用單副本 `stop-first`、Cargo 單 job 和既有 BuildKit 緩存，保留策略配置與倉位；部署後已啓用的 LSK 策略可恢復評估。

2026-09-19 批次整改 v0.1.88 發佈準備：完整生產數據卷已生成獨立加密歸檔，三份 SQLite 在線快照通過 `quick_check`，解密後歸檔 SHA-256 一致。發佈前四個賬戶運行正常、九個執行產品就緒；賬戶鏡像有兩條既有非零倉位，無未完成訂單；六個策略中一個運行、五個停用。發佈保留賬戶、倉位及策略配置，不手工調倉或啓停策略。當前工作樹已通過 workspace 測試、格式、嚴格 Clippy、執行合同、前端構建和完整隔離 UI 工作流，並完成本地服務啓動覈驗。普通/FR 改爲逐信號批次合同，活動批次及 Intent 不跨進程恢復；切換前再次覈對未完成訂單。沿用單副本 `stop-first`、Cargo 單 job、原數據卷和 BuildKit 緩存，不清理緩存。

2026-09-19 WS 單一盤口 v0.1.89 發佈準備：從工作區單獨提取已確認的盤口改造，未包含另一項首批額度校驗改動。獨立發佈副本通過 955 項 Rust 測試（23 項既有忽略）、格式、workspace/all-targets 嚴格 Clippy、執行合同及前端構建。完整生產數據卷已生成加密備份，三份 SQLite 在線快照通過 `quick_check`，重新解密後的歸檔 SHA-256 一致。發佈前四個賬戶運行正常、九個執行產品就緒，兩條既有非零倉位、無未完成訂單；六張策略分別爲一張運行、一張只減倉、四張停用，保留原配置和倉位。沿用單副本 `stop-first`、Cargo 單 job 與既有 BuildKit 緩存，不清理緩存。

2026-09-21 OKX REST 時間戳 v0.1.90 發佈準備：生產完整數據卷已生成獨立加密歸檔，三份 SQLite 在線快照均通過 `quick_check`，重新解密後的歸檔 SHA-256 一致。發佈前四個賬戶運行正常、九個執行產品就緒，兩條既有非零倉位，賬戶鏡像無未完成訂單；七張策略分別爲兩張運行、一張只減倉、四張停用。已有行情 BBO 過期阻塞記錄，本次僅修復 OKX 私有 REST 時間戳及錯誤提示，不修改行情或策略行爲。獨立發佈副本通過 957 項 Rust 測試（23 項既有忽略）、格式、workspace/all-targets 嚴格 Clippy、執行合同及前端構建。沿用單副本 `stop-first`、Cargo 單 job、原數據卷及 BuildKit 緩存，保留賬戶和策略配置，不手工調倉。

2026-09-22 全賬戶開發清理 v0.1.93 發佈準備：獨立發佈包僅包含全賬戶清理、相關協議和幣種單位修正及等待舊輪次的診斷文案；其他未提交的首批額度和盤口置灰改動保留在工作區。發佈副本通過 1006 項 Rust 測試（23 項既有忽略）、格式、嚴格 Clippy、執行合同、前端構建和 37 項隔離 UI 流程。完整生產數據卷已生成加密備份，三份 SQLite 在線快照通過 `quick_check`，重新解密後的歸檔 SHA-256 一致。發佈前六個賬戶運行、十一個執行產品就緒，四條既有非零倉位，無未完成訂單；八張策略爲五停用、兩運行、一隻減倉。保留原賬戶、倉位與策略配置，沿用單副本 `stop-first`、Cargo 單 job 和現有 BuildKit 緩存。部署只發布清理入口，平倉和清庫仍須操作者在界面確認觸發。

2026-09-22 10:24（北京時間）全賬戶開發清理 v0.1.93 部署完成：提交 `f17290c2b10293dfcaa634f5054b9e0f457b51ae` 已推送，Dokploy 狀態 `done`，單副本 `stop-first` 更新完成。Rust release 保留單 job 並複用既有 Cargo/BuildKit 緩存，鏡像構建完成後切換；線上 JS/CSS 的 SHA-256 與獨立驗證產物逐個一致，版本爲 0.1.93。健康狀態 `ok`、6 個賬戶全部運行、11 個執行產品就緒，容器重啓及啓動 panic/ERROR 均爲零。與本次發佈前加密備份逐條比較，8 張策略及 8 條執行設置無新增、刪除或字段變化；檢查時仍爲 5 張停用、2 張運行、1 張只減倉，賬戶鏡像有 4 條既有非零倉位、無未完成訂單。新 `GET /api/v1/trading-reset` 返回 `idle`；未觸發清理、真實平倉或清庫。其他未提交的額度校驗與盤口置灰改動仍保留在工作區。

2026-09-22 清理失敗修復 v0.1.94 發佈準備：發佈僅包含獨立規則查詢、空錢包規則準備跳過與 Gate 條件單分頁修正。以用戶清理後的當前數據卷生成新加密備份，三份 SQLite 在線快照檢查及歸檔解密校驗通過。發佈前清理狀態爲 `failed`，8 張策略全部停用；保留失敗記錄與交易狀態，升級不自動重試賣出。沿用單副本 `stop-first`、Cargo 單 job 及現有緩存。

2026-09-22 11:13（北京時間）清理失敗修復 v0.1.94 上線覈驗完成：提交 `afcacffbbc8b936d11c09c0c2ef12fb49fe986fc`，獨立發佈副本通過 1007 項 Rust 測試（23 項既有忽略）、格式、嚴格 Clippy、執行合同和前端構建。遠端 release 鏡像構建成功，複用 5 個 BuildKit 緩存步驟和既有 Cargo 依賴。Dokploy 任務停在構建完成後，遠端已無構建進程而服務仍爲舊版；當前自建版本的 `application.cancelDeployment` 返回僅雲版本可用，`application.killBuild` 未解除該隊列項。通過平臺 `application.reload` 成功應用已構建鏡像，應用狀態 `done`，單副本 `stop-first` 更新完成。線上 JS/CSS SHA-256 與本次驗證產物逐個一致，健康狀態 `ok`、6 個賬戶運行、11 個執行產品就緒，啓動 panic/ERROR 及重啓數爲零。8 張策略與 8 條執行設置和發佈前備份無任何字段變化，全部停用；清理回執與升級前完全一致，仍爲 `failed`，賬戶鏡像無非零倉位或未完成訂單。本次未觸發清理、平倉或清庫。待確認：原 Dokploy 隊列項 342 仍爲 active，自動部署記錄未結束，平臺隊列問題與已完成的應用版本切換分開記錄。

2026-09-22 Gate 清理分頁 v0.1.95 發佈準備：生產賬戶只讀 GET 明確復現普通未完成訂單 limit=1000 被拒絕，100 成功；條件單 100 成功。修復分頁參數併爲查詢錯誤補充失敗路徑。平臺舊部署隊列仍掛起，本次在現有遠端 checkout 使用相同 Dockerfile、鏡像名和 BuildKit 緩存構建，並通過平臺 `application.reload` 切換已驗證鏡像；保留單副本 `stop-first` 與 Rust 單 job，不改變賬戶配置或自動觸發清理。

2026-09-22 清理網絡退避 v0.1.96 發佈準備：只提取清理查詢重試、錯誤分類及 Bitget 模式查詢分類修復，保持普通 Tick/補倉下單合同。獨立副本通過 1019 項 Rust 測試（23 項既有忽略）、格式、嚴格 Clippy、執行合同與前端構建；全數據卷加密備份的三份 SQLite 檢查及解密摘要校驗通過。發佈前只讀確認 v0.1.95 的 13 個產品清理回執全部成功、8 張策略停用。本次通過既有遠端 Docker 緩存構建並使用平臺 reload 更新服務，隨後覈驗資源摘要、健康及配置保留；不再次觸發清倉。

2026-09-23 `v0.3.0.1` 發佈準備：合併前的 `main` 提交 `2a21aef` 已保存爲帶註釋的遠端回滾標籤。生產完整數據卷已生成獨立加密備份，三份 SQLite 在線快照通過 `quick_check`，解密後的歸檔 SHA-256 一致。發佈前賬戶鏡像顯示六個賬戶運行、十一個執行產品就緒，十張策略中一張運行、九張停用，兩條既有非零倉位、無未完成訂單。保留配置與倉位，繼續使用單副本 `stop-first`、Rust 單 job 和既有構建緩存；舊 Dokploy 部署記錄仍掛起時沿用已驗證的遠端構建與平臺 `application.reload` 切換流程。回滾代碼使用該標籤；需要恢復舊控制數據時，停止引擎後從對應發佈前備份恢復，避免將舊數據覆蓋到運行中的新版本。 合併後的執行合同、格式、1155 項 Rust 測試（23 項既有忽略）、workspace/all-targets 嚴格 Clippy、前端構建、37 項完整隔離 UI 流程及 FR 專項通過。運行中的舊鏡像另保留同名回滾標籤，代碼標籤和數據卷備份分別覆蓋代碼與狀態回退。

2026-09-23 `v0.3.0.3` 發佈準備：包含手動清倉獨立命令、剩餘腿分賬保護、原生資金拒絕分類與卡片錯誤展示、後臺可用保證金額度，以及盤口灰態和移除內部運行欄。1180 項 Rust 測試通過（23 項既有忽略）、嚴格 Clippy、執行合同、前端構建、完整隔離瀏覽器流程及卡片控制專項通過。發佈前完整數據卷已加密備份，三份 SQLite 檢查和解密摘要驗證通過；保存配置對比基線。SQLite 僅把組合唯一索引改爲限制 Running 卡片，普通配置寫入仍檢查活動衝突，顯式清倉不受該限制。繼續用原 Dockerfile、單 job 和緩存構建，經平臺 reload 按單副本 stop-first 切換。未以真實下單驗收，也不額外調用線上平倉接口。

## 端口邊界


默認配置：

```yaml
ports:
  - "127.0.0.1:8787:8787"
```

不要將其改爲局域網或公網綁定。Cloudflare Tunnel 在同一宿主機時保持：

```yaml
ports:
  - "127.0.0.1:8787:8787"
```

界面語言：全新部署第一次打開控制檯時選擇中文或 English，選擇保存在數據卷的 `control/ui-preferences.json`，之後 Dokploy 自動更新、重建鏡像都會沿用；也可以在部署時設置 `ARBITERN_LANGUAGE=en` 跳過選擇。已有賬戶的舊部署升級後默認保持中文，可在「設置 → 導出與關於」切換。

容器內部仍使用 `ARBITERN_CONTROL_HOST=0.0.0.0`，但 Docker 只發布到宿主機 loopback。`ARBITERN_AUTH_REQUIRED=true` 允許使用應用內可選 TOTP：未綁定時不增加應用登錄，綁定後才啓用 Session/CSRF Gate。該開關不驗證 Cloudflare 身份；外部 HTTPS、Access Policy 和 JWT 校驗都由 Cloudflare 入口承擔。

## 停止和升級

Dokploy/Swarm 的交易引擎保持單副本，滾動更新使用 `updateConfigSwarm.Order=stop-first`：先停止舊實例再啓動新實例，切換期間允許短暫中斷。組合鎖與未決 Intent 只存在單個進程內，不能使用會讓兩個實例同時連接同一組交易賬戶的 `start-first`。這項設置不改變策略啓停或預算，也不代替重啓前的倉位/未決訂單檢查。

正常停止：

```bash
docker compose stop
```

升級時先備份數據卷，再構建新鏡像並重新創建容器：

```bash
docker compose stop
docker compose build
docker compose up -d
```

不要使用 `docker compose down -v`，它會刪除 `arbitern-data` 數據卷，可能同時刪除加密賬戶、賬本和認證狀態。重啓或升級前應檢查交易所未完成訂單和真實倉位；未知訂單狀態不能通過盲目重試解決。

2026-09-22 v0.1.100 發佈準備：本包修復清理訂單 ID、明確參數拒絕及永久查詢錯誤，並按用戶確認刪除顯式重置對本地歷史未決 Intent 的恢復。每次重置以交易所當前掛單、倉位和餘額完成清理，全產品成功後統一清空包括舊非法 ID 在內的交易狀態，保留配置。獨立發佈副本通過 1026 項 Rust 測試（23 項既有忽略）、格式、workspace/all-targets 嚴格 Clippy、執行合同及前端構建。生產完整數據卷已生成加密備份，三份 SQLite 的 quick_check 和解密歸檔校驗通過。發佈前舊版重置爲 failed，13 個產品回執保留；正常下單者和賬戶運行時已因清理退出。沿用單副本 stop-first、Cargo 單 job 與現有構建緩存。


2026-09-23 22:01（北京時間）人工清倉與重啓歸屬修復 v0.3.0.3 部署完成：運行提交 `18ff5e68a94103695b4a3ce800426f07cbfdf735`，單副本 `stop-first` 更新完成。完整 1186 項測試通過、23 項既有忽略，嚴格 Clippy、執行合同、格式和前端構建通過。發佈前全卷加密備份、三份 SQLite `quick_check` 及解密哈希校驗通過；Rust 單 job、BuildKit/Cargo 緩存保留，最終補丁僅重編譯應用層。線上 JS/CSS 哈希與本地 v0.3.0.3 產物一致，健康 `ok`，6 賬戶運行、11 產品就緒，重啓計數和啓動 ERROR/panic 爲零；10 張策略及其執行設置、賬戶配置均保持不變。

本次實網驗證沒有隻依據卡片顯示判斷清倉：v0.3.0.2 首次發佈暴露啓動回放錯誤使用本地配置行 ID，導致已持久化歸屬未恢復；v0.3.0.3 改爲交易所賬戶 ID，並覆蓋 Gate CrossEx Venue。升級後 SKHYNIX 0.01 的只減倉訂單完整成交，SKHYNIX/SKHY 兩腿歸屬倉位及權威賬戶數量均爲零。舊未決開倉單保持原身份繼續撤查，未來遲到成交仍由該卡清倉器處理；賬戶鏡像中的樂觀 Intent 數量不是權威持倉，不據此宣稱存在真實殘倉。其他卡片與未分配賬戶倉位不自動認領或清理。


2026-09-23 23:11（北京時間）v0.3.0.4 清倉完成/reset 部署：運行提交 `b35dfff16cfa08fc2c84f5064dc00b2ee5041e45`，鏡像 `sha256:91a0dc275a3594099dc641f775b6014b868ef600533e5ffe0d7b901978073483`。1187 項測試通過、23 項既有忽略，嚴格 Clippy、格式、執行合同及前端構建通過；覆蓋 REST 失敗、舊 pending 退役、持久化順序、重啓及遲到回報不重啓舊輪次。發佈前全卷加密備份、SQLite 檢查及解密驗證成功；保留緩存、Rust 單 job 構建，通過平臺 reload 單副本 stop-first 切換。

發佈前已通過正式 close 接口讓 SKHYNIX/SKHY 保持只減倉，新版接管後完成自動停用：卡片數量與權威賬戶數量均 0/0、pending=0、diagnostic=null、stopped/singleLeg=false。數據庫確認兩條 retire_orders=true 的 reset 事實及 Disabled 已持久保存。10 張卡片及全部執行配置保留，兩張原有空倉人工全平卡片由 ReduceOnly 完成到 Disabled；賬戶配置摘要不變。健康 ok，6 賬戶運行、11 產品就緒，無啓動 ERROR/panic 或容器重啓；線上 JS/CSS 與本地 v0.3.0.4 構建哈希一致。歷史訂單/成交事實保留；沒有重新啓用這張卡片來測試實盤開倉，重啓和新輪次行爲由離線迴歸驗證。


2026-09-24 00:05（北京時間）v0.3.0.5 FR 階梯及默認百分比恢復部署完成：提交 `36ae93c436f1e5e8a7583dba8a259ec1f7aa835f`，鏡像 `sha256:0dd9287109a8fce76a6775b82ba505e83ed9389040cf9991571b3c2d4440d590`。純前端修改，Rust 構建層全部 CACHED；前端構建、比值換算、FR/複製/普通階梯隔離流程及 11 項批次合同測試通過。發佈前全卷加密備份、SQLite 檢查、解密驗證通過；單副本 stop-first 更新後服務健康，6 賬戶運行、11 產品就緒，無啓動 ERROR/panic，容器重啓計數 0。線上 JS/CSS 哈希與已測試產物一致，10 張策略及執行設置、賬戶配置均保持不變。SKHYNIX/SKHY 重啓後停用、倉位及 pending 均 0，舊狀態未復活。表單寫入只在模擬 API 驗證，未創建實盤策略或測試下單。


2026-09-24 12:50:41（北京時間）v0.3.0.8 階梯保留額髮布完成：運行提交 `5f920cc065fbfac08cf2a34ea6d536b84274edbb`，鏡像 `sha256:b0f7393f884d448410906d67667728deb104a3a1799b25087031ef55e3976a16`。生產鏡像構建 422.7 秒，僅重編譯 Engine 與應用，第三方及未變化 Adapter 依賴複用 Cargo 緩存，Rust 單 job 保持不變；前端生產構建通過。原有 workspace 1190 項及新增 3 項迴歸、格式、嚴格 Clippy 和執行合同通過。發佈前全卷加密備份、三份 SQLite quick_check 和解密哈希覈驗通過；通過平臺 reload 單副本 stop-first 切換，更新 completed、容器重啓計數 0、無啓動 ERROR/panic。源站前端 v0.3.0.8、鏡像提交標籤和健康接口均已覈驗；6 賬戶/11 產品就緒，策略及執行設置、賬戶摘要與切換前最新快照一致。LSK 繼續運行且無 pending，歷史利潤及資金費修訂保持一致。未通過真實下單做驗收，階梯數量以離線合同與 LSK 產品規則復現驗證。

2026-09-24 17:49:17（北京時間）v0.3.0.9 階梯數量修復已發佈：提交 `2c074399c0a719313de4e2418eba16f229795425`，鏡像 `sha256:83c49f3dca8a9f38180b2c1a2846aa15f6de2537f0ebfa499e29320b085b4f32`。完整鏡像構建 470.9 秒，Rust 單 job，僅重編譯 Engine/應用，未變化依賴複用緩存。發佈前加密全卷備份、三份 SQLite quick_check 及解密哈希驗證通過；平臺 reload 單副本 stop-first 切換。源站版本和鏡像提交一致，6 賬戶/11 產品就緒、重啓 0，策略與執行設置及賬戶摘要保持切換前快照；歷史資金費修訂及指定輪次淨收益覈驗通過。Workspace 1201 項通過、23 項既有忽略；嚴格 Clippy、格式、執行合同及 LSK 模擬閉環通過。未主動發送真實驗收訂單。

2026-09-24 18:07:29（北京時間）v0.3.0.10 卡片顯示與直接啓停已發佈：運行提交 `71bf68133b115c18d45199c5be7424039a4a9bc1`，鏡像 `sha256:37932de430e403e72ee7dccae559278676f341038e876acab2767a106544a52c`。前端生產構建、風險格式檢查及隔離瀏覽器開關成功/延遲/失敗/重試迴歸通過；遠端整鏡像構建 61.2 秒，Rust 編譯層 `CACHED`、無 Cargo 編譯執行。沿用本次 v0.3.0.9 已驗證的加密全卷備份，切換前另存最新配置快照。平臺單副本 stop-first 切換完成，源站版本及鏡像提交一致，6 賬戶/11 產品就緒，啓動 ERROR/panic 與重啓計數均爲 0；賬戶摘要、策略與執行配置保持快照，歷史資金費修訂及指定輪次淨收益覈驗通過。未點擊線上啓停開關或發送驗收訂單。

## 2026-09-28 FR 階梯單位前端修復

發佈版本 v0.3.0+13，源代碼在 `codex/fr-ladder-units`，基於生產提交 `27d08a2`。保留已部署 LogPanel 的 1 天文案。發佈鏡像 `arbitern-bot-xfjgqq:fr-ladder-units-20260928` 以既有 `log-retention-1d-ui-20260928` 鏡像增加靜態資源層，未編譯或替換 Rust，未修改倉庫 Dockerfile；臨時發佈上下文通過 BuildKit check 和構建。引擎 SHA-256 前後均爲 `b110e70e6b2953569b04ea7e7695587072ee4cc4878a10ed8114abfe7d5b3ec9`。

Swarm 沿原配置單副本 stop-first 更新完成；服務健康，6 個賬戶、11 個執行產品就緒。發佈前後從控制 API 抽取全部 11 張策略的靜態 Hedging 配置和 execution 設置逐項一致，CL-PAXG 的歷史原始閾值未重算。入口 HTML 及主 JS `index-CR2DGwTc.js` 與本地構建 SHA-256 一致。原鏡像保留供回退；未清理構建緩存。後續從源碼重建須包含此分支及日誌保留修復，不能只按舊生產提交重新部署。

## 2026-10-08 幣對身份與格式前端修復

21:16（北京時間）發佈 v0.3.0+14，UI 提交 `49a645d07a880290328848c4310a0dcf35c7e369`，分支 `codex/fix-strategy-pair-identity`。最終鏡像 `arbitern-bot-xfjgqq:pair-identity-v0.3.0.14-20261008-r2`，鏡像 ID `sha256:10925450e5c0f35ea1fd454377f4154df08e85a0cf48ad19e60a376d84ac446a`。以當前生產 v0.3.0+13 鏡像增加靜態資源層，保留已部署的 1 天日誌保留修復；引擎 SHA-256 仍爲 `b110e70e6b2953569b04ea7e7695587072ee4cc4878a10ed8114abfe7d5b3ec9`。臨時發佈上下文通過 BuildKit check、構建及重複構建緩存覈驗，沒有執行 Rust 編譯或清理緩存，也未修改倉庫 Dockerfile。

首次切換的靜態資源目錄繼承本地 `0700` 權限，HTML 可讀但 JS/CSS 與音頻返回 404。發佈層改用 `COPY --chmod=0755 dist/ /app/web/control-ui/dist/`，先以鏡像默認運行用戶校驗全部 12 個文件的讀取及 SHA-256，再重新切換。最終源站 HTML、全部 JS/CSS、音頻、圖標、manifest 和 service worker 均返回 HTTP 200，哈希與已驗證的本地產物完全一致，主 JS 版本爲 `0.3.0+14`。後續傳輸本地構建產物必須顯式保證目錄可遍歷，並在切換前使用實際運行用戶檢查可讀性。

發佈前完整數據卷加密備份通過三份 SQLite `quick_check` 及解密歸檔哈希驗證。沿 Swarm 原有單副本 stop-first 設置更新，覈對舊容器退出早於新容器啓動；舊生產鏡像保留供回退。發佈前後所有 11 張策略的靜態 Hedging 配置、名稱、execution 設置、全局風控、幣名映射、賬戶配置和控制 JSON 文件摘要逐項一致，仍爲 2 張運行、9 張停用；環境與除鏡像外的服務配置摘要不變。切換前後 pending 和未完成訂單均爲零，賬戶非零倉位條數均爲 3，沒有發送人工驗收訂單。

21:18 驗收時健康 ok，6 個賬戶運行、11 個執行產品就緒，容器重啓、實際 ERROR 級別日誌及 panic 均爲零。觀察到一條 Binance USDM 公共 WS connection reset WARN，健康仍爲 ready；行情評估間歇報告 BBO 過期，發佈前也觀察到同類狀態，保留原時效門禁。頁面交互由隔離瀏覽器專項驗證，線上驗收檢查源站資源及只讀 API。後續源碼整包重建須同時納入本分支與已部署的日誌保留修復。

## 2026-10-09 移除自定義策略名稱

11:12（北京時間）發佈 v0.3.0+15，UI 提交 `9d8532c3bc818adc6eceb25bf448b50cabd6a3cb`，分支 `codex/remove-strategy-custom-names`。鏡像 `arbitern-bot-xfjgqq:no-custom-names-v0.3.0.15-20261009`，鏡像 ID `sha256:af928a9666de6b5352a030108d12c8827d1fc7157aef9bfe9940a4a8cb4c50fa`。基於當前 v0.3.0+14-r2 生產鏡像疊加前端資源，保留引擎及 1 天日誌保留修復；引擎 SHA-256 仍爲 `b110e70e6b2953569b04ea7e7695587072ee4cc4878a10ed8114abfe7d5b3ec9`。臨時發佈上下文通過 BuildKit check、構建及重複構建緩存覈驗，以默認運行用戶讀取並覈對全部 12 個靜態文件；未執行 Rust 編譯或清理緩存，倉庫 Dockerfile 未修改。

本次只移除卡片、詳情和輪次記錄的自定義名稱展示及表單入口，新建、編輯和複製按最終原生兩腿自動命名。幣對、複製/負價差、幣名映射、FR、普通階梯及啓停瀏覽器專項和前端生產構建通過；請求均由隔離模擬 API 接收，沒有發送人工驗收訂單。本輪未執行完整 UI/workspace 測試。

發佈前完整數據卷加密備份通過三份 SQLite `quick_check` 和解密歸檔哈希校驗。切換沿原有單副本 stop-first 配置，舊容器退出早於新容器啓動；原生產鏡像保留供回退。發佈前後全部 11 張策略的靜態 Hedging 配置、兼容名稱字段、execution 設置、全局風控、幣名映射、賬戶配置及控制 JSON 摘要逐項一致，仍爲 2 張運行、9 張停用；環境和除鏡像外的服務配置摘要不變。倍率、原始閾值和交易腿未遷移。pending 與未完成訂單均爲零，非零賬戶倉位條數均爲 3。

源站 12 個靜態文件均返回 HTTP 200，SHA-256 與本地測試產物一致，主 JS 版本爲 `0.3.0+15`。健康 ok，6 個賬戶運行、11 個執行產品就緒，重啓及啓動 ERROR/panic 均爲零。行情評估仍受缺失或過期 BBO 阻塞，保留既有時效門禁。線上驗收僅使用源站靜態資源和只讀 API；後續源碼整包重建須同時納入本分支與已部署的日誌保留修復。

## 2026-10-10 移除獨立顯示倍率

已驗證待發布版本 v0.3.0+16，代碼提交 `d99dcc000c06543e3fba32c37c6fabf9b3f2b17c`，分支 `codex/remove-ratio-display-multiplier`。移除前端倍率選項及其輸入、卡片、詳情和階梯換算，後臺價格提醒直接消費原始 A/B 比值與原始迴歸基準；歷史兼容字段不再生效，保存倍率固定爲 1。全部原始開清、階梯、報警和止損閾值保留。此次需要同時構建 Rust 引擎，源碼包含已在線的 1 天日誌保留修復；不修改倉庫 Dockerfile、不清理緩存，繼續使用單任務 release 構建和單副本 stop-first 發佈。

本地完整 `scripts/check.sh` 通過：1209 項測試通過、23 項既有忽略，執行合同、格式、嚴格 Clippy 均通過。前端生產構建及比值解析通過；FR、幣對身份、複製/負價差、普通階梯、啓停及卡片控件隔離瀏覽器專項通過。卡片控件測試共用穩定卡片 ID 定位，時間夾具固定在月中中午，避免跨午夜改變利潤統計斷言。未運行完整 UI 流程或發送實盤驗收訂單。

本地使用倉庫 Dockerfile 完成首次完整鏡像構建，未清理緩存。默認運行用戶可讀取全部 12 個靜態文件，哈希與已測試的本地產物逐一相同；導出的鏡像歸檔配置哈希與候選鏡像 ID 一致。重複構建 17 個步驟命中緩存，Rust 編譯層爲 `CACHED`、沒有再次執行編譯。BuildKit check 對既有布爾開關 `ARBITERN_AUTH_REQUIRED=true` 的祕密變量誤報與前述記錄相同；僅驗證命令跳過該規則後通過，Dockerfile 未禁用檢查。

候選鏡像 `arbitern-bot-xfjgqq:no-ratio-multiplier-v0.3.0.16-20261010`，鏡像 ID `sha256:4d284d65c871bb372e0be06a362e8d229b9fc2fcc26ce48430b3416dcf2961c5`，引擎 SHA-256 `3e38f8b5ca3b49800d521c6bbdc97d5ebcb7856676a6875c56d32c8719a6c318`。本地歸檔 `/tmp/arbitern-release-v16-tools/image.tar.gz` 爲 49,479,808 字節，SHA-256 `45cff9cc58f6c02b156b2ce9002ee8ed9d41c29621c56192a37acace4989648f`。構建結果與文件清單位於同目錄 `build-result.json`、`manifest.json`。

上線受阻：部署節點 SSH 反覆在握手前關閉連接，Dokploy `server.validate` 也返回 400；曾短暫恢復並啓動新備份，隨後再次無法認證。平臺本機 Docker 中沒有該交易服務，不能用本機接口代替部署節點。新備份運行目錄爲 `/tmp/arbitern-no-ratio-multiplier-v16-20261010`，通過 SQLite 只讀固定快照、完整性檢查、加密及解密校驗流程執行；歸檔後移除臨時明文快照，避免與後續構建爭用磁盤。最終 `backup-result.json` 尚未能讀取，備份結果屬於待覈驗。沒有上傳候選鏡像、請求服務切換或修改策略/賬戶/環境配置。

短暫恢復時的發佈前快照：原 v0.3.0+15 鏡像仍在運行，2 張卡片均停用、未決卡片及未終態訂單爲 0；6 個賬戶中 5 個運行、1 個等待，9 個執行產品就緒，`account_sync_ready=false`、`trading_ready=false`。這是發佈前已存在的狀態，未確認等待原因，不能寫成全部賬戶已就緒。

恢復後先讀取並覈驗新備份結果，再上傳鏡像歸檔、覈對哈希並加載。切換前重新讀取當前配置和訂單狀態，不沿用本次舊快照覆蓋用戶修改；單副本 stop-first 更新後覈對配置/環境未變、12 個靜態文件與候選清單一致，以及賬戶就緒情況沒有比切換前退步。完成實際切換和驗證後再把該版本標記爲已上線。

## 2026-10-12 賬戶綁定與空幣對快照修復

發佈副本基於 dev/main 共同的 `2d9d616`，只移入賬戶保存、身份驗證狀態及 OKX/Kraken 現金產品快照修復；版本爲 `v0.3.0.17`。綁定驗證失敗也加密保存爲未驗證記錄，前端使用本地資源 ID 查看診斷、重試或刪除，首次成功後換爲交易所身份。空受管幣對的 OKX Spot/Cross Margin、Kraken Spot REST 快照使用產品上下文聲明餘額覆蓋；衍生品仍保留原有元數據前置條件。

兩環境分別跟蹤 dev、main，使用現有 Dokploy GitHub Provider、Dockerfile、數據卷與單副本 stop-first 更新。發佈前 1218 項 workspace 測試通過（23 項既有忽略），嚴格 Clippy、格式、執行合同、前端構建和賬戶 UI 專項通過；完整 UI 流程有既有開倉金額文案斷言漂移，見[測試指南](./testing.md)。實際部署狀態和賬戶恢復情況以本次 Dokploy 記錄及發佈後健康檢查爲準。


## 工作臺插件面板

控制台在啟動時讀同源固定路徑 `/plugins/registry.json`。預設靜態檔為空陣列。部署可由反向代理提供該路徑，或將唯讀清單掛到 UI 靜態目錄的 `plugins/registry.json`。每筆使用 `{id, version, entry, title, capabilities}`，`version` 為版本字串，`entry` 為獨立主機上的絕對 HTTP(S) 網址。正式部署使用 HTTPS 和專用面板主機，控制台與面板主機之間不得共用 Cookie。面板入口應直接提供該版本的文件。移除清單項目後，工作臺下次載入會隱藏分頁。已配置面板無法建立通道時顯示暫不可用。

`web/control-ui/mock/plugins/panel.html` 是給本地驗證使用的面板，可由獨立主機提供。協議 v1 由宿主在 iframe 載入後發送 `{type:"arbitern:probe", protocol:1}`。面板向發送者回覆 `{type:"arbitern:hello", nonce}`，其中 nonce 讀自 URL fragment 的 `arbitern`。宿主驗證來源 window、沙箱 opaque origin 和 nonce 後轉交唯一的 Port，連接訊息包含 `{type:"arbitern:connect", protocol:1, id, version}`。面板在 Port 回覆 `{type:"ack", protocol:1}` 後發送 `{type:"request", id, op, args}`，響應為 `{id, ok, result}` 或 `{id, ok, error}`。面板卸載前可發送 `{type:"bye"}` 並關閉 Port。

| 能力 | 參數及結果 |
|---|---|
| `opportunities.read` | 讀取現有機會源投影，未配置時回傳 `null` |
| `storage.get` | `{key}`，回傳字串或 `null` |
| `storage.set` | `{key,value}`，值為字串。每個插件 ID 的序列化資料共限 16 KiB |
| `watch.add` | `{long,short}`，值為不同的 `venue:market_type:instrument`。宿主查目錄、展示方向並等待確認，成功回傳 `{opportunity_id}` |

### 機會插件預裝

Compose 預裝 `arbitern-opportunities:0.1.0`，獨立構建 React 面板及 Node 服務。預設在本機以 `http://127.0.0.1:8787` 打開工作臺，Compose 掛載的清單指向 `http://localhost:8788/`。跨主機部署時，以 `ARBITERN_PLUGIN_REGISTRY_FILE` 提供清單，將入口改爲瀏覽器可達的專用 HTTPS 主機，並把該主機代理至機會服務。版本須與插件面板一致。Core 的單 Dockerfile 部署繼續使用空清單，平台可選配同一鑑權及清單。

首次部署生成 32 字節隨機值的無填充 Base64URL，加 `arbitern_` 前綴並存成單行。下列命令寫入 Compose 預設文件，終端不顯示祕密。兩個容器皆以 UID 10001 讀取該文件。以其他檔案注入時，設置 `ARBITERN_DEPLOYMENT_BEARER_SOURCE`。

```sh
(umask 077; set -C; printf 'arbitern_%s\n' "$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=')" > opportunities.key)
sudo chown 10001:10001 opportunities.key
docker compose up --build -d
```

面板 iframe 以無憑據 fetch 讀取同一插件服務的公開榜單及詳情，對工作臺只使用 MessagePort 的儲存和加入自選操作。插件後端持有唯一的部署 Bearer，經 Core v1 目錄與規格覈對候選。外部比較價按 USDT／標的排名，資金費差按兩腿各自除以週期再折算 8 小時。詳情單獨顯示 Core 原生報價及資金費，缺少新鮮盤口時只爲所選兩腿中缺失的品種取得最長 1.8 秒的租約。上游價差榜失敗回傳 502，資金費榜失敗時仍顯示價差榜及其可用費率。

`arb-supervisor` 監督 Node 服務，探測本機 `/healthz`，在子進程退出或失去響應時按有界指數退避重啓。探測反映進程活性。Compose 管理容器本身。插件獨立卷掛載在 `/var/lib/arbitern-plugins/opportunities`，factory reset 只清理 Core 控制目錄。工作臺端置頂保存在插件專屬瀏覽器儲存。

機會插件和 Core 由 `ARBITERN_OPPORTUNITIES_SOURCE_URL` 取得外部雙榜端點。使用部署平臺環境變量注入不含憑據的 HTTP(S) URL，Compose 會將同一變量傳給兩個服務。

更新或回滾時，切換插件鏡像 tag 和相應清單版本，重建插件服務並保留卷。停用時移除清單項目及 Compose 插件服務。撤銷時移除部署祕密注入並重新建立 Core 容器，舊 Bearer 立即無法再建立連線。P2f 負責切換舊機會入口及清理原機會源。


### 具名部署身份

需要額外只讀身份時，把 JSON 清單以唯讀方式掛入 Core，並將 `ARBITERN_DEPLOYMENT_IDENTITIES_FILE` 設爲清單路徑。每項須明列 `name`、`secretFile`、`scopes` 和 `grants`。

```json
[
  {
    "name": "notifications",
    "secretFile": "/run/secrets/notifications_bearer",
    "scopes": ["read:events", "read:cards"],
    "grants": {
      "cardIds": ["example-card"],
      "symbolKeys": ["binance:spot:BTCUSDT"]
    }
  },
  {
    "name": "history",
    "secretFile": "/run/secrets/history_bearer",
    "scopes": ["read:catalog"],
    "grants": {}
  }
]
```

名稱使用小寫 ASCII 字母、數字、連字符及下劃線，`opportunities` 保留給原有入口。相對 `secretFile` 從清單所在目錄解析。每個身份使用獨立文件及隨機值，格式與機會插件相同。Core 讀取全部部署文件，每個插件只需掛載自己的 bearer。空的授權清單不授予任何卡片或品種事件。公開目錄和行情仍按 v1 的 `read:catalog` 及 `read:markets` 授權。部署身份只接受只讀 scope，卡片命令仍由控制台簽發的令牌授權。

未設清單環境變量時，Core 可以在沒有任何部署祕密文件的情況下啓動。既有 Compose 機會插件繼續使用 `ARBITERN_DEPLOYMENT_BEARER_FILE`。顯式配置的清單或其中的祕密文件若缺失、無效，或身份名稱／bearer 重複，Core 啓動失敗。更新授權、輪換或撤銷後重啓 Core，並在輪換時同步更新對應插件的文件。

### 通知插件（P4b，可選）

通知服務不在基礎 `docker-compose.yml` 中；它由 `docker-compose.notifications.yml` 額外啓用，因此 Core-only 和機會插件部署不受影響。覆蓋文件會把 Core 的面板清單換成 `plugins/notifications/registry.json`（其中同時保留機會與通知項），並把同一份具名身份清單以唯讀方式掛入 Core 和通知容器。

先準備通知身份的 bearer 和操作員祕密文件。文件內容不寫入倉庫；bearer 使用與其他部署身份相同的 `arbitern_` 加無填充 Base64URL 格式，操作員文件由通知服務讀取且不會放入面板或狀態響應：

```sh
(umask 077; set -C; printf 'arbitern_%s\n' "$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=')" > notifications.key)
(umask 077; set -C; openssl rand -hex 32 > notifications.operator.key)
sudo chown 10001:10001 notifications.key notifications.operator.key
docker compose -f docker-compose.yml -f docker-compose.notifications.yml config
docker compose -f docker-compose.yml -f docker-compose.notifications.yml build notifications
docker compose -f docker-compose.yml -f docker-compose.notifications.yml up -d arbitern notifications
```

默認清單中的 `notifications` 身份使用 `read:events`、`read:cards`，並帶有僅供啓動驗證的 `example-card` grants；部署前必須按實際卡片 ID 和完整品種鍵編輯 `plugins/notifications/deployment-identities.json`，再重啓 Core 和通知服務。可用 `ARBITERN_DEPLOYMENT_IDENTITIES_SOURCE` 指向不在倉庫內的同格式清單；可用 `NOTIFICATIONS_BEARER_SOURCE` 和 `NOTIFICATIONS_OPERATOR_SECRET_SOURCE` 指向相應文件。兩個服務均以 UID 10001 讀取祕密，更新權限或輪換 bearer 後必須同步重啓。

清單中的每個 `secretFile` 都必須在兩個容器內可讀。默認單身份使用 Compose secret `/run/secrets/notifications_bearer`；每條連線最多 64 個主體，每個 bearer 最多兩條連線。增加 `notifications-*` 分片時，把分片 bearer 放在宿主機受限目錄，令每項改用該目錄在容器內的絕對路徑，並在兩個服務各增加同一個唯讀目錄掛載。例如：

```yaml
services:
  arbitern:
    volumes:
      - type: bind
        source: ${NOTIFICATIONS_SECRET_DIR}
        target: /run/notifications-secrets
        read_only: true
        bind:
          create_host_path: false
  notifications:
    volumes:
      - type: bind
        source: ${NOTIFICATIONS_SECRET_DIR}
        target: /run/notifications-secrets
        read_only: true
        bind:
          create_host_path: false
```

分片清單可將 `secretFile` 寫成 `/run/notifications-secrets/notifications-2.key` 等絕對路徑；不要把該目錄、bearer 或含實際 grants 的私有清單提交到倉庫。這個掛載只在確實使用分片時加入，默認 Compose 仍使用單個 Compose secret。

通知容器使用 `arb-supervisor` 作為入口，監督 `/healthz` 並在 worker 退出或失去響應時按有界退避重啓。supervisor 默認仍以 Node 啓動機會服務；通知鏡像通過 `ARB_SUPERVISOR_EXECUTABLE` 和 JSON 字符串 `ARB_SUPERVISOR_ARGS` 選擇 Rust worker，兩者均不改變機會插件的既有測試路徑。其固定版本鏡像、`notifications-data` 命名卷和插件面板可單獨升級或回滾；基礎 Core 與機會服務不需要改動。面板預設入口為 `http://localhost:8789/`，只以無憑據請求同源 `/status`，響應只展示 `mode` 和每個串流的 `subjects`、`state`、`gaps`。由於工作臺 iframe 使用 opaque origin，`/status` 返回 `Access-Control-Allow-Origin: null`；面板以腳本自身 URL 明確解析 `/status`，不保存 bearer、操作員祕密或渠道內容。

通知鏡像使用 BuildKit，Rust 階段以單一 Cargo job 構建，透過固定 cache mount 複用依賴與編譯產物。靜態面板只在最終階段複製。重複構建可檢查 Rust 產物層命中緩存。

未設 `NOTIFICATIONS_TEST_DESTINATIONS_FILE` 時，服務採用 `log-only` 模式，不向外部渠道投遞；僅在該環境變量指向包含通知配置數組的受限文件時才啓用測試目的地。該文件使用通知服務的 `NotificationConfig` JSON 形狀，不能把祕密直接放入 Compose、清單、面板或日誌。跨主機部署時，將合併清單通過 `ARBITERN_PLUGIN_REGISTRY_FILE` 指向瀏覽器可達的 HTTPS 面板地址，並由外部反向代理保護服務入口。

測試目的地文件也必須從容器內的唯讀路徑讀取。可在本地額外的 Compose 覆蓋中加入以下服務片段（源文件放在倉庫外），再把環境變量設爲容器路徑：

```yaml
services:
  notifications:
    volumes:
      - type: bind
        source: ${NOTIFICATIONS_TEST_DESTINATIONS_SOURCE}
        target: /app/config/test-destinations.json
        read_only: true
        bind:
          create_host_path: false
    environment:
      NOTIFICATIONS_TEST_DESTINATIONS_FILE: /app/config/test-destinations.json
```

未載入這個額外覆蓋時不要設置 `NOTIFICATIONS_TEST_DESTINATIONS_FILE`；Compose 基礎通知覆蓋會保持該變量未設，服務因此維持 `log-only`。

渠道 CRUD 和測試接口與無憑據的 `/status` 分開，所有 `/channels` 路由都要求 `Authorization: Bearer <operator-secret>`：

| 方法與路徑 | 請求形狀 | 說明 |
|---|---|---|
| `GET /channels` | — | 返回不含渠道密鑰的已保存渠道 |
| `POST /channels` | `{alias,cooldown,config}` | 新增渠道；成功返回 `201` 和脫敏視圖 |
| `PATCH /channels/{id}` | `{alias,cooldown,disabled}` | 更新別名、冷卻毫秒數或停用狀態 |
| `DELETE /channels/{id}` | — | 刪除已保存渠道 |
| `POST /channels/test` | `{kind:"saved",id}` 或 `{kind:"config",config}` | 投遞一次測試消息 |

`config` 必須使用現有 `NotificationConfig` 的精確 JSON：`channel` 使用 snake_case，變體字段使用 camelCase。操作員接口只接受有效配置，測試目的地還必須命中 `NOTIFICATIONS_TEST_DESTINATIONS_FILE` 的完整配置 allowlist；未配置 allowlist 時只記錄 `log-only` 結果，不會向外部渠道發送。渠道服務禁用 HTTP redirect，避免配置 URL 被轉向未預期的地址。

游標和事件 ID 在插件卷的 `events.sqlite3` 中持久化。外部 HTTP 已完成而游標／ID 事務尚未提交時若進程崩潰，重連可能重複投遞；渠道端故障或回放缺口也可能使事件未投遞。Core 重啓或回放超出窗口時，缺口會持久顯示並嘗試重新讀取已授權卡片的當前狀態；一次性事件（例如已經消失的狀態轉換）可能無法補回，面板應保留 `resync_required` 或 `gaps` 提示直到恢復。

### 公開歷史插件（P4c，可選）

在部署平台為 `history_bearer` 注入獨立祕密。Compose 可用 `HISTORY_BEARER_SOURCE` 指定檔案，默認讀取被 Git 忽略的 `history.key`。預設清單宣告具名 `history` 身份，只授予 `read:catalog`。服務經 Core v1 目錄核對完整品種鍵，再直接透過公開行情適配器讀取。面板與工作臺瀏覽器請求只攜帶公開查詢參數。

```bash
docker compose -f docker-compose.yml -f docker-compose.history.yml config
docker compose -f docker-compose.yml -f docker-compose.history.yml build history
docker compose -f docker-compose.yml -f docker-compose.history.yml up -d arbitern history
```

公開歷史的本地監聽端口為 8790。正式部署將 registry 的 `history` 入口設為和工作臺不同主機名的 HTTPS origin，並把該 origin 路由到插件。通知與歷史同時啟用時，透過共用的 `ARBITERN_PLUGIN_REGISTRY_FILE` 與 `ARBITERN_DEPLOYMENT_IDENTITIES_SOURCE` 提供合併清單，保留機會、通知和歷史項及各自的授權。

`history-settings` 卷只存放可選的 `settings.json`，支持正整數 `max_concurrent_reads`，默認 8。分鐘線快取隨進程重建。確認 `/healthz`、工作臺面板握手及一筆代表性品種查詢。升級或回滾時固定鏡像版本與相符的 registry，保留相容設定後只重建 `history` 服務。移除 registry 的 `history` 項可讓工作臺改讀既有 Core 歷史路由。插件配置存在但服務失聯時，工作臺繼續繪製 Core 價差歷史與實時報價，公開歷史回填暫缺。

插件公開提供 `GET /api/v1/markets/minute-candles`（`interval=1m|5m`）及 `GET /api/v1/markets/rate-history`（`kind=premium|funding`）。兩者以 `symbol=venue:market_type:instrument` 或既有 `market` 和 `pair` 指定品種，`from` 與 `to` 使用 Unix 毫秒。窗口、聚合、欄位與既有控制 API 共用。缺原生歷史回 501，目錄不可用或交易所讀取超時回 503。

### 進階機會插件（P4d，可選）

在公開歷史插件的 Compose 組合上再加入進階機會覆蓋文件。

```bash
docker compose -f docker-compose.yml -f docker-compose.history.yml -f docker-compose.xsec.yml up -d --build
```

為 `xsec_bearer` 注入獨立祕密，可透過 `XSEC_BEARER_SOURCE` 指向檔案。合併後 Core 使用 [進階機會身份清單](../plugins/xsec/deployment-identities.json)，其中 `xsec` 只有 `read:catalog` 與 `read:markets`，`history` 保留原身份。合併其他插件時，用部署端生成的 registry 和身份清單包含所有啟用項目，並加入相應祕密。進階機會預設以 `http://history:8790` 讀公開 K 線；可用 `ARBITERN_HISTORY_ORIGIN` 覆蓋，或在 `xsec-settings` 卷中的 `settings.json` 設定 `historyOrigin`。多個單獨覆蓋文件一起使用時，將 xsec 覆蓋放在最後。

`arbitern-xsec:0.1.0` 由共用 `arb-supervisor` 管理，對外提供 `/healthz` 和沙箱面板。面板入口與 Core 須使用不同主機名，部署時在 [registry](../plugins/xsec/registry.json) 填入瀏覽器可達的獨立地址。Core bearer 只在 Node 服務端使用。詳情只請求所選配對的兩腿，快照缺少新鮮報價時才短租缺失的腿。任何一腿缺新鮮 BBO 時顯示手續費估算。公開歷史不可用時，面板提示 K 線歷史不可用，工作臺仍可操作。

宿主經能力清單授權 `watch.status({pairs})`，每批最多 56 個方向配對，按輸入順序返回 `{watched, baseline}`。`watch.open({long, short})` 只按完整品種鍵開啟已存在的配對。`watch.add` 一律由宿主確認，進階機會可帶窗口起點 `anchorRatio`。`xsec.import({})` 只供進階機會首次複製該瀏覽器的舊組和選中組，此後監控組與偏好存於該插件名下的宿主儲存。主題和語言由工作臺傳入。

驗收時檢查 `/healthz`、面板啟動、舊組匯入、配對 K 線及自選確認。回滾時還原 registry 與具名身份清單，停止 xsec 服務，保留卷及瀏覽器資料以供再次啟用。Core 內建進階機會入口仍可使用。
