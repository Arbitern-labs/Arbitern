# 測試策略

賬戶綁定失敗保存與空幣對快照（2026-10-12）：`account_store` 迴歸覆蓋未驗證記錄加密落盤/重開、多條未知身份記錄隔離、別名衝突、成功驗證後 AAD/本地 ID 重綁、Hyperliquid 能力與啓用集合分離、真實 UID 衝突保留原記錄及刪除。控制 API DTO 覆蓋八 Venue 錯誤密鑰格式仍可輸入、必填/通用長度限制及未驗證列表資源 ID。OKX Spot/Cross Margin 與 Kraken Spot 迴歸固定空 instrument 請求的產品覆蓋範圍；衍生品保留原先 instrument scope。UI 賬戶專項通過本地 mock 驗證失敗保存、重試和刪除，不接觸真實交易賬戶。最新 dev/main 基線的發佈副本驗證：workspace 1218 項通過、23 項既有忽略，嚴格 Clippy、格式、執行合同與前端構建通過；賬戶 UI 專項通過（2 次保存、1 次重試、1 次刪除）。完整 UI 流程在既有開倉金額文案斷言失敗：腳本仍查找“交易所最低開倉金額”，界面已使用“首批所需倉位限額”，未計爲全量通過。此前隔離 HTTP 煙測在臨時賬戶庫中使用錯誤私鑰，驗證保存、脫敏診斷、無運行時、重試失敗保留、加密落盤、進程重啓恢復及本地 ID 刪除。

賬戶 UI 專項：先構建控制檯，再沿用本地 Playwright 模塊與瀏覽器配置運行 `node scripts/test-ui-workflow.cjs --accounts-only`。全部 HTTP/WS 均由 mock 接收。

測試按 Domain 純函數、Engine 內存狀態、Adapter 協議夾具、Apps 生命週期和控制檯隔離流程分層。測試必須固定真實業務邊界，不能爲了通過舊用例恢復已廢止的 150ms 補倉、舊雙腿 Ready 總 gate、Episode 放行或全局目標配平。

## 執行合同迴歸

```bash
scripts/check-execution-contract.sh
cargo test -p arb-engine-core card --lib
cargo test -p arb-engine-core strategy_positions --lib
cargo test -p arb-engine-core --lib position_convergence
cargo test -p arb-engine-core --test card_batch_contract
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

Core v1 卡片命令的離線迴歸使用 `cargo test -p arb-control-api -p adapter-sqlite card_command`。使用真實 HTTP 路由與臨時 SQLite 覆蓋獨立讀寫授權、ETag、同鍵並發及重放、重啓後的未知再平衡回執、24 小時過期和控制台競寫。交易執行鏈路仍由既有顯式平倉、單次再平衡與 stopTrade 測試覆蓋。

## Adapter 與賬戶夾具

Adapter 單測只使用脫敏協議夾具，覆蓋認證、分頁、時間、數量單位、乘數、錯誤映射、訂單身份和 WS 重連。賬戶測試覆蓋精確 snapshot coverage、私有事實版本、Order/Fill/Funding 冪等、OneWay/Long/Short 方向、原單 pending 和遲到成交。跨賬號限流按 Venue/產品共享 key 驗證：Spot 與 Futures 10/1000ms，Binance Stock 2/1000ms，Gate CrossEx 共用 key。

資金費修訂迴歸入口：`cargo test -p adapter-sqlite funding`。夾具覆蓋 Open/Settling/Closed 與正負賬單：首次歸屬 16.6 / 64.6，補齊賬單前的 48 後，經後臺重算及兩次重啓回放，原始賬單仍一條、分攤保留 revision 0/1、輪次投影只保留最新單行和完整金額；另驗證終局事務拒絕較舊 revision，重試使用最新份額可正常結算。

2026-09-24 資金費修訂驗收：SQLite 54 項、workspace 1190 項通過（23 項既有忽略）；`scripts/check.sh` 全部通過。線上啓動重放自動修正原輪次，經過 60 秒後臺週期複查無重複或回退；僅通過讀取源站 API 和賬本驗收，沒有發送測試交易。

真實網絡測試不進入確定性門禁。需要實網時使用無提現權限、最小余額和可撤單環境，單獨記錄權限、交易所模式、源時間偏差和查詢窗口；不提交不可逆訂單。

## 控制檯

Core 歷史驗收使用 `cargo test -p arb-control-api -p arb-history-service -p arb-venue-registry`。離線行情夾具覆蓋 1m、UTC 5m、缺口、溢價和已結算費率，另驗證部分 5m 桶的增量更新、原生歷史缺失和讀取超時。構建控制檯後，`node scripts/test-ui-workflow.cjs --history-only` 驗證詳情圖的 Core 價差歷史、分鐘線補缺、費率歷史及實時更新，`node scripts/test-xsec-plugin.cjs` 比對內建頁與插件面板的 K 線和配對讀數，並模擬 Core 分鐘線讀取失敗。

P2d 驗證先在 `web/control-ui` 運行 `npm run build`，再用 `ARBITERN_PLAYWRIGHT_MODULE` 指定 Playwright 模塊，執行 `node scripts/test-plugin-host.cjs` 和 `node scripts/test-ui-workflow.cjs --xsec-only`。前者驗證 sandbox、握手、操作白名單、儲存上限、舊通道、宿主確認與 Cookie/CSRF、面板故障和空清單。後者驗證只查所選配對、資金費和新鮮 BBO、盤口抵達前後的配對順序與超閾值數量、過期 BBO 回退、分鐘線及回歸比例。兩者均使用本地 mock。完整控制路由的配對報價測試另驗證 TOTP 會話 Cookie 可讀取 `{bbo,funding}`，Bearer 回傳 401。

新版工作臺人工全平專項：運行 `node scripts/test-workbench-close-all.cjs`（沿用 `ARBITERN_PLAYWRIGHT_MODULE` 與可選 `ARBITERN_TEST_BROWSER_PATH`）。腳本自行在 `127.0.0.1:5192` 啓動 Vite mock，驗證人工全平期間開關顯示暫停且保存鎖定，兩腿平完後開關解鎖，保存清倉前的草稿仍發送 `disabled + quantity=0`；同時檢查普通運行/只減倉/暫停及清倉完成後的保存狀態。所有 HTTP/WS 請求只允許本地 mock，結束後關閉測試服務和瀏覽器，不連接實盤賬戶。

人工全平殘留分賬迴歸：`cargo test -p arb-engine --bin arb-engine repair_runtime::tests::manual_close` 覆蓋合約分賬非零、賬戶已空時，經當前掛單及 REST 覈驗後持久 reset、自動停用和重啓回放；參數覆蓋 Binance UM、OKX Swap、Bybit Futures、Gate CrossEx。REST 失敗、真實倉位重新非零或本腿仍有未知原單時保留分賬/身份；共享賬戶的其他卡片不受影響。`node scripts/test-manual-close-card.cjs` 使用本地 SSR 驗證 A 爲零、B 爲 0.08 CL 時顯示 `清倉 0.08 CL`，零與未知持倉分別顯示 `0` 和 `--`，英文標籤及只帶卡片 ID 的 bodyless close 請求不變。

機會源倍率迴歸：`cargo test -p arb-engine --bin arb-engine opportunity_source_api::tests` 覆蓋 Bybit `10000SATSUSDT` / Gate `SATS_USDT`、Aster `1000LUNCUSDT` / Gate 與 Bitget `LUNC` 在價差榜和資金費榜中的單次價格歸一、原生身份與數量倍率保留、USDT 比較價選擇，以及比較價缺失時不回退原生報價。全部使用本地 JSON 夾具，不連接上游或交易所。

工作臺隔離流程：先在 `web/control-ui` 執行 `npm run build`，再在倉庫根目錄運行 `node scripts/test-ui-workflow.cjs` 和 `node scripts/test-card-controls.cjs`。通過 `ARBITERN_PLAYWRIGHT_MODULE` 指向已安裝的 Playwright 模塊，可用 `ARBITERN_TEST_BROWSER_PATH` 指定 Chromium。腳本從臨時本地服務讀取生產構建，HTTP API 與 WebSocket 均使用夾具。

- 主流程覆蓋狀態欄延遲和輪詢、頁面及命令面板、賬戶驗證後原位更換 ID、全量利潤分頁及刷新失敗保留結果、幣名映射、全賬戶清理及重試、自選歷史、精確策略請求及終端。策略開關等待寫入時禁用，失敗後保留原狀態並可重試；差價規則接受恰好 20 bps 的開清間距。
- `--accounts-only`、`--profits-only`、`--mapping-only` 可分別運行賬戶、利潤、映射流程。`--fr-only` 覆蓋原始比值精度、迴歸偏離換算、價值比例校驗及切換開平依據。`--ladder-only` 運行普通策略流程，覆蓋閾值與金額的精確寫入、梯度追加、禁開及 `null` 清除。`--pair-identity-only` 覆蓋原生幣對搜索、現貨⇄合約的錢包與槓桿請求、自選篩選及詳情。
- 卡片控制專項覆蓋原生執行錯誤、清倉確認和無 body 的請求、兩種配平模式、定時調倉、移倉、價格提醒及全局風控。舊控制檯的手工利潤、卡片賬務修正和立即重算控件已退出工作臺。
- `node scripts/test-strategy-markets.mjs` 和 `node scripts/test-futures-ratio.mjs` 另驗證名稱與比值模型；`card_batch_contract` 固定 SF/FF/FS/SS 的累計上限選檔和兩級清倉等待信號。

## 當前已知限制

Episode 是賬務和收益投影，不是交易放行門禁。卡片 reset 不刪除真實賬本。跨進程重啓前的 pending 需要交易所訂單和權威倉位覈對；離線測試不能證明實盤成交、延遲或網絡競態。

Gate CrossEx 查詢年齡和重查間隔使用 600ms，其餘產品爲 4.8 秒。

卡片控制驗收另含主 workflow 與 `scripts/test-card-controls.cjs`；這些 Playwright 測試僅連接模擬 API。Playwright 可隔離安裝到 `~/.cache/arbitern-browser`，設置 `ARBITERN_PLAYWRIGHT_MODULE` 後運行，不需加入前端生產依賴。Rust 定向迴歸覆蓋 FR 最小塊容量、倍率再平衡、singleLeg 恢復、慢持久化期間查單、LIQ/ADL 分配/預留/冪等與只減補償、遲到利潤事實、跨卡成本、交割 OneWay 及整點資金費。

主分支合併保留清理與訂單身份迴歸：18 位生產 ID、全賬戶重置不恢復歷史非法 ID、本次未知單保持原身份、永久參數查詢錯誤及時報告；OKX 原生 ID 校驗與單單信封、Kraken Spot 18 位限制及賬戶/訂單/歷史分類、Bybit/Bitget 明確參數或認證拒絕與未知結果的區分一併進入 workspace 檢查。

2026-09-23 手動清倉與資金拒絕修復：workspace 1180 項通過、23 項既有忽略；執行合同、前端生產構建、完整 `test-ui-workflow.cjs` 和 `test-card-controls.cjs` 通過。完整瀏覽器流程覆蓋詳情/卡片 bodyless POST close、缺少開倉金額仍可清倉、取消零寫、確認單次請求、原生錯誤展示及零外部請求。新增離線迴歸覆蓋同批保證金額度與 prepare 失敗、原生明確拒絕、對腿未知訂單或失敗不阻止健康腿減倉、同腿未知平倉不重複、未完成清倉保留分賬以及 SQLite 開倉配置/組合衝突不擋顯式清倉。未進行實盤下單驗收。

2026-09-24 `--fr-only` 補充階梯默認值、百分比到原始比值轉換、兩檔創建請求、已有階梯編輯不清空及桌面/窄屏檢查；`--copy-only` 固定高精度 FR 階梯複製不丟失。FR 專項不再先執行無關的利潤日期檢查（午夜跨日會導致與 FR 無關的失敗）；完整流程仍包含利潤檢查。

卡片直接啓停與顯示專項：`node scripts/test-ui-workflow.cjs --card-controls-only` 運行普通策略及風險卡片流程，驗證開關等待、失敗與重試、配置保留、原生品種和行情過期顯示。

FR 單位迴歸：`node scripts/test-futures-ratio.mjs` 驗證對稱迴歸公式、原始精度和無迴歸值的原值保存。`test-ui-workflow.cjs --fr-only` 驗證工作臺保存原始字符串、按迴歸比例轉換偏離、價值比例校驗及 FR 轉差價的請求。Engine 的 `regression_alert_contract_uses_raw_units_with_legacy_multiplier` 驗證迴歸提醒在舊倍率 1/1000 下結果一致。
