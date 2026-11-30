# 測試策略

賬戶綁定失敗保存與空幣對快照（2026-10-12）：`account_store` 迴歸覆蓋未驗證記錄加密落盤/重開、多條未知身份記錄隔離、別名衝突、成功驗證後 AAD/本地 ID 重綁、Hyperliquid 能力與啓用集合分離、真實 UID 衝突保留原記錄及刪除。控制 API DTO 覆蓋八 Venue 錯誤密鑰格式仍可輸入、必填/通用長度限制及未驗證列表資源 ID。OKX Spot/Cross Margin 與 Kraken Spot 迴歸固定空 instrument 請求的產品覆蓋範圍；衍生品保留原先 instrument scope。UI 賬戶專項通過本地 mock 驗證失敗保存、重試和刪除，不接觸真實交易賬戶。最新 dev/main 基線的發佈副本驗證：workspace 1218 項通過、23 項既有忽略，嚴格 Clippy、格式、執行合同與前端構建通過；賬戶 UI 專項通過（2 次保存、1 次重試、1 次刪除）。完整 UI 流程在既有開倉金額文案斷言失敗：腳本仍查找“交易所最低開倉金額”，界面已使用“首批所需倉位限額”，未計爲全量通過。此前隔離 HTTP 煙測在臨時賬戶庫中使用錯誤私鑰，驗證保存、脫敏診斷、無運行時、重試失敗保留、加密落盤、進程重啓恢復及本地 ID 刪除。

賬戶 UI 專項：先構建控制檯，再沿用本地 Playwright 模塊與瀏覽器配置運行 `node scripts/test-ui-workflow.cjs --accounts-only`。全部 HTTP/WS 均由 mock 接收。

測試按 Domain 純函數、Engine 內存狀態、Adapter 協議夾具、Apps 生命週期和控制檯隔離流程分層。測試必須固定真實業務邊界，不能爲了通過舊用例恢復已廢止的 150ms 補倉、舊雙腿 Ready 總 gate、Episode 放行或全局目標配平。

## 執行合同迴歸

```bash
scripts/check-execution-contract.sh
cargo test -p arb-engine-core astro_card --lib
cargo test -p arb-engine-core strategy_positions --lib
cargo test -p arb-engine-core --lib position_convergence
cargo test -p arb-engine-core --test astro_batch_contract
cargo test -p arb-engine --bin arb-engine hedging_runtime::tests
```

合同迴歸至少覆蓋：

- 兩腿 Watch 喚醒、精確組合鎖、Future 返回後的釋放和 Tick 熱路徑無數據庫/日誌/repair handoff；
- SF/SS AB 與 pre-trade、FF/FS、FR/SR 數量數學，以及 Gate/Bitget 產品 pre-trade 和原生訂單字段；
- 每腿 100 個 source-time 樣本、自適應 freshness、啓動 1200ms、異步 NTP 和 2222ms 停止邊界；
- 333ms 原單掃描、4.8 秒查詢年齡和查詢間隔、原 ID 查詢、8 秒 Tick pending 重調、普通 2 次/風險 12 次、雙 pending stopTrade；
- 風險一次恢復時 supersede 卡片舊 pending：舊 ID 仍可查詢，成交仍進入賬本；賬戶 active/update 不清除 stopTrade，進程重啓或內部風險恢復才改變它；
- 卡片 2.5 秒 reset 只更新賬務投影，保留真實訂單/成交/倉位/Episode；窗口內開倉取消 reset；
- 正常清倉、顯式 close-only、合法 dust 和缺少 BBO/賬戶事實時的阻塞；停單且對腿未知開倉時仍清已確認倉位，同腿未知平倉不重複發單；
- 一鍵清倉走專用 POST 命令，不依賴開倉參數；手動清倉未完時賬務 reset 不清剩餘腿；
- 後臺緩存保證金額度覆蓋同賬戶雙腿合計，失效緩存只禁開不禁平；任一 prepare 失敗不提交對腿開倉；
- 明確原生資金拒絕結束零成交 Intent，未知結果保持原身份；卡片原生錯誤碼/消息不被等待狀態覆蓋。

## Workspace 與靜態門禁

```bash
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
scripts/check.sh
```

`scripts/check.sh` 包含執行合同、格式、workspace 測試和嚴格 Clippy，不運行 Archify。架構 JSON/HTML 的渲染和檢查由用戶手動執行。

## Adapter 與賬戶夾具

Adapter 單測只使用脫敏協議夾具，覆蓋認證、分頁、時間、數量單位、乘數、錯誤映射、訂單身份和 WS 重連。賬戶測試覆蓋精確 snapshot coverage、私有事實版本、Order/Fill/Funding 冪等、OneWay/Long/Short 方向、原單 pending 和遲到成交。跨賬號限流按 Venue/產品共享 key 驗證：Spot 與 Futures 10/1000ms，Binance Stock 2/1000ms，Gate CrossEx 共用 key。

資金費修訂迴歸入口：`cargo test -p adapter-sqlite funding`。夾具覆蓋 Open/Settling/Closed 與正負賬單：首次歸屬 16.6 / 64.6，補齊賬單前的 48 後，經後臺重算及兩次重啓回放，原始賬單仍一條、分攤保留 revision 0/1、輪次投影只保留最新單行和完整金額；另驗證終局事務拒絕較舊 revision，重試使用最新份額可正常結算。

2026-09-24 資金費修訂驗收：SQLite 54 項、workspace 1190 項通過（23 項既有忽略）；`scripts/check.sh` 全部通過。線上啓動重放自動修正原輪次，經過 60 秒後臺週期複查無重複或回退；僅通過讀取源站 API 和賬本驗收，沒有發送測試交易。

真實網絡測試不進入確定性門禁。需要實網時使用無提現權限、最小余額和可撤單環境，單獨記錄權限、交易所模式、源時間偏差和查詢窗口；不提交不可逆訂單。

## 控制檯

新版工作臺人工全平專項：運行 `node scripts/test-workbench-close-all.cjs`（沿用 `ARBITERN_PLAYWRIGHT_MODULE` 與可選 `ARBITERN_TEST_BROWSER_PATH`）。腳本自行在 `127.0.0.1:5192` 啓動 Vite mock，驗證清倉前打開的編輯草稿在清倉中保存仍發送 `reduce-only + quantity=0`、開關顯示暫停並鎖定、兩腿平完後保持暫停且開關解鎖；同時檢查普通運行/只減倉/暫停及清倉完成後的保存狀態。所有 HTTP/WS 請求只允許本地 mock，結束後關閉測試服務和瀏覽器，不連接實盤賬戶。

人工全平殘留分賬迴歸：`cargo test -p arb-engine --bin arb-engine repair_runtime::tests::manual_close` 覆蓋合約分賬非零、賬戶已空時，經當前掛單及 REST 覈驗後持久 reset、自動停用和重啓回放；參數覆蓋 Binance UM、OKX Swap、Bybit Futures、Gate CrossEx。REST 失敗、真實倉位重新非零或本腿仍有未知原單時保留分賬/身份；共享賬戶的其他卡片不受影響。`node scripts/test-manual-close-card.cjs` 使用本地 SSR 驗證 A 爲零、B 爲 0.08 CL 時顯示 `清倉 0.08 CL`，零與未知持倉分別顯示 `0` 和 `--`，英文標籤及只帶卡片 ID 的 bodyless close 請求不變。

機會源倍率迴歸：`cargo test -p arb-engine --bin arb-engine opportunity_source_api::tests` 覆蓋 Bybit `10000SATSUSDT` / Gate `SATS_USDT`、Aster `1000LUNCUSDT` / Gate 與 Bitget `LUNC` 在價差榜和資金費榜中的單次價格歸一、原生身份與數量倍率保留、USDT 比較價選擇，以及比較價缺失時不回退原生報價。全部使用本地 JSON 夾具，不連接上游或交易所。

幣對身份與格式專項：構建前端後運行 `node scripts/test-strategy-markets.mjs` 及 `node scripts/test-ui-workflow.cjs --pair-identity-only`。覆蓋舊名 `CL-PAXG` 配置實際 `XAUUSDT/CLUSDT` 時卡片與詳情只顯示 `XAU - CL`、編輯回填、拒絕斜線輸入、新建/編輯/複製無名稱輸入、換幣與互換按最終兩腿自動命名、原始閾值保留、舊倍率忽略且保存歸一爲 1、取消零寫入及 1366/320px 無橫向溢出。卡片以穩定 ID 定位，允許同幣對策略同名；複製、映射與六類 Astro 導入專項同樣檢查自動命名。全部 API/WS 請求隔離模擬，不連接生產交易服務。

控制檯隔離流程驗證賬戶、Hedging、pending、stopTrade、卡片 reset、風險和清倉狀態在桌面與窄屏的展示及零外部寫入。風險/止損/`fullToDisableOpen` 和對應 UI 已接入，使用類型檢查及生產構建驗證；新增 `scripts/test-astro-controls.cjs` 複用隔離靜態服務與模擬 API，檢查卡片參數保存、再平衡、賬務修正、結算、收益增刪，並確認內部 Worker 運行狀態欄不展示；它不連接 Rust 服務或交易所，因此不代表實網驗收。`test-ui-workflow.cjs --cards-only` 覆蓋普通和 FR 盤口診斷（含 `astro-book-freshness`）僅將實時開清置灰、行情恢復還原及停用忽略殘留診斷。運行前構建前端，並通過 `ARBITERN_PLAYWRIGHT_MODULE` 指向已安裝的 Playwright 模塊（或使用 Node 默認模塊查找）；可用 `ARBITERN_TEST_BROWSER_PATH` 指定瀏覽器。

FR 表單使用 `node scripts/test-futures-ratio.mjs` 驗證原始比值精度保留及比值/迴歸百分比換算；`scripts/test-ui-workflow.cjs --fr-only` 驗證迴歸值留空/填寫/清空、逐字輸入小數、無倍率控件、舊倍率不影響回填、隱藏持倉比例保留、創建與編輯請求和卡片/詳情顯示。`--copy-only`、`--astro-only` 與 `scripts/test-astro-import-ui.cjs` 覆蓋複製及六類導入。上述提交均由模擬 API 接收；本地頁面只讀檢查另驗證桌面和窄屏佈局。

`scripts/test-ui-workflow.cjs --ladder-only` 驗證普通策略開清各兩級的默認草稿、方向和編號、倉位限額精確拆半、手動金額保留、追加/頂部插入、單位轉換、單側關閉及 `null` 清除，並檢查桌面和窄屏佈局。`astro_batch_contract` 固定 SF/FF/FS/SS 的累計上限選檔和兩級清倉等待信號，不將各檔金額相加。

## 當前已知限制

Episode 是賬務和收益投影，不是交易放行門禁。卡片 reset 不刪除真實賬本。跨進程重啓前的 pending 需要交易所訂單和權威倉位覈對；離線測試不能證明實盤成交、延遲或網絡競態。

Gate CrossEx 查詢年齡和重查間隔使用 600ms，其餘產品爲 4.8 秒。

Astro 修正驗收另含 `scripts/test-astro-import-ui.cjs`（六類真實表單導入和提交請求校驗）、主 workflow、Astro controls；這些 Playwright 測試僅連接模擬 API。Playwright 可隔離安裝到 `~/.cache/arbitern-browser`，設置 `ARBITERN_PLAYWRIGHT_MODULE` 後運行，不需加入前端生產依賴。Rust 定向迴歸覆蓋 FR 最小塊容量、倍率再平衡、singleLeg 恢復、慢持久化期間查單、LIQ/ADL 分配/預留/冪等與只減補償、遲到利潤事實、跨卡成本、交割 OneWay 及整點資金費。

主分支合併保留清理與訂單身份迴歸：18 位生產 ID、全賬戶重置不恢復歷史非法 ID、本次未知單保持原身份、永久參數查詢錯誤及時報告；OKX 原生 ID 校驗與單單信封、Kraken Spot 18 位限制及賬戶/訂單/歷史分類、Bybit/Bitget 明確參數或認證拒絕與未知結果的區分一併進入 workspace 檢查。

2026-09-23 手動清倉與資金拒絕修復：workspace 1180 項通過、23 項既有忽略；執行合同、前端生產構建、完整 `test-ui-workflow.cjs` 和 `test-astro-controls.cjs` 通過。完整瀏覽器流程覆蓋詳情/卡片 bodyless POST close、缺少開倉金額仍可清倉、取消零寫、確認單次請求、原生錯誤展示及零外部請求。新增離線迴歸覆蓋同批保證金額度與 prepare 失敗、原生明確拒絕、對腿未知訂單或失敗不阻止健康腿減倉、同腿未知平倉不重複、未完成清倉保留分賬以及 SQLite 開倉配置/組合衝突不擋顯式清倉。未進行實盤下單驗收。

2026-09-24 `--fr-only` 補充階梯默認值、百分比到原始比值轉換、兩檔創建請求、已有階梯編輯不清空及桌面/窄屏檢查；`--copy-only` 固定高精度 FR 階梯複製不丟失。FR 專項不再先執行無關的利潤日期檢查（午夜跨日會導致與 FR 無關的失敗）；完整流程仍包含利潤檢查。

卡片直接啓停與顯示專項：構建前端後運行 `node scripts/test-ui-workflow.cjs --card-controls-only`（使用上述 Playwright 模塊配置）。該模式在完全模擬的 API 中驗證紅/綠開關、只減倉標籤、延遲請求不樂觀切換、失敗提示與重試、僅發送狀態 PUT 且保留階梯/數量/執行配置，以及原始比值和百分比最多六位小數、ADL 百分比。輸出桌面及窄屏截圖，不連接線上賬戶。

FR 單位迴歸（2026-10-10）：`node scripts/test-futures-ratio.mjs` 覆蓋 Astro 對稱公式、原始比值精度保留、無迴歸值的 22.6 原值保存、46.2 迴歸歸零、SKHY 既有百分比與非法值。`test-ui-workflow.cjs --fr-only` 覆蓋舊 CL 型原始閾值回填、比值/百分比切換、無倍率控件、輸入邊界、方向提示和未編輯保存的原始字符串一致性；幣對專項驗證舊倍率 1000 時當前比值仍顯示 46.233873、閾值顯示 0.0448/0.046，保存後僅兼容倍率歸一爲 1。Astro 解析和六類 UI 導入檢查源迴歸值正確還原且輸出倍率爲 1。Engine 的 `regression_alert_contract_uses_raw_units_with_legacy_multiplier` 驗證迴歸提醒在舊倍率 1/1000 下結果一致。所有 API 寫入均爲模擬，不觸發實盤交易。
