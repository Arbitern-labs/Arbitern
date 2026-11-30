# LSK FF 開倉價差調查

## 結論與證據邊界

生產只讀成交賬本確認：2026-09-19 北京時間 17:24 的 Binance 正常 IOC 零成交過期，Bybit 成交後由獨立補倉器賣出 Binance，最終開倉價差爲 -1.734607%。歷史 BBO 同時確認開倉前出現了較舊 REST 報價覆蓋更新 WS 報價，並形成滿足 -1.45% 閾值的虛假機會。這是當前行情合併規則的實際缺陷，不能僅歸因於交易所撮合速度。

歷史只保留分鐘極值/收盤及部分關鍵點，沒有保存本次最終觸發 Tick、原單限價和 prepare 耗時。因此，舊報價覆蓋及其虛假信號已經確認；本筆原單是否恰好使用下表這份 REST 報價、各段延遲貢獻仍不能精確還原。

調查階段沒有修改運行時、線上策略、滑點、倉位或執行合同，沒有發單；用戶後續批准的本地改造見文末。以下只記錄必要的公開行情數值和匿名成交事實，不保留賬戶、訂單或 Trace 標識。

## 當前輪次的成交事實

| 北京時間 | 權威事實 |
|---|---|
| 17:24:27.811 | Binance 原單先 Open 後 Expired，申請 12、成交 0 |
| 17:24:27.831 | Bybit 買入 12 LSK，價格 0.44601 |
| 17:24:27.867 | 正常雙腿 Future 均返回；提交成功日誌不表示成交 |
| 17:24:28.005 | Binance 新的補倉單賣出 12 LSK，價格 0.43834 |
| 17:24:28.147 | 本批權威收尾，repair=true |

兩腿成交時間相差 174ms，來自兩個交易所各自的時鐘，不是精確的本機網絡延遲。實際價差爲 `200 × (0.43834 - 0.44601) / (0.43834 + 0.44601) = -1.734607%`，比配置開倉閾值差 0.284607 個百分點。

17:33:57 讀取的真實下單耗時樣本：Binance 10ms，樣本對應 17:24:28 的補倉請求；Bybit 75ms，樣本對應 17:24:27 的正常提交。這些值不含 prepare，Binance 原單耗時已被最新樣本覆蓋，不能用補倉 10ms 代替原單耗時。

## 已確認的 REST/WS 覆蓋

生產 17:24 分鐘歷史保存了以下極值快照：

| Binance 數據來源 | 交易所源時間 | 本機接收時間 | 買一 | 序號 |
|---|---|---|---|---|
| WS bookTicker | 17:24:26.544 | 17:24:26.547494 | 0.43813 | 有 |
| REST bookTicker | 17:24:22.597 | 17:24:26.690120 | 0.43959 | 無 |

較舊 REST 比前一份 WS 遲到約 143ms，源時間已落後接收時間 4093ms，卻替換了 Binance 當前盤口。17:24:26.691667 的實際歷史快照中，Bybit ask=0.44565、Binance bid=0.43959，開倉價差爲 -1.369120%，超過 -1.45% 閾值；同時段日誌先出現 mode-signal-wait，隨後 no-current-signal。

僅固定這份 Bybit ask，改用上述較新 WS bid 重算，價差爲 -1.701781%，不滿足開倉。這是比較兩份 Binance 報價的離線算術，不聲稱這組重算價格曾是同一時刻的完整線上快照。

16:57 的上一輪也出現相同現象：16:57:30.068 的歷史高點使用 Binance 源時間 16:57:28.110 的無序號 REST bid=0.43623，產生 -1.19403% 的開倉指標。該歷史極值發生在上一輪成交之後，只能證明同類覆蓋重複出現，不能當作上一輪精確觸發幀。

## 代碼鏈路與檢查

- Binance Futures `market_data/usdm_futures/rest.rs` 每秒讀取 `/fapi/v1/ticker/bookTicker`，與 WS `bookTicker` 共用輸出隊列。REST 解析保留響應源時間並令 `timeliness=received-source`；無序號特徵與歷史相符。
- `crates/engine/src/tick_store.rs::apply` 按到達順序無條件覆蓋；TTL 使用 `source+timeliness`，即接收時間。故舊 REST 到達後仍獲得新的 2 秒有效期。
- `MarketIngestor::handle` 在 Store 寫入後發佈變化，正常策略、監控和歷史都消費該共享狀態；這不是 UI 單獨計算錯誤。
- `PositionConvergenceExecutor::execute_pair` 併發 prepare，全部成功後併發 place；不存在等待 Bybit 成交才發送 Binance 的順序。
- Binance USDM 正常路徑正確編碼 LIMIT/IOC、SELL/SHORT 和計劃限價；模式、brackets、已設置槓桿已有緩存，沒有證據支持把本次原因歸爲字段編碼或每單模式查詢。
- Bybit Futures 每次開倉 prepare 都請求 `/v5/order/pre-check`；雙腿計劃在 prepare 前已生成，prepare 後沒有重新讀取盤口或確認原信號。這增加報價到提交的間隔，但本筆耗時沒有記錄，不能量化貢獻。
- 本機定向測試 `cargo test -p arb-engine-core --lib tick_store::tests::later_arrival_overwrites_even_with_an_older_event_time -- --exact`：1 passed。該測試明確驗證現有覆蓋行爲，說明需要修正規則，而非僅修復某個 Adapter 數值轉換。

同根因靜態範圍覈對：Binance Spot/Cross Margin/USDⓈ-M/Stock，OKX Spot/Cross Margin/Swap，Bybit、Bitget、Gate 標準、Hyperliquid、Aster、Kraken 的 Spot/Futures 都存在 REST 與 WS 完整 BBO 並行輸入，共用上述到達覆蓋邊界；這表示具備同類故障路徑，不代表每個產品都已在線觀測到異常。Gate CrossEx Spot/Futures 的完整 BBO 僅來自 WS；Gate Stock 的 REST/WS 只提供雙邊價格、缺數量，不構成可執行完整 BBO。未對其他產品逐一做真實賬戶或網絡成交驗證。

協議參考：[Binance UM 下單](https://developers.binance.com/en/docs/catalog/advanced-trading-derivatives-trading-portfolio-margin/api/rest-api/trade)支持 LIMIT/IOC 並可返回 FILLED/EXPIRED；[Bybit pre-check](https://bybit-exchange.github.io/docs/v5/order/pre-check-order)用於計算下單前後保證金指標，不是預留盤口或保證隨後成交的操作。

## 調查時的候選優化（後續決定見文末）

優先把 REST BBO 改爲真正的啓動/斷流兜底：WS 正常更新時，週期 REST 不得替換 WS 盤口；兜底結果發佈前也必須確認沒有更新的 WS 到達。保留非 BBO 的 REST 輔助行情、產品獨立生命週期、Tick 驅動和現有接收時間 TTL。同類雙源產品應在正確共享層統一處理，不能只給 LSK 或 Binance 加特例。

後續處理 prepare 後報價老化：保留必要準備與雙腿併發，在 prepare 完成後複覈原批次的行情、信號及數量約束；行情不再滿足時整體放棄本輪，等待新 Tick，不盲目沿用舊限價。不能直接刪除保證金預檢查，也不能把放寬滑點當作舊報價問題的修復。

上述第一項改變現有 REST/WS 選擇規則，第二項改變 prepare 後提交條件。現有策略合同明確寫有“Store 對同一鍵按到達順序覆蓋，不能用源時間拒絕後到值”；實施時必須明確更新合同、相應測試與自然語言文檔。補倉是否繼續追價屬於另一項成交質量與敞口取捨，本次不改變既定的批次收尾語義。

## Astro v1.9.16 原模塊複覈

按用戶後續要求，複覈本地 v1.9.16 後端發佈字節碼與匹配版本 V8 的反彙編，不把既有報告當作唯一依據。六個關鍵模塊的原件 SHA-256 與反彙編清單一致；未執行 monitor/trade wrapper，也未運行真實賬戶或網絡交易。

### 盤口來源

- `monitor/binance-future-monitor`：訂閱 `<symbol>@depth5@100ms`（`doStartBinanceFutureMonitor @335`；消息回調 `@30`），將 WS `b/a` 寫入 `binanceFutureOrderBook`（回調 `@214–383`）。盤口時間 `ts=T || E || Date.now()`（`@581–598`），策略事件有約 30ms 的通知節流，但每條有效消息都會更新盤口。
- `monitor/bybit-future-monitor`：訂閱 `orderbook.50.<symbol>`（`startBybitFutureMonitor @413`），維護其獨立 WS 盤口；時間爲 `cts || ts || Date.now()`（消息回調 `@643–660`）。
- `strategy-utils.getFutureOrderBook` 在 `@153–182`、`@213–242` 分別選擇 Bybit/Binance 的上述內存盤口；`strategy-FF.calculateFF` 讀取它們。掃描該版本全部已展開模塊，兩個盤口對象僅在對應 monitor 與共享讀取模塊出現，沒有找到 REST `ticker/bookTicker` 定時寫入這兩個交易盤口的路徑。
- 因而 Astro 這兩個合約產品採用 WS 交易盤口，並非本項目的每秒 REST/WS 共同覆蓋，也不是已證明實現了一套按源時間合併 REST/WS 的算法。前文“WS 主用、REST 僅兜底”是本項目候選優化，不應稱爲 Astro 原樣流程。

### 新鮮度與取價

`strategy-FF.calculateFF @861–983` 先調用 `areBooksFresh`，失敗直接返回，再讀取開倉 A.ask/B.bid 等方向盤口。`getOrderBookPrice @168–303` 使用所選方向第一檔價格與數量；訂閱多檔並不表示開倉價差使用全深度均價。

`areBooksFresh` 使用盤口源時間與 `Date.now()+AVG_TIME_DIFF` 比較，並檢查兩腿源時間差；默認年齡 950ms、跨腿差 300ms，按最近至多 100 個樣本的更新間隔調整，搶單乘 1.5、慢速乘 0.6。稀疏市場可放寬到秒級，不能將默認值概括成全部場景的固定上限。詳細分檔見[v1.9.16 狀態機](2026-09-19-astro-v1.9.16/state-machine.md#5-盤口新鮮度不是固定2秒)。

複用原白名單離線工具，17 項原檢查通過。額外在隔離副本中設置 `now=1789809866691`、Bybit `ts=1789809866653`，分別傳入 Binance REST `ts=1789809862597` 和 WS `ts=1789809866544`：新 pair 默認標準模式拒絕舊 REST、接受較新 WS；搶單模式也拒絕舊 REST。合計 18 項通過、0 失敗，模擬文件寫入 0；新增探針位於 `/tmp/astro-lsk-freshness-probe.cjs`。它沒有回放 Astro 當時完整的頻率歷史，因此只證明這些明確輸入下的原函數行爲。

### 發單差異

Astro Binance Future 發 `POST /papi/v1/um/order`，請求 `type=MARKET`，不是基於 BBO 偏移 5 tick 的限價 IOC；Bybit 發 WS `order.create`，參數 `orderType=Market`。已展開的 Bybit 普通交易函數未發現本項目每單執行的 `/v5/order/pre-check` 網絡步驟。具體原函數字段偏移見[核心 CEX 調查](2026-09-19-astro-v1.9.16/venues-core-cex.md)。

Bybit 的 `orderType=Market` 保存在對象字面量模板中，而不是後續屬性賦值指令：`bybitTrade @1647` 使用常量池 `[95]`，其 `ObjectBoilerplateDescription` 明確包含該鍵值。只檢索精簡後的指令列表會漏掉此字段。

`strategy-FF.openTrade @267–328` 先調用第一腿 `tradeFuture`，隨即調用第二腿，沒有等待第一腿成交；這也不是本項目的兩腿 prepare 全部成功後才併發 place 合同。`calculateFF` 中取盤口與取價之後未發現發單前再次調用 `getFutureOrderBook/getOrderBookPrice`，所以“prepare 後重讀盤口”仍是本項目候選優化，不能歸爲 Astro 已有行爲。

這些差異不能證明 Astro 沒有滑點或零成交，也不授權把本項目改成市價單、移除必要 prepare 或修改雙腿/補倉合同。針對本次問題，最直接的參考是交易盤口來源和源時間檢查；市價單屬於另外的價格控制選擇。


## 用戶確認後的 WS 單一盤口改造

用戶確認不再使用 REST + WS 雙源盤口。本次採用比候選兜底更簡單的規則：BBO 只由現有公共 WS 產生，不保留 REST 預熱、斷流兜底或來源仲裁狀態。Store 本身仍按到達順序更新；沒有增加源時間門限或改寫接收時間 TTL。

- Binance Spot/Cross Margin/USDⓈ-M、OKX Swap、Aster Futures/Spot、Hyperliquid Futures/Spot、Gate Spot/Stock 刪除純 REST 盤口請求和相應調度；Binance Stock 刪除 latest-quote 輪詢，保留 WS price/quote。
- OKX Spot/Cross Margin、Bybit/Bitget/Kraken Spot/Futures、Gate Futures 的 REST ticker 僅解析非 BBO 字段，繼續保留最新成交、標記/指數、成交量、持倉量和資金費等已有能力。Gate CrossEx 本來就是 WS 盤口，無需改動。
- REST 產品規則、歷史和表單一次性參考價格保留。Gate Spot ticker 仍爲 30 秒；Hyperliquid 的固定結算週期/下次整點隨 30 秒 context 發佈，避免刪除盤口輪詢時丟失結算字段。
- 啓動等待 WS 完整首幀；斷流後 BBO 按原 2 秒 TTL 失效，REST 輔助幀不能續期；收到新的完整 WS BBO 後恢復可用。Gate Stock 仍缺盤口數量，不能形成可交易完整 BBO。
- 保留 IOC、必要 prepare、嚴格雙腿、原單身份與獨立補倉語義；本次沒有實現 prepare 後信號複覈，也沒有移植 Astro 市價單或動態新鮮度閾值。未部署、未發真實訂單。

`scripts/check.sh` 通過：當前工作樹 958 項 Rust 測試通過、23 項既有忽略，格式、workspace/all-targets 嚴格 Clippy 與執行合同檢查通過；`git diff --check` 通過。迴歸覆蓋混合 REST ticker 不再輸出 BBO、現有 WS 四字段映射、REST 輔助更新不延長過期 BBO，以及新完整 WS 幀恢復有效性。本次未運行忽略的聯網煙測、未部署、未發真實訂單。

部署授權後單獨提取本項變更爲 v0.1.89，排除另一項首批額度校驗。獨立發佈副本再次運行 `scripts/check.sh`：955 項通過、23 項既有忽略；格式、嚴格 Clippy、執行合同和前端構建通過。完整數據卷加密備份、三份 SQLite 快照和解密一致性校驗通過；具體發佈準備見[部署記錄](../deployment.md)。
