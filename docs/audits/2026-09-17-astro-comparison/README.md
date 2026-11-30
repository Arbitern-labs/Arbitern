# Astro 與 arbitern：數據流至倉位管理對照審計

日期：2026-09-17。arbitern 基線 `70a8774312ec6cc7c4af054d9e6631cc0c38d676`（v0.1.77）；Astro 爲倉庫本地 v1.8.16 發佈包。本次只新增審計資料、離線檢查和說明，並糾正項目狀態表中仍殘留的舊單筆金額配置描述，沒有修改生產交易邏輯、配置或部署。

**結論：確認兩項應優先修復的生產契約缺口：OKX Swap 數量單位不一致、Kraken Spot client ID 長度衝突。兩者也不是同一個交易系統的語言改寫。** arbitern 的優勢是精確賬戶產品身份、共享訂單與倉位契約、嚴格雙腿準備、獨立補倉和可復算賬本；Astro 的優勢是卡片級持倉管理、更多直接內置的交易風控選項和部分持久恢復。arbitern 的 IOC、內存目標和嚴格 pending 阻塞有明確成本：可能少成交、長期停在待確認狀態，以及重啓後不能繼續原來的執行階段。不能用“Rust 更快”“測試全綠”推導實際收益或資金安全優於 Astro。

## 1. 檢查範圍與證據等級

覆蓋鏈路：公開行情/元數據 → 隊列與存儲 → 時效/觸發 → 策略目標/數量 → prepare/雙腿提交 → ACK/訂單/成交/倉位 → 異常救援/補倉 → 風險/資金 → 賬本/收益/輪次 → 重啓/人工操作。另檢查生產裝配和同類 Adapter。

- **R：運行驗證。** arbitern 實際生產函數/已有測試；Astro 原始緩存字節碼中的 allowlist 純模塊，在模擬時鐘、內存配置和禁用真實 I/O 的環境執行。不是把推斷重寫成 JS 再測自己。
- **S：靜態證據。** Rust 源碼，或 Astro 原始 `.jsc` 的 V8 字節碼、控制流、常量、對象字面量。函數名及字節碼偏移是定位依據，反彙編中的內存地址不是穩定標識。
- **U：未驗證。** 真正交易所的接受/成交行爲、網絡斷連/限流、進程崩潰時間窗、生產延遲與盈虧。沒有實盤下單、讀取賬戶密鑰或運行完整 Astro 服務；另查閱了 OKX/Kraken/Gate 的官方公開協議來覈對具體疑點。

arbitern 公共行情共 **9 個邏輯 Venue、22 條 pipeline**；GateCrossEx 單列，物理交易所計數可以是 8。私有交易爲 **20 個產品路由**，其中 CrossEx 屬於 Gate 賬戶。詳見 [行情清單](market-inventory.md)、[執行與賬戶清單](execution-inventory.md)、[Astro 逐 Venue 協議對照](astro-venue-matrix.md)。Astro 本包沒有 Kraken 模塊，其他 DEX/HTX 等也不是本倉庫私有產品的逐項對等實現；這些能力不能相互冒認。

完整是指本報告貫穿完整生命週期並枚舉當前 arbitern 生產路由，不代表所有外部協議、Astro 所有策略分支均已動態驗收。不能把僅靜態檢查的格子寫成通過實盤測試。

## 2. 兩條實際數據流

**Astro：** Venue monitor → 各 Venue 全局 book/account Map → `strategy-queue` 按幣/交易所/現貨或合約合併事件 → `strategy.calculate` 分發 SF/FF/FS/SR/FR → 卡片配置、`TRADE_POSITION`、賬戶狀態與風險檢查 → 兩腿 trade 函數 → reqId/TradeData/pending 登記 → Venue 請求 → 私有流/查單更新訂單與卡片倉位 → 數據庫和收益計算。部分重發由下一次策略計算推進。

**arbitern：** 產品級 WS/REST Adapter → 完整 `MarketFrame` → `TickStore`（先應用再通知）；參考資料 → `MarketStore` → 每個 Hedging 的 Tick/Watch Worker → 兩條精確交易面的組合鎖 → pending/平衡/dust 檢查 → 內存策略目標 → 兩腿 plan/prepare → 併發 place → AccountMirror 與後臺事實消費。獨立 RepairCoordinator 掃描 pending/不平衡；訂單、成交、資金費進入不可變賬本，再投影 Episode，歷史補拉負責最終覈算。

這不是所有事件都必須無損處理的設計：雙方的普通策略通知都會合並；arbitern 的逐幀價差歷史是另一個有界消費者。成交事實、普通通知與日誌不可混爲一談。

## 3. 分階段差異、優點與代價

| 階段 | Astro v1.8.16 | arbitern 當前實現 | 判斷及證據 |
|---|---|---|---|
| 數據邊界 | 每個 monitor 維護交易所專用對象，全局 Map 被策略直接消費 | Adapter 先歸一化成 Domain，再進入共享 Store；產品生命週期獨立 | arbitern 更容易統一校驗、測試和換交易所；代價是單位/能力映射一旦錯會影響所有上層。不是“做了歸一化就不必覈對協議”。S，行情清單 |
| 行情采樣 | 已覈對的 Binance Futures 爲 depth5@100ms，更新 book 後 emit 還有約 30ms 節流 | Binance crypto 用 bookTicker；Bybit orderbook.1、Bitget books1、Aster depth20@100ms 等按產品區分 | 各交易所的頻道與上游推送率不同，不能宣稱 arbitern 所有行情都更快。即使收到多檔，Astro 普通定量仍使用一檔。S，monitor 與 `getOrderBookPrice` |
| 隊列/調度 | 相同 key 覆蓋成最後事件，每個事件循環批次最多 32；key 不含賬戶和原生 marketSymbol | 有界 Adapter 隊列、精確產品 PairId、Watch 合併；獨立 Hedging Worker | 雙方都可能跳過中間行情。Astro 同邏輯幣不同原生符號可能合併喚醒，不能據此斷言 book 被覆蓋或錯單。arbitern 有明確背壓，但背壓也可能推遲處理。R/S |
| 盤口原子性/順序 | monitor 自己組裝/維護 book，各 Venue 分別實現 | 同一 frame 四項 BBO，保留 source time、received time 與可用 sequence，過舊更新由 Store 准入 | arbitern 規則集中；無 upstream sequence 的產品仍不能獲得不存在的嚴格順序保證。S/R，TickStore 測試 |
| 新鮮度 | 默認 950ms age/300ms skew，隨兩腿 cadence 分檔；慢 Venue 可放寬到 19s/6s；部分 Venue 特例 | 移植相同模式分檔，另有 price receive TTL 2s、輔助數據 90s | arbitern 更保守，停流超過 2s 即不可交易；也會丟掉 Astro 仍接受的慢行情機會。Astro 用全局 AVG_TIME_DIFF，arbitern 用本機時鐘，偏鍾結果不保證相同。R/S |
| 標準/搶單/慢速 | freshness 乘數 1/1.5/0.6；pointCacheTime 爲 111ms、SF/FF 慢速 288ms、FS/SR/FR 慢速 222ms；搶單繞過此等待 | 當前 TradingModeState 移植時間行爲，模式不改變訂單類型 | 這不是固定每筆間隔，也不是“連續滿足信號 N 毫秒”的證明；通過後時間戳回撥。不能把模式名當成執行保障。R/S |
| 正常喚醒 | 市場事件入隊後 calculate；入口另有啓動/計算節流 | 只有兩腿 Tick/Watch 改變觸發正常交易；Formula 控制面預編譯 | arbitern 熱路徑無源碼解析/ControlState/SQLite；這證明少了這些工作，不證明端到端更快。S，執行合同檢查 |
| 開清閾值 | 普通 FF 每次普通開倉檢查 `open spread > entry`，平倉 `< exit`；強制分支另論 | 非階梯普通循環在 entry `>=` 時進入 Accumulating，以後保持目標直到 exit `<=`；Closing 也鎖存到歸零 | **實質業務差異**：閾值退回後仍可能累倉。等號也不同。階梯模式另按階梯保持內存目標，不能用非階梯結論覆蓋全部。R/S，見下面例子 |
| 策略覆蓋 | SF/FF/FS/SR/FR 分開實現，帶專用風控/強制/轉倉分支 | Formula、固定倉位、普通價差、FR 及階梯，通過統一 Hedging/執行器 | arbitern 複用邊界較清楚；未證明 Astro SR、所有強制/轉倉功能有逐項等價實現，不能寫“完整功能移植”。S |
| 定量 | `properCount` 使用卡片 minQty/maxQty；薄深度也至少取 min；普通 FF 有長時間未交易後回最小塊等分支 | 按市場最小執行塊量化一檔深度，另受剩餘倉位、現金和產品規則限制；當前用戶配置只留最大倉位金額 | arbitern 少配置，但沒有 Astro 的用戶單筆 maxQty 上限。深度 100、最小塊 2：Astro max=8 得 8，arbitern 深度 helper 得 100（後續還會裁剪）。**最大總倉位不是單筆上限。** R |
| 價格與成交 | 已覈對 Binance/OKX/Bybit/Bitget/Aster 普通請求爲 market；Gate market + IOC；Hyperliquid 是 limit 變體，嵌套 TIF 尚未確認 | 正常統一計劃是按 BBO 加減 tick 的 IOC limit；股票有 DAY 映射例外 | arbitern 有價格邊界但更可能部分/零成交併進入修復；市價通常更易快速成交但無相同的限價保護。沒有真實成交率/滑點數據，不能排名。S |
| 雙腿發單 | 普通 FF 連續啓動兩腿異步 trade，不等第一腿成交；檢查主要在策略分支 | 必須兩腿 Ready，全部必要 prepare 成功後才併發 place；任一 Noop/Blocked/prepare 失敗阻止本輪正常雙腿 | arbitern 共享約束更清晰；prepare 完成後兩家交易所仍可能一成一敗，絕非跨交易所事務。R/S，workflow/position_convergence |
| 提交與確認 | reqId/TradeData/持久 pending，私有訂單回報驅動卡片倉位；HTTP 不等於實際持倉 | 請求前綁定原始 client ID 和 Intent；已發出錯誤保留 pending，匹配正成交終態或完整 ACK 才 settle，權威倉位覆蓋後才收斂 | arbitern 區分 ACK/訂單/倉位，能防止單憑倉位更新清未知單；代價是身份缺失或零成交終態也可能長期阻塞。R/S |
| 單腿救援 | 部分 Venue 的 333ms 檢查器在 attempt ≥4.8s 查一次；策略分支 ≥8s 單未知重發，可有強制 12/100 等上限 | 既有 150ms 補倉器 ≥4.8s 每 attempt 查一次，≥8s 只一腿未知時新 ID 原方向原數量重發；總共最多 2 attempts | arbitern 不依賴下一條行情來發現救援；兩者都不是原 ID 冪等重試，原單遲到可重複成交。兩腿未知/次數耗盡在 arbitern 停止自動重發而保留 pending。R/S |
| 補倉節拍 | pending 與策略檢查耦合，行爲分散在策略/交易模塊 | 獨立固定 interval，穩定順序取鎖，最多 16 組網絡工作併發，本輪完成後進入下一輪 | 150ms 是調度間隔，不是修復時延 SLA；單組 query 最多 3s，同組兩單順序處理，慢 Future 可拖延下一輪。S，repair_runtime |
| 平衡/dust | 卡片兩腿數值、原生數量/比例、分支特例 | 按 scale 精確平衡；只用選定修復腿自己的 step/min/notional/BBO/capability 判 dust；共同 lot 僅量化正常雙腿 | arbitern 避免用大步長掩蓋另一腿能修的缺口；交易所允許 dust 全平的產品與普通數量規則必須繼續區分。R/S |
| 倉位歸屬 | `TRADE_POSITION[pairId]` 的 aExPosition/bExPosition 隨歸屬成交增減，另讀取真實賬戶倉位 | Mirror 的鍵是賬戶+產品+instrument+side，直接採用權威賬戶倉位；不創建每策略虛擬資金子賬戶 | Astro 易按卡片看自己成交；但卡片賬可能與手動交易/漏回報後的賬戶不同。arbitern 接近賬戶事實；手動同面持倉也會參與判斷，不能當作隔離策略倉。S/R |
| 多策略共享腿 | 配置衝突 key 覆蓋整對配置，卡片級計倉 | SQLite 禁止活躍策略同角色腿重複；跨角色允許；組合鎖跨角色也衝突；歧義成交只落賬不自動分給某 Episode | 已有真實限制，**不能聲稱任意多個活躍策略共享同向腿都允許**。鎖只串行化，不分配資金；外部交易仍需按賬戶整體理解。S/R |
| 開倉資金 | 普通開倉有餘額/倉位判斷，細節隨產品/策略變化 | 現貨類 CashAvailable 腿按訂單全額使用可用餘額；全部合約產品爲 ExchangeMargin，按名義金額 ÷ 槓桿讀取緩存可用保證金，整批不夠先縮到最小塊（2026-10-17），最大持倉約束仍生效；不造虛擬現金餘額 | 未發佈可用保證金的產品仍只由交易所校驗。prepare 成功仍可能被交易所拒單。S/R，opening_funds |
| 風險 | 已覈對普通 FF 有 MMR/強平距離的禁止開倉、強制減倉閾值分支 | 賬戶 freshness、reduce-only、產品模式約束；Formula 可讀風險，Liquidation/ADL 事實後減目標；新增原生風險指標主要用於展示 | **能力缺口**：內置價差循環沒有等價的通用 MMR_FORCE_REDUCE/LIQ_FORCE_REDUCE 策略配置。展示指標、公式變量、強平後的響應不是強平前主動閾值減倉。S |
| 收益/資金費 | orders/coin pairs/profit、資金費計算和卡片收益邏輯；更新卡片倉位與訂單歸屬聯繫緊 | 不可變成交/費用/資金費事實，再投影 Episode；平倉權威確認 ≥5s 分隔，10s 後歷史重建，失敗重試 | arbitern 更便於重放和區分暫估/結算；顯示可能延遲，賬本/隊列故障仍需恢復；不能因此宣稱所有 Venue 歷史完整或收益相等。S/R |
| FR 比例/幣種 | FR/SR 使用各腿不同數量/價格與比例規則 | FR 開輪凍結數量比例，按價值權重計量；從 Open Episode 恢復 scale；無可靠比例不猜 1:1；USDT/USDC 只計名義不做 FX | 已有對應行爲，但尚未完成 Astro FR 全分支差分 replay。名義收益不等於換匯後的實際收益。S/R |
| 日誌 | 策略/交易/倉位更新路徑直接有 console/logger 調用 | 正常 prepare/place 期間不格式化/排隊日誌；返回後一次 try_send，滿隊列可丟批；日誌保留 3 天 | arbitern 避免日誌進入關鍵執行等待；代價是不能依賴日誌作爲完整交易事實，必須看賬本。S，日誌與執行合同檢查 |
| 重啓 | 保存卡片配置/持倉、pending JSON，啓動 reconcile | 恢復控制配置、賬戶事實與賬本；動態目標、Closing、Intent、組合鎖不持久化；FR 比例另有恢復 | arbitern 少熱路徑存儲，但沒有“發出後斷電”的原 pending 恢復。Astro 有恢復入口卻存在下述 key/未決丟棄限制，也不是 exactly-once。R/S |
| 人工處理 | resetPosition、force/重發相關分支可改變卡片內部狀態 | 平倉改目標爲 0/reduce-only，仍走正常 IOC/補倉；更換腿需舊/新腿歸零且無 pending | arbitern 不把點按鈕等同於成交；目前沒有 Astro 全套人工重置內部卡片賬的等價能力。身份不可恢復導致的 pending 需要專項操作設計，不能隨便清標記。S |

## 4. 已復現的關鍵例子

### 4.1 累倉與重啓：這是當前業務語義，不是測試失敗

合成兩腿各持 1，最大倉位 10；A bid/ask=99/100，B bid/ask=101/102；開倉閾值 200bps，平倉閾值 0。

- 盤口開倉價差約 99.50bps，低於開倉閾值。
- arbitern 非階梯 `Accumulating` 返回目標 **10**，仍可繼續累倉。
- 同一盤口 `Closing` 返回 **0**。
- 將 phase 清空來模擬普通循環重建，非零持倉使目標重新變成 **10**。

[R] `accumulation_survives_entry_retreat_but_closing_latch_does_not_survive_reconstruction`。這是公開生產決策函數測試；沒有真的殺生產進程。應用調用點爲 `hedging_runtime.rs` 的 `position_ladder` / 普通循環分支。實際重啓還要經過賬戶就緒、pending/平衡、模式時效、產品規則等檢查，測試不聲稱重啓必定立即成交。風險是失去“已經決定平完”的內存意圖；應先明確想要的業務語義，再決定是否改變合同。

### 4.2 IOC 零成交：恢復策略與訂單類型組合的成本

IOC 可以合法終止且成交爲 0。Mirror 當前只把**正成交終態**或**完整成交 ACK**作爲 settle 依據，零成交終態仍保留 pending；單腿未知可到時救援一次，兩腿未知或耗盡停止自動重發。

[R/S] `astro_zero_fill_retains_retry_and_late_original_report_cannot_clear_replacement`、repair recovery 測試。故“借鑑 Astro 超時救援”不等於“IOC 拒絕後立刻進入下一次正常機會”。相較市場單更常見的 IOC 零成交是否導致明顯停機率，本次沒有實盤統計；行爲本身已經確認。

### 4.3 Astro pending 的恢復邊界

`utils/pending-orders.compositeKey` 使用 pairId/type/coin，不含 exchange 或 isBuyEx。同卡片、同幣、兩條 F 腿寫入時，後寫記錄覆蓋前寫；活躍進程的 TradeData reqIdMap 是另一份狀態，**本結論僅針對持久 pending 表，不能說兩條實時訂單都被覆蓋**。

另在 `reconcilePendingOrders` 中，unknown exchange 刪除記錄，無憑據保留；成功查單流程存在 `PENDING dropped (status unresolved)` 分支。故 JSON 存在不能證明未知單必定可靠恢復。[S] 函數偏移 `1718–1805`，並以原模塊離線檢查驗證 key 行爲。

## 5. Adapter 審計發現與影響分級

這裏的優先級用於後續修正排序，不是已發生損失的結論。詳細字段證據見執行清單；沒有把不支持的協議能力猜成可修復 bug。

1. **P1：OKX Swap 數量單位跨層不一致。** 執行 submit/query 已按 `ctVal` 在基礎幣與張數間轉換，但賬戶 REST/WS 的 pos、訂單/成交 sz/accFillSz/fillSz、公共 BBO size 和 lot/min/max 規則仍保留張數，裝配到 Mirror/Store 之間沒有補轉換層。乘數 0.01 時，同一 20 張賬戶倉位可被讀成 20，而執行查詢得到 0.2；影響倉位平衡、定量和收益事實。真實 parser 測試與執行層非 1 乘數測試分別驗證了兩種輸出，詳情及[官方協議](https://www.okx.com/docs-v5/en/)依據見[數量單位複覈](account-units.md)。同根因檢查確認 Gate 普通 Futures 有換算；Gate CrossEx 官方數量本來是基礎幣、Kraken 當前 PF 範圍也未證實同類缺陷，不能機械補乘數。
2. **P1：Kraken Spot 的生產 client ID 必然超過本地上限。** `apps/arb-engine/src/runtime_support.rs:34` 爲正常/修復統一生成 `q` + 22 hex（23 字符）；`crates/adapters/kraken/src/execution/shared/order.rs:298` 在發送前拒絕超過 18 字符，Spot wrapper 不轉換 ID。因此當前生產形狀的 Kraken Spot 訂單在 Adapter 本地失敗。Spot prepare 是 no-op，檢查發生在兩腿併發 submit 階段，對側仍可能成交；默認補缺失腿繼續生成相同長度，無法靠重試解決。實際損失未測/未發生證據，本地不可提交的路徑已確認。這個問題比下述恢復延遲優先。離線測試 `runtime_length_client_id_is_rejected_before_kraken_spot_http` 調用真實 Spot Adapter，確認返回長度錯誤；假密鑰確保即使該 guard 移除也會在簽名階段失敗，不訪問交易所。Kraken 官方還支持 UUID 格式，但當前 `q`+22 hex 既非 UUID，也超過自由文本上限，參見[官方 client ID 規則](https://docs.kraken.com/api/blog/cl-ord-id/)。
3. **Hyperliquid Spot/Futures 的 client ID 表示不一致：已復現早到回報的關聯延遲。** submit 將內部 ID 映射爲 wire cloid，私有流返回 wire cloid；早於 ACK、或 ACK 丟失而還沒綁定 venue ID 的終態，不能僅憑原始 ID 匹配；完整成交 ACK 可直接 settle，但部分成交 ACK 不會回放先到的終態。REST 按 cloid 查詢仍可救援，因此不是所有 Hyperliquid 成交都失聯。共享賬戶/執行路徑同時影響兩個產品。新增 Mirror 場景同時驗證 WS→部分 ACK 和部分 ACK→WS：前者需要後續 query 確認，後者立即關聯；見 [身份複覈](hyperliquid-identity.md)。
4. **股票與 CrossEx dust 的恢復身份限制。** Binance Stock/Gate Stock query 依賴 venue ID；CrossEx Futures `closePosition` 分支不發送普通 `text`。若響應丟失，只持有本地 client ID 不保證能查詢原單。應區分“未知並停住”與“確認未成交”，並按真實端點能力設計恢復；不能直接猜測補一個字段交易所就支持。
5. **Kraken Futures 零即時成交 ACK 的狀態分類。** 當前 parser 將 placed 但無正 EXECUTION amount 歸 Rejected。泛接口 GTC/PostOnly 的 resting 接受會被誤報；生產正常計劃是 IOC，所以不能把該發現寫成生產都在使用 GTC。已發出 Rejected 仍保留 pending，未發現因此直接回滾成未下單。
6. **150ms 不保證輪詢時延。** 掃描器每輪等待有限併發執行全部返回；網絡慢時下一輪被推遲。當前代碼已有說明，不是新發現的死鎖。需先做多賬戶延遲測試，再決定是否有必要改變調度，不據靜態代碼臆造吞吐數字。

## 6. 方法優劣與建議順序

**建議保留 arbitern 的分層與核心事實模型。** 精確賬戶產品鍵、Decimal、完整盤口、雙腿準備、獨立補倉、訂單身份匹配、不可變賬本與純內存熱路徑是合理組合。沒有證據支持爲“像 Astro”而把它們退回交易所腳本和共享可變全局狀態。

下一步按真實影響排序：先統一 OKX Swap 數量合同、修復 Kraken Spot client ID 契約衝突並補同類產品迴歸，再處理 Hyperliquid 早到回報的身份關聯；然後明確非階梯累倉/平倉重啓語義和零成交 pending 是否符合實際運營需求；再考慮內置強平前風控、用戶單筆上限、持久恢復。這些屬於業務合同決策，本次沒有擅自修改。單筆上限曾由用戶主動移除，報告只說明它與 Astro 的取捨，不建議未經確認恢復舊字段。

不要照搬 Astro pending key、重啓未決丟棄、強制 12/100 次重發。雙方採用新 client ID 重發都可能重複成交；“查詢未找到”也不是原訂單絕不成交的證明。當前最多兩次是取捨，不是冪等保障。

## 7. 驗證結果與復跑

- 最終 `scripts/check.sh`：**935 passed、0 failed、23 ignored**；執行合同、fmt、workspace Clippy `-D warnings` 通過，退出碼 0。基線爲 929 項通過，本次新增 5 個 Engine 場景和 1 個 Kraken Spot 復現；新增項已包含在 935 中。
- 單獨運行 `cargo test -p arb-engine-core --test astro_comparison_audit`：**5 passed**；該測試的 Clippy `-D warnings` 通過。
- 子審計單獨運行 Hyperliquid 59 passed、Kraken 原基線 32 passed/1 ignored；它們已經包含在 workspace 929 項中，不重複相加。新增 Kraken Spot 復現後，Kraken 爲 33 passed/1 ignored。
- Astro 原字節碼檢查：**11/11 passed**，結果見 [原模塊運行記錄](astro-offline-results.txt)，腳本爲 [astro-offline.cjs](astro-offline.cjs)。該項只證明選中純函數的實際行爲，不證明完整應用可運行或實盤一致。

```bash
# arbitern，無憑據，不運行 ignored 聯網/賬戶測試
scripts/check.sh
cargo test -p arb-engine-core --test astro_comparison_audit

# Astro，須自備與發佈包匹配的 Node v23.11.1；不自動下載、不安裝依賴
/path/to/node-v23.11.1/bin/node docs/audits/2026-09-17-astro-comparison/astro-offline.cjs

# 靜態反彙編：只產生 wrapper，不調用 Astro 模塊入口
ASTRO_NODE=/path/to/node-v23.11.1/bin/node python3 docs/audits/2026-09-17-astro-comparison/dump.py \
  SourceCode/astro/releases/v1.8.16/extracted/astro-core/src/strategy-FF.jsc > /tmp/astro-ff.txt
python3 docs/audits/2026-09-17-astro-comparison/readable.py /tmp/astro-ff.txt
```

原始 `.jsc` 不修改、不提交；[astro-sha256.txt](astro-sha256.txt) 固定審計輸入。disassembler 依賴這個版本的 V8 調試指令，輸出不是可重新編譯源碼。原模塊離線 harness 對依賴做定向模擬，不是任意不可信代碼的安全沙箱。

## 8. 尚未驗證與驗收上限

本次沒有執行：真實下單/撤單、帶倉重啓、實際斷網與丟 ACK、真實交易所查詢時效、所有 Astro 策略端到端差分回放、歷史賬本到真實資金賬戶的逐筆覈對、性能/收益回測、前端完整流程複測。23 個 ignored 用例不算通過。

尤其無法從離線檢查回答：哪一個系統淨利潤更高、實際少多少毫秒、漏多少機會、在所有交易所哪個更安全。需要固定同一錄製行情與賬戶事件序列、同一費用和成交模型，再分別做回放；真實協議行爲還需每個產品在隔離賬戶驗收。當前報告足以指出代碼語義差異與已證實的缺口，不能代替上述實盤驗收。

## 9. 關鍵定位入口

| 結論 | arbitern 生產入口 / 驗證 | Astro 靜態入口 / 原模塊驗證 |
|---|---|---|
| 事件和 freshness | `market_ingestor.rs`、`market_change.rs`、`tick_store.rs`、`trading_mode.rs::freshness_uses_astro_cadence_bands_and_mode_multipliers` | `strategy-queue` 的 makeKey/processQueue/enqueueStrategyEvent；`strategy-utils::areBooksFresh`，原模塊用例 1–6 |
| 累倉、定量、重建 | `hedging_runtime.rs:1270`、`hedging_strategy.rs::decide_spread_threshold_cycle`、`position_ladder.rs`；新增 audit 用例 | `strategy-FF::calculateFF/openTrade/closeTrade`、`strategy-utils::properCount`，原模塊用例 7–8 |
| 雙腿準備與獨立補倉 | `position_convergence.rs::execute_pair/submit_decision`、`repair_runtime.rs::run/scan_once/query_pending_orders`；`failed_opening_prepare_blocks_both_normal_pair_orders` 及 workflow | `trade/trade-data`、`trade/_order-check`、`strategy-FF::futureTradeChecker`；靜態覈對，不聲稱完整動態執行 |
| Intent 與私有流順序 | `account_mirror.rs::begin_order_intent/apply_order_frame/acknowledge_order/prune_covered_intents`；已有 Astro identity 測試與新增 Hyperliquid 場景 | `utils/pending-orders`，原模塊用例 9–10；`monitor/terminal-order-utils` 用例 11 |
| 賬戶歸屬與收益 | `sqlite/src/lib.rs::ensure_active_legs_available`、`episode.rs::ambiguous_fill_is_archived_without_episode_scale_or_forced_reduction`、FR scale restore 測試、`ledger.rs` | `database/api::updateCoinPairPosition/resetPosition/calculateAndRecordProfit`、`calc-funding-fee`；靜態覈對，未跑兩系統完整賬本差分 |
| 風險 | `account_risk.rs` 模塊邊界、`hedging_runtime.rs` 內置循環與 Formula 分支、`episode.rs` ADL projection | `strategy-FF::mmrForbidOpenTrade/liqForbidOpenTrade`、calculateFF 的 MMR_FORCE_REDUCE/LIQ_FORCE_REDUCE 分支 |

新增測試中包含“確認當前缺陷/取捨存在”的斷言；測試通過不代表這些缺陷已修復。修復後需要相應改爲目標行爲斷言。
