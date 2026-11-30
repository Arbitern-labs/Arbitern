# Astro v1.9.16 行爲收縮

2026-09-22 收縮分支以 Astro v1.9.16 的可觀察業務行爲爲基線，同時保留本倉庫 Domain、Ports、Engine、Adapters、Apps 六邊形邊界。保留 Binance、OKX、Bybit、Bitget、Gate、Hyperliquid、Aster、Kraken；不借幣、不自動借還、不接入幣本位/inverse。

## 當前已收斂的行爲

- 正常訂單由兩腿行情 Watch 觸發，使用進程內快照、精確組合鎖和當前信號；不再由固定目標、網格、Formula、週期正常掃描或 Episode 許可觸發。
- SF/FF/FS/SS、FR/SR 的數量和閾值在 Engine 中分別計算；SF/SS 支持 Astro AB/pre-trade，再由 Gate、Bitget 等產品 Adapter 執行各自原生規則。
- 訂單按產品原生數量、方向、IOC、滑點和 client ID 編碼；通用執行器不把一個市場產品的字段搬到另一個產品。
- 原單查詢由獨立 333ms 掃描器負責，發送後至少 4.8 秒才查、查詢之間至少 4.8 秒；未知原單不換 ID 重發。Tick 超過 8 秒的 pending 重調使用原數量和新 client ID，普通最多 2 次，風險減倉最多 12 次；兩個 pending 或次數耗盡停止交易。
- 賬務卡片關閉一條腿後延遲 2.5 秒 reset 內存投影；reset 不刪除真實訂單、成交、倉位、賬本或 Episode，窗口內新開倉會取消 reset。
- 每腿保存最近 100 個遞增 source-time 樣本並按樣本間隔自適應 freshness。策略最初 1200ms 不計算，NTP/交易所時鐘校準獨立異步啓動，聚合偏差超過 2222ms 停止應用。

## 已接入的控制與明確邊界

- 風險禁開/強減、止損、普通滿倉禁開、停止傳播、一次風險恢復與控制檯參數已接入。MMR 來源依產品映射；缺失值遵循原包默認，Hyperliquid LIQ 只展示。FS 原包讀取 A 合約 SHORT 清算鍵的行爲也被保留。
- UI 已提供 AB、禁開/禁平、止損、風險閾值和滿倉禁開配置，pending/stopTrade 使用執行診斷展示；卡片 reset 屬於內存賬務生命週期。
- 實網訂單身份、交易所模式、權限、餘額和網絡競態仍需逐產品只讀/測試環境驗收；離線測試不構成實盤成交證明。
- 歷史 Episode、賬本和日誌保留功能繼續存在，但它們不是正常 Tick 的放行事實源。

## 驗收

當前分支只把可復現的 Engine/Adapter 行爲寫入合同。運行：

```bash
scripts/check-execution-contract.sh
cargo test -p arb-engine-core astro_card --lib
cargo test -p arb-engine-core strategy_positions --lib
```

離線驗收覆蓋完整 workspace 測試、嚴格 Clippy、前端類型與構建；真實賬戶煙測未執行，本分支未部署。此文檔不替代歷史 audit。

基礎設施差異：啓動從不可變賬本恢復有歸屬的未決訂單身份供確認，而不是丟失原單；卡片 stop/AB/重調次數不跨重啓持久化；singleLeg 和 positionRate 由後臺 checkpoint 恢復。Kraken 保留用戶確認的原生 Adapter，未切換原包 gc-kraken。

Gate CrossEx 查詢年齡和重查間隔使用 600ms，其餘產品爲 4.8 秒。

## 上一輪離線驗收（2026-09-22）

- `cargo test --workspace`：1071 passed，0 failed，23 ignored（保留的聯網/人工測試未執行）。
- 驗收包含凍結 Astro 盤口樣本對照、FR 獨立數量、AB 後腿、獨立 prepare、pending 重調/停止、風險恢復、FS 清算方向和卡片 reset。
- `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`、執行合同腳本及 `git diff --check` 通過。
- 控制檯 `npm run typecheck` 與 `npm run build` 通過；構建保留既有的大 chunk 提示。
- 未部署、未清庫、未發送真實訂單；瀏覽器交互和實網成交未驗證。

## Pro 差距清單落實（2026-09-23）

以下對應 Pro 對 `9ee6e01` 的 17 組檢查結果，列的是本輪實現與離線證據，不宣稱所有網絡競態或原版分支已經完全等價。八個 Venue、原生 Kraken、無借幣和六邊形邊界不變。

| # | 差距與實現 | 控制入口 / 離線驗證 |
|---|---|---|
| 1 | stopTrade 阻止普通 pending 重調與遲到確認後的 AB 後腿 | 連續兩個 pending→stop→遲到確認迴歸；風險一次恢復例外保留 |
| 2 | disabled 僅暫停普通信號，風險強減 Worker 保留 | disabled 普通不下單→風險觸發減倉迴歸；runtime_state 回讀 |
| 3 | 普通、FR/SR 數量規劃及最終計劃讀取 max_market_quantity | Engine 最大塊/最小塊邊界測試，各產品元數據共用入口 |
| 4 | FS 容量僅計 A 合約，B 現貨賣出仍需庫存 | astro_batch_contract 的 FS 與其他模式對照 |
| 5 | 普通止損允許零、負值，比例止損須爲正 | 創建/更新 Domain 校驗、表單百分比↔bps、負止損迴歸 |
| 6 | entry_price 使用累計開倉額/累計開倉量 | 開倉→部分平倉→再開倉後均價迴歸；未知價格補齊 |
| 7 | 開倉成交進度更新 positionRate，平倉保留 | 開倉→部分平倉→再開倉→再平倉→賬本重放；SQLite checkpoint 重開 |
| 8 | HL 每次提交/重調用當前 allMids 計算 ±10% IOC 保護價 | Adapter fresh-mid 與缺失/陳舊 mid 迴歸 |
| 9 | Binance PM -4131 隻立即重試一次，保留同一 client ID | PM/普通 USDⓈ-M 分支、請求次數與原始字段測試 |
| 10 | Binance Spot order.place / Bybit Spot order.create 改用 WS | 本地 WS 服務驗證 ACK、認證、心跳、斷線不重放與重連；查詢/撤單保留 REST |
| 11 | FF short-a-to-b / long-b-to-a 物理方向和卡片分賬 | card_options.transfer；雙方向計劃迴歸，移倉不生成普通利潤 |
| 12 | SF/FF/FS/SS/FR/SR 顯式 fill/reduce 再平衡 | POST /hedgings/{id}/rebalance；六類規劃與 disabled/startTime/stop 前一次消費測試 |
| 13 | start_time_ms 只阻止普通交易 | card_options；風險和顯式再平衡仍可執行 |
| 14 | adjustment 在 now>at_ms 消費一次並清數量緩存 | card_options；Domain 時間邊界、SQLite 條件更新和重開恢復 |
| 15 | HL 反向平倉需全局允許且卡片未禁止 | ARB_HL_CLOSE_ALLOW_REVERSE_POSITION（默認 false）及 disable_hl_reverse_close；條件矩陣迴歸 |
| 16 | reset-position、force-calc、收益新增/刪除 | 新控制路由、前端操作；賬務重放/2500ms保護/利潤持久化測試，不發送平倉單 |
| 17 | 卡片漲跌幅、僅上漲、價差/比值上下閾值提醒 | card_options；嚴格10秒共用間隔、倍率/迴歸、負普通閾值測試；執行返回釋放鎖後入隊 |

前後端接入細節與響應碼見 [control-api](./control-api.md)。所有卡片讀取新增 `runtime_state`，包含 Worker、stop、singleLeg、AB、pending 身份/年齡/次數、風險狀態和待消費再平衡；前端顯示這些結構化字段。再平衡返回 202 僅表示受理，完成情況需回讀狀態與訂單事實。定時參數/移倉/提醒沿用創建和更新表單；賬務操作與全賬戶清理分開。

同時對齊：最大參考塊默認 100、缺省槓桿 1、無效 FR 價值比例回退 1、1200ms 爲進程級啓動保護、singleLeg/positionRate 後臺保存。顯式 null 槓桿仍表示保留交易所設置。價差閾值 API 使用 bps、price_alert 使用百分比數值，比值閾值使用原始 A/B；Astro 導入負責轉換，不讓前端重算運行狀態。

保留的實現邊界：真實成交/資金費賬本不可變，Astro 卡片收益另存；進程啓停由現有容器/部署生命週期負責，不復制 PM2/UDS。顯式再平衡和手工賬務操作複用精確組合鎖，普通 Tick 不訪問 SQLite；後臺定時參數落庫失敗時保留待保存狀態重試。

### 本輪驗證結果

- `cargo test --workspace`：1106 passed、0 failed、23 ignored；忽略項爲既有聯網/人工用例。
- `scripts/check.sh` 在最後的 Rust 修改後完整通過，包含連續 positionRate、提醒單位、workspace 測試及嚴格 Clippy。
- `cargo clippy --workspace --all-targets -- -D warnings`、格式檢查、執行合同腳本和 `git diff --check` 通過。
- 未部署、未清庫、未發送真實訂單。交易 WS 僅做本地模擬服務驗收，權限、真實 ACK/成交和重連競態仍須測試賬戶驗收。
- 前端 `npm run build`（包含 TypeScript 檢查）、`node scripts/test-astro-import.mjs`、Playwright `scripts/test-astro-controls.cjs` 通過。瀏覽器使用模擬 HTTP/WS，覆蓋新增控制操作、運行狀態和普通/比值提醒參數，不代表瀏覽器到真實 Rust 服務的聯調。

## 二次複覈確認的缺口補齊（2026-09-23）

本節對應針對 `dd8a4d0` 的 13 項複覈。第 10 項不是缺口：Astro 管理 API 同樣限制普通止損爲 ±10%，保留現有校驗。第 8 項只修正已證實的提交路徑和額外預檢查；原實現的平倉本來就跳過 prepare。

| # | 已補齊行爲 | 離線證據 |
|---|---|---|
| 1 | 自定義 FR 最小塊候選按兩腿最終開倉容量複查，包含 0.618 預留及價值比例 | 原容量反例拒絕、擴大容量後可執行 |
| 2 | 普通再平衡按 A 數量與 B/scale 比較，再轉換爲 B 原生下單量 | scale=1000 的補 B / 減 A 用例 |
| 3 | 顯式再平衡提交前複查單卡開倉容量和全局上限 | FR 最小塊越界拒絕與允許用例 |
| 4 | 私有流強平/ADL 分賬、暫停、有限只減補償接入獨立掃描器 | 真實 fill 分配、共享敞口、60 秒預留、重複幀、同賬戶產品強平清理及賬本重放 |
| 5 | 卡片持久化與原單查詢分別運行、共同取消和 join | 持久化鎖被佔用時仍能查原單 |
| 6 | 自動結算缺少成交價格或費用時保留輪次，允許遲到事實補齊 | 遲到價格、費用及重放；顯式強算保留強制語義 |
| 7 | 恢復的 singleLeg 阻止 SF/SS 自動 pre-trade | Gate、Bitget 的 SF/SS 四組合對照 |
| 8 | Bybit Spot/Futures 共用無狀態 WS 幀協議，各自擁有連接；合約去掉每單 pre-check | 本地 WS 認證、ACK、未知結果與斷線不重放；查詢/撤單保留 REST |
| 9 | Bybit linear delivery 使用原生單向倉位、positionIdx=0；永續仍要求雙向 | 元數據、空倉首單、prepare/submit 和 Engine 能力測試 |
| 11 | SF/FF/FS/SS/SR/FR 導入映射狀態、禁開禁平、止損、AB、階梯及卡片參數 | 導入單元檢查和六類瀏覽器導入流程 |
| 12 | 全局成本上限、8 秒緩存及風險閾值通過持久化 API/UI 傳播 | 暫停卡片計入、刪除後緩存到期、閾值傳播及 SQLite 重開 |
| 13 | 卡片收益摘要、利潤類別/開始時間及整點估算資金費 | 展示/最終利潤、遲到事實；七個原生 Venue 的費率解析、CrossEx 原生路由與定時/恢復邊界 |

強平按賬戶和產品隔離；ADL 按原生 instrument 與方向分配真實成交。多個卡片共享敞口時以穩定卡片 ID 排序；原包使用配置插入順序。這裏不僞造成交或追逐全局目標。估算資金費單獨標記並保存，原生 Kraken 的真實資金費賬單仍由既有路徑處理；不借幣、不估算現貨借息。更多合同見 [策略消費](./strategy-consumption.md)。

Playwright 與 Chromium 安裝在本機緩存，複用 `ARBITERN_PLAYWRIGHT_MODULE` 運行現有腳本，未增加生產依賴。瀏覽器驗收仍使用模擬 HTTP/WS，真實賬戶及瀏覽器到運行中 Rust 服務的聯調未執行；本輪未部署、未清庫、未發送真實訂單。

### 二次補齊最終驗收

- `scripts/check.sh` 完整通過：workspace 1146 passed、0 failed、23 ignored；包含格式、執行合同及嚴格 Clippy。忽略項爲既有聯網/人工用例。
- 前端 `npm run build`（含 TypeScript 檢查）、`node scripts/test-astro-import.mjs` 通過；保留既有大 chunk 構建提示。
- Playwright 完整 `test-ui-workflow.cjs`、Astro/FR/copy 子流程、`test-astro-controls.cjs` 和新增 `test-astro-import-ui.cjs` 均通過；覆蓋六類導入、全局風控、賬務摘要和利潤類別等界面行爲。
- `git diff --check` 通過。架構圖未改動，按倉庫約定留作用戶手動維護。
