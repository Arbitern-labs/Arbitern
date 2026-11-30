# 不可變事實賬本

## 顯式開發重置例外

交易所頁的「全部平倉並重置」在全賬戶清理確認成功且所有數據庫寫入任務退出後，調用 `reset_trading_state`。該維護事務臨時移除不可刪除觸發器、刪除交易事實和衍生狀態，並在同一事務恢復觸發器；事務失敗整體回滾。正常賬本追加／不可修改語義不變。它清除歷史而非遷移舊輪次，保留賬戶及策略等配置，Hedging 停用並清零，重啓後所有內存分賬從空賬本開始。

## 目標與當前邊界

本模塊把訂單、成交、費用、資金和賬戶校正記錄爲只追加事實，並保持六邊形依賴方向：

```text
Domain: LedgerEvent / 12 kinds
                  │
Engine: LedgerService（消費、補拉、恢復、重放、審計）
                  │
Ports: PersistencePort
                  │
Adapters: SqlitePersistenceAdapter ｜ future PostgreSQL adapter
```

SQLite 實現、恢復/重放/審計 API 與確定性測試已經存在。`apps/arb-engine` 已選擇 `SqlitePersistenceAdapter`，數據庫位於受保護控制目錄的 `ledger.sqlite3`；單一消費者按“先把每筆實時 Fill 發佈到 `ExchangeEventHub`，再由 `LedgerService` 持久化，最後由 `EpisodeProjector` 投影”的順序處理 AccountMirror 的實時 Order/Fill/Funding。全局 Fill 流與 Episode 歸屬彼此獨立，因此沒有 Hedging、重複 Fill 或單條持久化/投影失敗都不會讓 Fill 從 arbitern 風格實時流消失。控制 API/PWA 可讀取最新 200 條持久事實，也可查詢 Episode 彙總及 scoped fills/fundings。HedgingRuntime 的生產倉位收斂會產生訂單事實；20 個賬戶產品的權威歷史補拉由 `ExecutionHistoryResolverPort` 裝配，EpisodeReconciler 通過重疊窗口和穩定原生 ID 冪等補寫後原子重建 Closed。Position/Balance 繼續作爲 AccountMirror 的權威賬戶快照；賬戶數量變化另存 PositionSnapshot 檢查點供資金費時點核對，不冒充成交。

同一個 SQLite Adapter 還實現獨立的 `PairCatalogStatePort`、`ControlStatePort`、`EpisodeStatePort`、`NotificationStatePort`、`AccessTokenStatePort` 與 `OperatorLogStatePort`。這些實現按 Port 分佈在 `pair_catalog`、`control`、`episode`、`notification`、`access_token`、`operator_log` 和 `ledger` 模塊中，但仍共享唯一的 `SqlitePersistenceAdapter`、連接初始化與事務輔助函數，不形成第二套數據庫生命週期。幣對目錄狀態保存公開產品的上次成功條目；控制狀態保存機會/策略兼容定義、刪除 tombstone、Strategy/Metric/Threshold/Hedging 配置和執行設置。生產 HedgingRuntime 只在啓動或控制面同步時讀取這些配置，動態 Formula 目標與 Adjustment 不再逐 Tick 寫入 SQLite，Tick→place 也不調用任何狀態 Port。Episode 狀態保存聚合與輪次內 Fill/Funding；Liquidation/ADL 在成交事實落庫後以共享內存目標爲基準寫冪等風險減倉檢查點，並立即覆蓋同一運行快照。Operator 狀態保存通知、訪問令牌摘要和結構化運行日誌。數據庫仍服務控制面與後臺事實投影，但不屬於交易熱路徑；訂單已提交而成交事實尚未落庫時發生斷電/崩潰不在本系統恢復合同內。

雙腿價差歷史進一步使用獨立 `SpreadHistoryPort` 與 `control/spread-history.sqlite3`，不寫入主賬本文件。該庫只保存明確監控和 active Hedging 的 owner→組合映射、真實 1 分鐘雙方向 OHLC、每桶收盤 BBO、桶內高低點完整 BBO 及閾值越線關鍵點；更大週期查詢時從基礎桶重聚合並選取週期內最後一份收盤 BBO。升級時已有桶用時間更晚的高/低點真實 BBO 兼容填充代表價格。升級前的 `spread_buckets` 保持爲只讀語義的 legacy 5 分鐘來源，只參加 5 分鐘及以上查詢；新樣本寫入 `spread_buckets_1m`，1 分鐘查詢不會回填舊數據。兩表與關鍵點每小時按 30 天保留期清理；四張表各有一個只按時間的索引供清理使用，避免按時間刪除時全表掃描、長時間持有寫鎖導致樣本寫入報 `database is locked`。另有隻含 OHLC 的小時彙總表 `spread_buckets_1h`：每個樣本寫 1 分鐘桶時同步摺疊進對應小時，升級後首次打開時從已有 1 分鐘桶與 legacy 5 分鐘桶一次性回填（同一小時有新 1 分鐘數據時不計 legacy），只服務畫線輕量查詢的整小時週期；按整小時隨同一保留期清理，顯式清理一併刪除。刪除監控/Hedging 不級聯刪除歷史，只有設置頁的顯式清理操作會刪除桶與關鍵點並回收該獨立庫空間。

## 事實模型

每個 `LedgerEvent` 都有調用方提供的穩定 `event_id`、業務發生時間 `occurred_at_ns`、接收/記錄時間 `recorded_at_ns`、來源和規範化事實 payload。調用方提供時間與 ID，使歷史補拉和崩潰重試可復現，不依賴數據庫生成業務身份。

同一資金費結算從 REST 或 WS 到達時，Adapter 必須輸出同一 `payment_id`；賬本和 Episode 複用現有冪等身份，`source` 差異不產生新到賬，金額等事實衝突仍報錯。具體交易所映射見[賬戶契約](./account-convergence.md)。歷史錯誤身份經權威接口覈對後，只備份並校正重複的 Episode 投影及資金費聚合；不可變 `ledger_events` 保留原始記錄，不能通過刪除事實、僞造反向到賬或金額/時間近似合併來掩蓋歷史錯誤。

| Kind | 內容 |
|---|---|
| Order Intent | 策略、賬戶、方向、數量、價格、TIF、客戶端訂單號 |
| Order Request | 交給 Adapter 的完整 `SubmitOrder`、請求 ID 和 attempt |
| Exchange Acknowledgement | 交易所訂單號、客戶端訂單號、即時成交量 |
| Order State | 權威狀態、請求/成交量、均價、來源版本、可選 liquidation/ADL cause |
| Fill | 原生成交 ID、訂單 ID、signed quantity、價格和流動性角色 |
| Fee | 獨立費用行；可關聯訂單與成交 |
| Funding | 原生 payment ID、資產和 signed amount |
| Borrow/Repay | 借入或歸還的原生交易 ID、資產和正數數量 |
| Interest | 利息 ID、資產和 signed amount |
| Balance Adjustment | 非其他事實類型表達的權威餘額增減與原因 |
| Position Snapshot | 一個 `AccountPosition` 的權威時點快照 |

金額、價格和數量繼續使用 `Decimal` 字符串序列化；SQLite 不存 Rust 內存佈局。

## SQLite Schema 與不可變性

`ledger_events` 使用單調 `sequence` 排序，另外保存可索引的 venue/account/market/instrument/order/fill/client-order 字段和完整 JSON payload。數據庫還維護：

- `PRIMARY KEY (venue, account_id, order_id)` 的訂單身份表；
- `PRIMARY KEY (venue, account_id, fill_id)` 的成交身份表；
- Exchange Acknowledgement 的 `(venue, account_id, market_type, instrument, order_id)` partial unique index；
- Fill 的 `(venue, account_id, market_type, instrument, fill_id)` partial unique index；
- replay window、order audit、fill audit 和 client-order audit 索引；
- 對事件表與身份表的 `BEFORE UPDATE/DELETE` 拒絕觸發器。

此外，schema v10 的 `pair_catalog_entries` 表按統一 identity 保存幣對完整 JSON、可搜索名稱和刷新時間；刷新只執行 upsert，不根據單次響應缺失刪除舊行。控制表保存兼容 pair definition/target、`pair_definition_tombstones`、arbitern 風格 Strategy/Metric/Threshold/Hedging/Adjustment/執行設置和強制減倉冪等鍵。`hedgings.id` 是不可變內部引用，獨立 `display_name` 可由控制面重命名；舊庫啓動時增加該列並以原 ID 回填，不重寫 Episode、Adjustment 或交易事實。刪除監控在一個 `BEGIN IMMEDIATE` 事務中清理可變 target/definition，並 upsert tombstone；啓動固定監控沒有 definition 行，也用同一 tombstone 阻止重啓復活。Episode 表包含 `episodes`、`episode_fills`、`episode_fundings`；Operator 表包含 `notifications`、`access_tokens`、`logs`。日誌按 `(timestamp DESC,id DESC)` 建索引，支持六級篩選、複合遊標；運行時每 5 秒批寫、每批最多 200 條，每小時刪除 3 天前記錄。`episodes_hedging_open` 保證每個 Hedging 最多一個 Open 輪次，允許上一輪 Settling 與下一輪 Open 並存，腿級事實按 `(episode_id, leg, external_id)` 唯一。訪問令牌只保存 SHA-256 摘要，通知的 `config_json` 則包含服務商祕密配置的明文 JSON。舊數據庫可能保留不再被代碼讀取的 `sessions` 遺留表，本次移除不會執行破壞性 `DROP TABLE`。不可變觸發器只約束事實/身份表，不阻止這些業務狀態表按各 Port 契約更新或清理日誌。

## Episode 投影與生命週期

`EpisodeProjector` 只消費已經成功寫入不可變賬本的賬戶事實：

1. Order 事實緩存 `(account, market, instrument, order_id) → cause`，供隨後 Fill 判斷 Liquidation/ADL；
2. Fill 只有原始訂單歸屬明確時才創建或更新該卡片 Episode；卡片停用後仍接收原單成交，無歸屬的人工單/ADL 只歸檔；實時與歷史補拉共用同一身份規則；
3. 第一筆新 Fill 創建 Open Episode，後續 Fill/Funding 按腿級穩定 ID 冪等落表並在同一 SQLite 事務內摺疊 cashflow、fee、funding、basis、open/close/peak/scaled/count；fee 的收費爲負、返傭爲正，quote fee 只累計到 fee，不重複扣入 cashflow；只有 base-asset fee 的 quote 換算值會同時修正 cashflow 與實際 base 數量；
4. Liquidation/ADL 且成交方向確實降低該腿風險時，以該 Hedging 的共享內存目標爲基準，用獨立冪等事件降低 long quantity、清空 written notional，並把 `running` 改爲 `reduce-only`；short 腿按 scale 換算回 long quantity，持久化成功後立即覆蓋運行快照；
5. Funding 先取得持久賬單分配，只把本卡片份額歸入賬單時點的 Open/Settling Episode，並使用新鮮 LastPrice 完成 base→quote 換算；沒有可用價格時不僞造金額。

`EpisodeSettler` 每 2 秒檢查 Open Episode。目標優先讀取 `RuntimeHedgingStore` 中逐 Tick 更新的動態 Formula 結果，運行快照尚未恢復時纔回退持久配置；目標爲零（或已刪除）、無 pending Intent 且賬戶同步後兩腿自有分賬連續至少 5 秒低於 lot step/minNotional dust 後：沒有 Fill/Funding 的空輪次刪除，有事實的輪次寫入 close time 並進入 Settling。內置價差循環在此之前保持目標爲零；僅成功持久化輪次邊界後，Settler 才釋放共享內存開倉許可，讓後續行情 Tick 再開倉。啓動先從 Open Episode 恢復等待狀態，控制面重建不清除許可；無訂單歸屬證據的舊倉位不自動認領或僞造零倉結算。上一輪的 10 秒歷史重建不阻塞新一輪，遲到的舊成交按已持久化 close time 排除出新 Open，早於新輪 open time 的資金費也不會混入，仍由原輪次權威歷史回填。dust 使用與執行器相同的 arbitern 產品 capability：20 個產品中 Binance Futures、Aster Futures 和 Kraken Futures 減倉豁免 minNotional，其餘產品的 notional dust 依賴 TTL 有效 LastPrice。Open Episode funding 監督器每輪完成後 60 秒繼續運行，使用兩小時重疊窗口和賬單原生身份冪等補拉；空響應或單腿失敗不會阻擋後續輪詢，其他腿繼續。Settling 滿 10 秒後按精確賬戶產品補拉權威歷史、全量重算 Closed，失敗 30 秒重試。刪除卡片即用戶放棄跟進：Open funding 補拉和 Settling 歷史重建只處理控制狀態中仍存在的卡片，已刪除卡片的未完成輪次保持原狀、不再請求交易所；唯一例外是刪除前剛平完的輪次：進入 Settling 後 10 分鐘內仍照常補拉歷史並結算爲 Closed，避免平倉後立即刪卡丟失本輪利潤；PWA 僅在卡片仍有倉位時刪除前提示用戶自行處理。20 個產品的 `ExecutionHistoryPort` 均已裝配，分頁/時間切片和冪等邊界見 [arbitern 產品執行矩陣](./arbitern-execution-matrix.md)。

查詢層按 arbitern 公式投影收益：單腿已實現值爲 `cashFlow + basisNotional`，輪次淨收益爲兩腿已實現值加兩腿 fee 與 funding；任一參與字段缺失時結果保持缺數。PWA 直接從 Episode 公共 DTO 計算並展示這兩個值，不建立第二套持久化收益字段。

寫入使用 `BEGIN IMMEDIATE` 原子批次。重複分三類返回：`EventId`、`VenueOrderId`、`VenueFillId`。相同身份且歸一化事實字段相同由永久賬本返回冪等 `Duplicate`；採集來源與記錄時間採用首次寫入值，不參與歷史補拉和實時流之間的物質等價判斷。Fill 以及由同一原生 fill ID 拆出的 Fee 允許實時事件時間與歷史成交時間相差最多 1 秒，但數量、價格、費用資產和費用金額等事實字段仍嚴格一致；這覆蓋 Binance 私有流 envelope time 與 userTrades trade time 的正常差異，不吞掉費用衝突。實時與歷史重複 Fill 均繼續經過冪等歸屬投影，允許補齊曾經落庫但尚未投影的成交；不會重複增加倉位或收益。相同身份但事實字段不同返回 `Conflict`，不會像 arbitern 的 `ON CONFLICT DO NOTHING` 一樣靜默吞掉異載荷。

SQLite 連接啓用 WAL、5 秒 busy timeout 和 `NORMAL` synchronous；阻塞調用在 Tokio blocking pool 執行。數據庫文件、`-wal` 和 `-shm` 必須位於同一受保護目錄並一起備份/恢復。

## 卡片訂單隻讀查詢

`PersistencePort::hedging_orders(hedging, limit)` 按訂單意圖 payload 的 `ownership.hedging` 讀取最近的意圖（新的在前，limit 1..=500），併爲每條附同一賬戶、同一 client order id 的最新 `order_state`。它只服務控制檯的訂單列表展示，不參與執行、恢復或 Episode 歸屬。

## 消費與歷史補拉

`AccountRuntimeSystem` 的單消費者接收 AccountMirror 有界事實隊列。每筆 Fill 先發布到無界 `ExchangeEventHub`，隨後逐條調用 `LedgerService::persist_account_fact`，成功後再調用 `EpisodeProjector::observe`；Fill 中的 fee 會同步拆成獨立 Fee 事實。單條持久化或 Episode 投影失敗按 arbitern Guardian 語義記錄並隔離，消費者繼續處理下一條事實，不能因爲一條壞事實關閉全部賬戶運行時。退出時先等待 AccountSupervisor 停止生產，再關閉 Receiver 並排空已經提交的 Order/Fill/Funding。

`backfill_execution_history` 對 `ExecutionHistoryPort` 的 Fill 和 Funding 分別按 cursor 拉到窗口耗盡：

1. 拒絕賬戶、產品、instrument 或時間超出請求窗口的 Adapter 返回值；
2. 每頁以一個 SQLite 事務寫入；
3. 檢測重複 cursor，避免無限循環；
4. 報告頁數、原生事實數、插入數與重複數。

訂單狀態事實的 event ID 由訂單號、交易所版本、狀態、觀察時間和累計成交量組成；同一毫秒內同狀態的多條部分成交回報（Binance 常見）因累計成交量不同而各自落賬，完全相同的回報仍按同 ID 去重。

當前沒有獨立 checkpoint 表。恢復方式是重新提交明確的 inclusive-exclusive 時間窗口；穩定原生 ID 與自然鍵負責去重。調用方可採用 arbitern 的重疊窗口經驗（例如從上次成功時間之前一小段重新拉），但重疊大小屬於各 Venue history 保留期與分頁語義，不在通用 Port 中猜測。

## 重啓恢復、窗口重放與審計

- `recover_account` 返回賬本最高 sequence、尚無終態的訂單鏈和每個 PositionKey 的最新 Position Snapshot；這是不可變事實的重啓材料，不是 AccountMirror 的 live pending/補倉 claim 狀態。訂單無終態時仍必須按[訂單執行契約](./order-execution.md)通過 `OrderRecoveryPort` 查詢，禁止盲目重試；當前應用不會把 Astro pending 自動重新接管爲新的補倉任務。
- `recent(limit)` 按發生時間與 sequence 倒序返回最新事實，當前控制 API 固定讀取最多 200 條。
- `replay` 強制 account、inclusive-exclusive 納秒窗口、最大 10,000 條 limit 和可選 kind/after-sequence，按插入 sequence 穩定返回；分頁調用使用上一頁最後 sequence。
- `audit_order` 可按 venue order ID 或 client order ID 返回 Intent → Request → Acknowledgement → State → Fill → Fee 的實際已記錄鏈。
- `audit_fill` 按 `(venue, account, fill_id)` 返回 Fill 及關聯 Fee。

恢復出的 Position Snapshot 是啓動讀模型材料，不取代交易所最終權威。AccountSupervisor 仍必須先取得 REST full-set，再啓用交易循環。

## PostgreSQL 擴展邊界

`PersistencePort` 不暴露 rusqlite 類型。PostgreSQL Adapter 需要保持相同的 append outcome、自然鍵、異載荷 conflict、穩定 sequence、時間窗口和恢復/審計語義；當前倉庫沒有 PostgreSQL 實現，不得把“Port 可實現”描述成“已支持 PostgreSQL 運行”。

## 參考實現差異

arbitern 0.0.80 的 `fills`/`fundings` 採用腿級穩定身份和衝突忽略，Episode 關閉前補拉成交/資金費並按時間與 ID 重算；資金費補拉使用重疊窗口。本項目復現 Episode 的摺疊和狀態語義，但繼續保留更嚴格的永久事實賬本：arbitern 沒有同樣的 Intent/Request/Acknowledgement/Order State 不可變鏈，也會清理舊輪次事實。

reference-tools 的交易所接口可把成交拆成 base/quote/fee 資產變化，並提供 funding/lending history 歸一化；其快照使用瀏覽器端 PGlite/Drizzle runtime，沒有發現業務賬本 schema、恢復、replay 或審計實現。本實現只借鑑事實拆分和歷史重疊思路，不復制其數據庫邊界。

參考證據位於相鄰分析倉庫：

- `SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js`：Episode fold、Open/Settling/Closed、歷史補拉和通知運行時的當前業務基線；
- `arbitern-bot-analysis/sources/reference-tools/666d6a73/assets/database-CA9NgQtK.js` 與 `components-DkYP2Doc.js`。

## 卡片倉位與資金費分配（2026-09-21）

`OrderIntentFact.ownership` 保存原始卡片、兩腿、A/B、開平、scale 和基幣。Engine 的 `StrategyPositions` 複用 Domain 的 Episode 成本計算，在內存按卡片及原始交易腿投影數量與成本；同訂單累計成交與逐筆 Fill 取已知累計量，不重複相加，只有確實掌握均價時纔給出成本。Fill 補齊後使用實際數量、價格與基幣手續費重算。賬戶快照從不覆蓋分賬，頁面同時給出賬戶數量、分賬合計和未分配差額。

Tick→place 只安裝內存歸屬和事實；現有賬戶事實消費者在後臺 150ms 刷新與事實消費前寫入賬本。啓動先回放歸屬、ACK、訂單狀態、Fill、PositionSnapshot、FundingAllocation，再恢復原始未決 client ID 並補齊 Episode 投影。後臺歷史拉取覆蓋未決或缺少原始 Fill 的已知訂單。此實現不增加熱路徑持久預寫，因此發單後但歸屬尚未落庫即斷電的窗口仍不在恢復合同內，不能據賬戶總量自動認領舊倉位。

資金費繼續使用交易所真實賬單，未採用 Astro 費率估算。按賬單時間前的賬戶數量檢查點與各卡片原始 Fill 份額分配，生成不可變 `FundingAllocationFact`：各卡片金額加未分配金額必須精確等於原始賬單；完整分配時尾項吸收十進制舍入餘量。賬戶有額外庫存時保留未分配份額；雙向混持、賬戶數量不足、缺少歷史檢查點或已知成交歷史尚未補齊時不猜測分配。每次分配修訂以同一原始賬單的完整份額和遞增 revision 追加到賬本（舊記錄默認爲 0），原始賬單和舊分攤不可修改。遲到歸屬補齊後重新按賬單時點計算；金額守恆且實際份額變化才追加 revision，相同賬單重複到達不增記。零份額保留在修訂中，以便撤回過期的歸屬。Episode 只能消費自身最新份額。

啓動先完整回放訂單、成交、倉位和分攤修訂，再重新覈對分攤並投影；60 秒資金費後臺也覈對已經保存的賬單，包含 Closed 輪次，不依賴重新下單或再次收到該賬單。EpisodeFunding 按原生賬單與輪次/腿的穩定身份保存最新 revision，替換舊投影並在同一事務重算資金費總額；舊版/重複通知不得覆蓋新版，狀態、成交和其他損益不變。分攤落賬成功但投影失敗時，後臺或重啓會冪等補投影。Settling 的最終重建若落後於庫中資金費 revision，放棄本輪寫入並重試，避免覆蓋剛修正的份額。

ACK 與 Fill 自然身份均按 `venue + account + market_type + instrument + 原生 ID` 隔離。賬戶保證金、餘額、槓桿和風險仍共享；分賬不意味着交易所建立了獨立倉位。沒有歸屬證據的外部成交和舊倉位保留原始事實與未分配差額，不按比例強扣任一卡片。
