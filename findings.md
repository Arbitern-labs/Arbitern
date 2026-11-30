# Findings: arbitern 0.0.80 嚴格業務語義移植

> 狀態說明（2026-08-28）：本文保留參考實現取證與階段性結論，不是現行生產合同。其中關於 `product scope`、全市場 slow lane、“賬戶產品擁有公共行情”和“500ms Executor/倉位收斂”的方案均已被後續產品決策明確取消，不代表當前生產行爲。當前公共行情只服務 configured/watched 明確 instrument，PairCatalog 獨立刷新且不產生 Tick；當前唯一強制交易流程見[策略消費與目標倉位收斂契約](./docs/strategy-consumption.md)，禁止從本文件恢復舊定時正常下單邏輯。

## Binance Stock execution audit (2026-08-22)
- arbitern 的 Binance Stock 是唯一需要“10 次/200ms 輪詢超時後撤單，再進行第二輪 10 次/200ms 確認”的產品；現有 `ArbiternConfirmationMode::PollOrder` 只覆蓋第一輪，因此需要一個專用確認模式，不能在 Adapter 內假裝普通輪詢。
- Binance Stock 下單前必須加載股票規則和交易時段；只有 `BUY_SELL` 且當前時段被規則允許時可交易。請求語義爲 `LIMIT + DAY + USDC + MAIN + tokenize=false`，盤中使用 `RTH`，盤前/盤後使用 `EXTENDED`。
- Binance Stock 成交確認同時讀取最近 5 分鐘的歷史訂單和當前掛單：仍在掛單或歷史無記錄時繼續等待；歷史 `filledQty=0` 是終態拒絕；正成交量纔算成功。
- 私有端點精確爲 `/sapi/v1/equity/order/place`、`/cancel`、`/open-orders`、`/history`、`/sapi/v1/equity/trade/history`；公開規則端點解碼爲 `/bapi/equity/v2/public/equity/symbol/get-exchange-info`，日曆爲 `/bapi/equity/v1/public/equity/calendar/periods`。
- arbitern 創建 Binance Stock 產品時先要求 `openOrders` 成功，再併發加載規則與日曆；規則/日曆每 5 分鐘刷新，訂單歷史/掛單每 3 秒刷新。當前 Rust 可在初始化執行同樣門禁，並在下單/確認時即時讀取掛單，保留相同拒絕語義且不引入新的後臺管線。
- `OrderExecutionError` 已能區分 venue 終態拒絕與不確定狀態；新增確認模式應只在第一輪“仍未終態”的超時分支撤單，查詢本身報錯或已出現零成交終態時直接傳播，和 arbitern 的 `OrderConfirmationTimedOut` catch 範圍一致。
- 公開日曆 schema 的 `currentPhase` 枚舉包含 `MARKET_CLOSED`、隔夜三階段、`PRE_MARKET`、`MARKET_OPEN`、`POST_MARKET`；arbitern 映射只有 `MARKET_OPEN→RTH`、盤前/盤後→`EXTENDED`，其餘雖可因 `overnight` 規則判爲允許，但請求階段值退回 `24H`。
- 解碼再次確認下單常量爲 `LIMIT`、`DAY`、`MAIN`、`tokenize=false`，訂單確認只把 `filledQty>0` 視爲成功；Gate Stock 的 long-only 日訂單檢查可作爲領域驗證形狀參考，但 Binance Stock 必須保留自己的交易時段與撤單恢復語義。
- 現有 Binance Stock 公共行情代碼已經解析 `data.syms`、`tr/os/es/fe` 相關規則端點，可在私有下單 Adapter 複用同一協議字段，但不能複用行情 Adapter 的生命週期來代替賬戶產品初始化。
- 記錄一次無副作用補丁失敗：首次追加本節時誤按 `# Findings` 匹配，實際標題帶任務後綴；已讀取準確標題後重試。
- Binance Stock 首次編譯暴露 `url::form_urlencoded::Serializer` 被 async future 保留到 `.await`，導致 future 非 `Send`；已把序列化收縮到同步 helper，並讓 GET 直接使用已簽名 URL。修復補丁首次因 `cargo fmt` 改變換行上下文未命中，讀取精確範圍後重試。

## Strategy-to-Episode vertical audit (2026-08-22)
- 用戶要求的完成邊界是主要後端全鏈路與 arbitern 0.0.80 對齊；賬戶保存/初始化已經驗收，但不能代表整個目標完成。明確排除 MCP、登錄驗證碼/配對，以及本項目已確認的逐 Tick + 每腿 TTL 調度差異。
- 當前項目狀態仍明確返回 `trading_ready=false` 和 blocker `account_binding_and_execution_not_wired`。`HedgingRuntime` 只生成/持久化 strategist quantity 與 Adjustment；`PositionConvergenceExecutor`、23 個產品級 Order/Recovery Adapter 和 `ExecutionHistoryPort` 類型雖存在，但 Hedging 兩腿到賬戶運行時/訂單 Adapter 的生產組合、Indeterminate 恢復、Settling 後 history 補拉與 Closed 重算都未裝配。
- 因此本輪必須審計的是一條真實縱向路徑：Strategy/Hedging 保存 → 逐 Tick strategist → account-bound long/short effective positions → 500ms 雙腿 prepare/place → Order/Fill/Funding durable facts → Episode Open/Settling → 10 秒 authoritative history → Closed。任何斷點都要用代碼裝配與測試判定，而不是類或 trait 數量判定。
- `HedgingRuntime` 已按 Hedging leg 的交易所 UID 從 `AccountMirror` 讀取 long/short 倉位供公式使用；賬戶從未完成權威同步時返回未知，已同步但無持倉行時才構造權威零值。這說明賬戶綁定的讀取語義已有一半，但 worker 在寫入 `HedgingTargetUpdate` 後結束，沒有把同一 Hedging 交給 500ms executor。
- `PositionConvergenceExecutor` 當前只在單元測試中被構造。它已實現雙腿 prepare 門禁、併發 place 和 Indeterminate intent 保留，但 `plan_leg` 對所有訂單無條件應用 `min_notional`；arbitern 證據明確只要求 opening 滿足 minNotional，closing/reduce 仍應允許按交易所減倉規則執行。該實現即使未來直接裝配也會阻塞小殘倉收斂，不能原樣宣稱對齊。
- `OrderPreparationPort` 是獨立出站契約，賬戶產品運行時當前只裝配 Snapshot/Private Stream；尚未看到任何生產 registry 把 Hedging leg 同時解析爲 preparation、execution、recovery/history 四類能力。下一步必須以實際實現和 composition root 證明能力矩陣，而不是從訂單文件數量推斷。
- arbitern executor 直接證據位於 pretty bundle `88830–88970`。其 `prepare` 只接收 opening plan；closing plan 不調用 prepare。任一盤口不新鮮或 opening prepare 失敗後，帶 `opening=true` 的訂單會被抑制，但 closing plan 仍可進入 place。因此此前文檔裏的“任一失敗兩腿都不 place”不精確，正確風險語義是“禁止在不完整前置條件下擴大風險，但不阻止可執行減倉”。
- arbitern closing dust 判定精確爲：數量小於 lotSize 時不下單；若該市場未聲明 `reduceExemptMinNotional`，closing 仍受 minNotional；聲明該能力的市場允許小於 minNotional 的減倉。該 capability 是 arbitern 市場 bit `32`，不能簡化成“所有 closing 都忽略 minNotional”。Rust `InstrumentMetadata` 目前沒有該字段，`plan_leg` 無法表達產品級差異。
- 全倉檢索確認 `OrderPreparationPort` 只有 Engine 測試 Mock 實現，所有生產訂單 Adapter 都沒有實現該 Port。這不是 composition root 漏一根線而已；需先按 arbitern 的各產品 `prepare` 路徑建立產品能力/適配器矩陣，再決定 no-op 與真實賬戶配置檢查，不能給所有交易所統一注入空實現。
- arbitern Episode 直接證據位於 bundle `89180–89570`。主 Settler 週期是 2000ms，不是現有 Rust/文檔寫的 500ms；歸零確認仍爲 5 秒，Open→Settling 後等待 10 秒，終局失敗按 30 秒退避。Rust 當前只實現 Open→Settling，並以 500ms 調度。
- arbitern 另有獨立的“開放 Episode 資金費記賬”任務：啓動等 10 秒後每 60 秒運行，對 Open episodes 每腿回看最近已知 funding 或 openTime，最多向前 2 小時補拉；新事實落庫後只摺疊仍爲 Open 的 Episode。當前 Rust 只有實時 Funding 投影和通用 `LedgerService::backfill_execution_history` 庫函數，沒有該生產 runtime。
- Phase 37 複覈確認：`ExecutionHistoryPort` 在生產 Adapter 中仍然沒有任何實現，倉庫唯一實現位於 SQLite 單元測試；`LedgerService::backfill_execution_history` 已具備穩定 cursor 去重和不可變 Ledger 寫入，但沒有賬戶產品 registry 或運行任務調用。
- 當前 `EpisodeSettler` 仍只列 Open 並推進到 Settling，註釋也明確終局留給尚不存在的 history reconciliation service；生產調度仍爲 500ms，而 arbitern 主 Settler 是 2000ms。SQLite `close_episode` 只用兩個末價對當前聚合調用 `Episode::close`，沒有清空後按權威歷史重建的接口。
- Domain 的 `ExecutionHistoryQuery/Page` 與 `TradeFill/FundingPayment` 已足以承載 arbitern 產品歷史；Episode 聚合器也已實現填充、資金費、base-fee、scale、basis 和末價殘差摺疊。缺口集中在三處：20 產品 History Adapter、賬戶綁定 History registry、以及能夠原子替換 Settling Episode 事件/聚合的持久化 finalize 操作。
- `EpisodeStatePort` 目前只允許向 Open episode 追加，`close_episode` 只接末價；要避免 Settling 期間繼續摺疊舊投影，正確邊界是新增一個原子 finalize 操作：僅接受同一 Settling episode 的完整權威 fills/fundings，事務內替換事件並寫入已重建的 Closed 聚合。
- arbitern 歷史 fill 自帶 `reason`，而 Rust `TradeFill` 當前沒有原因字段，僅依賴進程內 `order_causes` Map；重啓後的權威歷史會丟失 liquidation/ADL 原因。全倉只有 12 處 `TradeFill` 構造，擴展 Domain 字段並逐 Adapter 映射是可控的，不能用默認 Regular 掩蓋。
- 生產賬戶運行時目前只維護 `AccountExecutionRegistry`，並在首次快照成功後註冊、生命週期結束時註銷；同一生命週期可擴爲統一的 account-product capabilities，給 Episode reconciler 解析 HistoryPort，避免另建按 Venue 的全局憑據表。
- 產品 runtime 的賬戶 Adapter 與 order Adapter 當前是兩個獨立實例；History 更貼近 arbitern product 的 place/fills/fundings 對象，適合與 order Adapter 共用憑據與產品初始化後裝入 `AccountExecutionPorts`，但必須先爲每個產品顯式實現 `ExecutionHistoryPort`，不能用空 blanket implementation 掩蓋 Futures funding。
- 已確定 atomic finalization 的 Port/SQLite 事務邊界：僅當前狀態仍爲 Settling 且 episode immutable identity/closeTime 未改變時，事務內刪除舊投影事件、插入完整權威 fills/fundings、更新 Closed aggregate；重複事件或身份漂移使整個事務回滾。
- `PairCatalogStore::entries()` 可支持 arbitern 對非本幣/計價幣手續費與 funding asset 的同 Venue 換算路徑；先用 fill own price 換 base fee，其他資產再找相同 quote 的交易對並讀新鮮 LastPrice，找不到時終局應 Blocked 而不是把金額寫 null 後關賬。
- 終局可在 Engine 新增獨立 `EpisodeReconciler`，通過 `ExecutionHistoryResolverPort` 按精確 AccountScope+MarketType 獲取產品 History；這樣 Engine 不依賴 Apps registry 實現，Apps 只提供可替換 Port。`EpisodeSettler` 繼續負責 Open→Settling，調度統一改 2 秒。
- 現有 SQLite Episode 集成測試先走增量 Open 投影再 `close_episode`；需增加一條專門測試證明 finalize 會替換舊事件而不是疊加，並拒絕對非 Settling episode 寫終局。
- `docs/arbitern-execution-matrix.md` 的“當前差異”仍停留在執行遷移前，已與剛完成的 20 產品路由事實衝突；Phase 37/38 必須更新，不可把過期文檔繼續當現狀。
- arbitern 源碼的 20 產品 `fills/fundings` 位置已完整定位在 79753–86823 各產品塊；11 個 Spot/Stock funding 明確爲空，9 個 Futures 均有產品級 funding history。下一步按這些直接證據建立 history 能力矩陣。
- arbitern 終局調度精確複覈：主 settler 每 2000ms 掃 Open/Settling；Open 歸零持續 5000ms 後轉 Settling，等待 10000ms 再終局對賬；單個 Settling 失敗後 30000ms 才重試。Rust 需要把當前 500ms 調度改爲 2000ms，並在同一 service 中持有 zero/retry 時間表。
- arbitern finalization 先爲兩腿分別補拉 `[openTime, closeTime]` fills/fundings，再爲窗口內缺失 scale 的 fill 回填 Hedging scale；之後讀取全量事件，按 `timestamp → id.length → id` 穩定排序，補齊 fee/funding quote，計算 base-fee 與存檔殘量 cash flow，最後一次寫 Closed 全聚合。
- 開放 Episode funding 任務啓動延遲 10 秒、每 60 秒被調度，但內部以小時編號去重，實際每小時至多執行一次；每腿起點爲 `max(openTime, latestFundingTimestamp - 2h)`，插入新 funding 後僅當 Episode 仍爲 Open 才增量摺疊。本項目必須保留這個小時門控，而不是誤寫成每分鐘重複拉取。
- arbitern 的金額統一用 1e-9、half-from-zero 定格；Rust 使用 `Decimal` 保存外部精度，Episode fold 尚未在每一步顯式定格。若最終 aggregate 測試暴露差異，應在 Domain accounting helper 內集中量化，不能讓各 Adapter 自行 round。
- 現有私有流已經在 OKX、Hyperliquid、Kraken Futures、Bitget、Gate order、Bybit order、Binance/Aster client-id 中識別 liquidation/ADL；把 `cause` 固化進 `TradeFill` 可直接複用這些已解析變量。Gate/Bybit fill 函數需沿用同幀 order 的 cause，普通 Spot 路徑則明確 Regular。
- arbitern 終局對賬不是僅把 Episode 狀態改成 Closed：逐腿補拉 openTime..closeTime 的 fills/fundings、補齊缺失 scale、把費用/資金費換算 quote、按穩定順序全量 fold、處理存檔成交量殘差的 basis cash flow，最後一次寫入 Closed 的全部 cashflow/basis/fee/funding/open/close/peak/scaled/count 字段。當前 `EpisodeStatePort`/Settler 尚無對應 finalize/rebuild 組合。
- arbitern 20 個市場的靜態 capability 表位於 bundle `46890–47240`。原始 JavaScript 中 `!0=true`、`!1=false`；逐項複覈確認 Binance Futures、Aster Futures 和 Kraken Futures 聲明 `reduceExemptMinNotional=true`，其餘 17 個產品爲 false。Rust `EpisodeSettler` 原先按 MarketType 把所有衍生品和 Stock 當豁免，屬於已確認錯誤。
- Hedging insert 當前 API 在落庫前強制要求公開目錄存在且本地已保存、啓用、未禁用的賬戶存在；arbitern handler 沒有這兩個同步存在性門禁，只做 Leg 結構、市場能力、同 pair 禁止、strategy/params 和活躍腿唯一性校驗。Rust 還只把 `Spot` 判爲不可做空，因而錯誤允許 Stock/CrossEx Spot 做空。需要用 arbitern 的 20 產品 capability 表統一校驗，而不是繼續堆 MarketType 特判。
- 適合先落地的縱向切片是“arbitern 產品能力作爲單一事實源”：Domain 提供 20 產品的 trade/reduce capability，Hedging insert、Executor opening/closing 和 Episode dust 共用；這能同時消除三處已證實偏差，且不改變逐 Tick/TTL 約束。

## Account create parity audit (2026-08-21)
- arbitern `accounts` 主鍵是 `(id, venue)`，`alias` 有全局唯一索引；`account.add` 先執行 Venue `create()`，用返回的交易所 `id` 落庫，用戶輸入只進入 `alias`。重複憑據由 `(id, venue)` 衝突表現爲 `created:false`，重複別名單獨報 `AccountAliasTaken`。當前 Rust 把用戶別名同時當穩定 ID、交易所 account_id 和 Mirror key，確屬未對齊。
- arbitern Gate `create()` 併發探測標準合約、現貨、Stock 與 CrossEx；標準未開通的指定 `USER_NOT_FOUND`/403 與 CrossEx `REQUEST_FORBIDDEN` 軟失敗。CrossEx 返回一個錢包但包含兩個市場（CrossEx Futures/Spot），並與標準 Gate Futures/Spot/Stock 同屬一個 Gate 賬戶。倉庫當前 `(Venue, MarketType)` 無法同時表達 Gate 標準 Futures 與 Gate CrossEx Futures/Spot，必須增加可區分的 MarketType 或等價產品 ID，不能只把 `GateCrossEx` Venue 改名合併。
- 當前 Rust Store schema v2 把 `account_id` 同時用於用戶顯示名、stable hash、AAD、RuntimeAccount/Mirror key；準確遷移需要 schema v3 的 `exchange_account_id + alias`，AAD 綁定 `(venue, exchange_account_id, local stable id)`，併爲 v2 用現有別名作爲臨時 exchange ID 做兼容升級。新賬戶在交易所發現成功後纔會寫入真實 UID。
- 當前 Gate crate 已有標準 Futures/Spot 與 CrossEx Futures/Spot 賬戶 Adapter，但 Gate Stock 只有公共行情 Adapter，沒有賬戶快照/私有流 Adapter。`MarketType` 也只有通用 Futures/Spot/Stock，尚無 CrossEx 兩種產品判別項；實現 arbitern 同賬戶五個 enabled markets 需要新增 `CrossExFutures`、`CrossExSpot` 兩個 MarketType，並把舊 `Venue::GateCrossEx + Futures/Spot` 遷移到 `Venue::Gate + CrossExFutures/CrossExSpot`。
- arbitern Gate Stock 使用同一簽名 Gate client 的 `userAssets`、`/stock/positions`、active/history orders；Gate `create()` 只用 `userAssets.user_exists` 判斷 Stock 是否開通，並把 `userAssets.equity` 作爲錢包權益。Rust 需要補 GateStockAccountAdapter；arbitern 對該產品沒有持續私有 WS 訂閱，而是週期性賬戶/訂單讀取，因此本項目可用 AccountSupervisor 的 REST snapshot/reconcile 保持相同行爲，不能編造股票私有流。
- arbitern Gate unified mode 隻影響標準 Futures/Spot 在 UI 中合併成一個錢包，不改變 enabled market 集合；本項目賬戶視圖目前沒有 wallet 分組模型，因此產品發現必須對齊，錢包展示差異應在 API DTO 中明確補齊或記錄爲仍未完成，不能以 enabled_markets 代替 wallets 聲稱完全對齊。
- 本地 arbitern 分析文檔已交叉確認：Gate CrossEx 的 market ID 獨立但 venue 與標準 Gate 共享，一個 Gate 賬戶行同時承載 Futures、Spot、Stock、CrossEx Futures、CrossEx Spot；0.0.72 數據遷移會把舊 `gate-crossex` 賬戶併入 `gate`。這不是可選重構，而是 arbitern 已驗證的正式升級語義。
- arbitern 字符串表已解碼確認 Gate Stock 端點：`GET /stock/users/assets`、`GET /stock/positions`、`GET /stock/orders`、`GET /stock/orders/history`；未開通提示也逐字指向 `/stock/users/assets.user_exists=false`。賬戶運行時每 30 秒對賬 positions、每 3 秒輪詢訂單/成交、每 5 分鐘刷新股票元數據，無私有 WS。
- arbitern Gate `create()` 的產品枚舉已解碼爲 `GateFutures`、`GateSpot`、`GateStock`、`GateCrossExFutures`、`GateCrossExSpot`，CrossEx 兩項是同一“跨所賬戶”錢包。Rust 的目標集合和運行時路由必須精確保留這五項。
- 爲避免把現有公共行情管線大範圍改寫成第三套結構，賬戶層可新增 `CrossExFutures/CrossExSpot` MarketType 作爲 arbitern 獨立 market ID；`NewAccount::route` 在 Gate 邏輯賬戶 fan-out 時將這兩項橋接到現有 GateCrossEx 協議 Adapter。這樣 API/存儲/啓用集合與 arbitern 五產品一致，同時保留 Adapter 外部協議隔離，後續再把公共 Venue 遺留枚舉收縮爲兼容判別項。
- Gate Stock 可仿照現有 Binance Stock：AccountSnapshotPort 讀取簽名 REST 並把 `/stock/positions` 映射爲 Stock 持倉；AccountEventStreamPort 不編造 WS，只在取消前駐留。arbitern 的 3 秒訂單輪詢屬於 Fill/Order recovery 能力，完整對齊還需相應 ExecutionHistory/Order adapter，而不僅是餘額快照。
- 進一步審計發現 arbitern 0.0.80 還正式註冊 Aster Futures/Spot：憑據是 `apiPrivateKey`，`create()` 由私鑰派生交易所賬戶地址，先驗證 Aster Futures balance，再返回 Futures/Spot 兩個錢包。當前倉庫沒有 Aster Venue/crate；因此“賬戶鏈路 100% arbitern 對齊”的完成條件必須包含 Aster，而不能只消除已記錄的 Gate/UID 兩項差異。
- Rust AccountMirror/Ledger 的 `AccountScope.account_id` 本來就是交易事實的權威賬戶鍵；v3 後應填 `exchange_account_id`。用戶 alias 只留在 AccountView/配置 UI，不進入持倉、成交或 Hedging leg 匹配，正好與 arbitern 的 id/alias 分工一致。
- PWA 的策略賬戶選擇項來自後端 `AccountRouteView.account.account_id`，該字段應繼續表示交易所 UID；設置頁的 `AccountView` 則改爲展示/編輯 `alias` 並只把 UID 作爲只讀診斷信息。這樣策略腿不會因用戶重命名賬戶而失效。
- 主程序當前註釋寫“每次啓動重新探測”，實際只從 Store 解密後直接 register。爲了讓 v2 存量賬戶獲得真實 UID，v3 需要持久化內部 `identity_verified` 標記，並在啓動註冊運行時前只對遷移記錄執行一次 Venue `create()` 等價發現；網絡失敗保留賬戶並報告，不阻止進程啓動。
- arbitern `account.add`（bundle `88090` 附近）先執行 Venue `create()`；每個 wallet equity 最多等待 5 秒，失敗只返回 `equity:null`，仍按 `create()` 返回的 wallets 生成 `enabledMarkets` 並保存。現有 Rust `create_account` 在落盤前串行執行全部產品 `fetch_snapshot`，任一失敗拒絕整個賬戶，是已確認的保存語義偏差。
- arbitern Binance `create()`（`65711` 附近）先讀 Spot account UID 與 `account/info`。Portfolio Margin 直接返回 Futures + Spot + Stock；普通賬戶只用 `apiRestrictions.enableFutures` 和 `enableSpotAndMarginTrading` 決定 Futures/Spot，並始終保留 Stock。arbitern schema 雖解碼 `enableMargin`，但沒有發現 Cross Margin，也不讀取/強制 `ipRestrict`、提現或劃轉字段。現有 Rust 額外發現 Cross Margin，並把 IP 白名單/提現/劃轉做成保存硬門禁。
- arbitern Bybit `create()`（`66977` 附近）只調用 `/v5/user/query-api`；`readOnly=0` 且 Derivatives/Contract 非空時發現 Futures，Spot 非空時發現 Spot。它不調用 `/v5/spot-margin-trade/state`，也不發現 Cross Margin。現有 Rust 無條件調用該額外端點，任一拒絕會讓本來可用的賬戶保存失敗。
- arbitern OKX `create()`（`70562` 附近）只讀取 `/api/v5/account/config` 的 `uid/acctLv/posMode/perm`，要求 `perm` 包含 trade；始終發現 Spot，`acctLv != 1` 時另發現 Futures。它不讀取 `enableSpotBorrow`，不把 Spot 改寫成 Cross Margin。現有 Rust 強制解析該額外字段並可能只返回 Cross Margin。
- arbitern Bitget `create()`（`66479` 附近）Classic 讀取 v2 account info 的 `coow/stow`，UTA 讀取 v3 account info 的 `uta_trade`；均只映射 Futures/Spot。現有 Rust主映射基本一致，額外 cross 字段未被控制層使用。
- arbitern Gate `create()`（`68109` 附近）用同一 Gate key 同時探測標準 Futures、Spot、Stock 與 CrossEx，產品未開通的指定 403/USER_NOT_FOUND 分支軟失敗；CrossEx 已併入 Gate Venue。當前倉庫把 Gate CrossEx 保留爲獨立兼容 Venue，且額外暴露 Cross Margin/Swap/USDM 同義路由，這是產品拓撲差異，需在不破壞舊狀態的前提下收緊新發現語義。
- arbitern Hyperliquid `create()`（`69085` 附近）與當前剛修復邏輯一致：agent 解析 owner，missing 作爲直籤候選繼續，校驗可選 subAccount、agent 有效期或直籤餘額。
- arbitern Kraken `create()`（`69645` 附近）同時驗證 Spot balances 與 Futures executions(count=1)，以 Futures `accountUid` 爲邏輯 ID，固定發現 Futures/Spot；當前 Rust 目標路徑一致，仍需 fixture 固定錯誤分支。
- 當前運行 API 中現有 Bybit 賬戶的 Futures/Spot 快照均能持續成功；兩個 Binance 賬戶的 Spot/Stock/USDM/Cross Margin 快照也在成功。說明運行時 Adapter 不是整體不可用，主要缺陷集中在保存前發現/硬門禁與 arbitern 不一致，以及私有流反覆重連的獨立健康問題。

## arbitern 0.0.80 已確認事實
- 權威可讀構建產物：`SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js`；這是 Bun bundle，不是原始 TypeScript，但後端 schema、RPC、遷移和運行循環可恢復。
- Strategy 是返回雙腿合計目標名義價值的數值表達式資源，不是全局 entry/exit threshold 狀態機。
- Hedging 當前行包含 `long`、`short`、`scale`、`quantity`、`notional`、`status`、`strategy`、`params`、`created_at`；兩腿都綁定 account。
- Hedging status 爲 `disabled`、`reduce-only`、`running`；運行中的調倉器每秒只處理 `running`。
- Threshold 是用於機會過濾和通知的布爾表達式資源，與 Strategy 分離。
- 調倉器用 `priceSum = long.last + short.last * scale` 將目標名義價值換算爲 long-leg quantity，並根據共同 lot step、最小名義價值和價格漂移閾值決定是否落庫。
- Adjustment audit 保存 `hedging`、`strategy|null`、`expression`、`notional`、`quantity`、`timestamp`；`strategy=null` 表示價格漂移觸發。
- 機會/策略使用對稱價差：`open = 2*(short.bid-long.ask)/(long.ask+short.bid)`，`close = 2*(short.ask-long.bid)/(long.bid+short.ask)`。
- 內置策略至少包含 `none`（手動目標名義價值）與 `spread-grid`（開平價差、當前倉位、網格間隔和最大名義價值組成的單表達式）。
- 0.0.80 遷移明確選擇“舊開倉/平倉規則整表清空，不做語義遷移”，證明新的單 expression Strategy 不是舊閾值模型的兼容外殼。
- `none` 的表達式 AST 是 `{"param":0}`；內置 `spread-grid` 公式以對稱 open/close spread、兩腿實際 position notional、四個參數槽位和 `snap/min/max` 組成。
- arbitern 0.0.80 的結構化日誌表精確爲 `id/timestamp/level/message/cause`，索引按 `timestamp DESC, id DESC`；等級固定 Fatal/Error/Warn/Info/Debug/Trace，持久化值爲小寫。
- arbitern logger 每 5 秒刷新、單批最多 200 條；後臺每小時刪除 30 天前記錄。`log.list` 按等級篩選，以 `(timestamp,id)` 複合遊標倒序分頁並用 `limit+1` 判定下一頁。
- arbitern `episode.list` 的輸入精確包含 search、statuses、hedging、cursor、limit；數據庫順序爲 `openTime DESC,id ASC`，cursor 是 `(openTime,id)`，仍以 `limit+1` 判定下一頁。
- arbitern `hedging/episode.fills` 與 `.fundings` 共用腿級查詢：順序爲 `timestamp DESC,leg ASC,id ASC`，cursor 爲三元組 `(timestamp,leg,id)`；Episode 路由把查詢限制在本輪次開閉時間窗。
- arbitern Adjustment 按 `timestamp DESC,id ASC` 和 `(timestamp,id)` 遊標分頁；Hedging 路由查詢全部該 Hedging 調倉，Episode 路由從上一輪 close（嚴格大於）裁到本輪 close/當前時間（小於等於）。
- 已覈對 0.0.80 的完整 RPC schema/handler，未發現獨立 statistics RPC；遷移註釋還明確刪除 fills/fundings 的 strategy 歸因列並說明該統計方向已決定不做。因此不能把自行設計的持久統計 read model 宣稱爲 arbitern 對等能力。
- 0.0.80 最終把內置 `spread-grid` 默認每格名義從 50 調爲 20、最大名義從 500 調爲 100；起始價差仍 1%，步長仍 0.5%。
- 活躍 Hedging 的 long/short 各有 partial unique index，`running`/`reduce-only` 時同一 leg 不得同時歸屬另一個活躍 Hedging。
- `market.opportunities` 是派生查詢：輸入 search、最多 16 個 metrics、sort expression、asc/desc、可選 boolean filter、underlyings、quotes、limit 和 groupLimit；沒有持久化“機會名稱”。
- Opportunity 先從所有啓用賬戶的 enabledMarkets 並集構造可交易 pair 組合；候選 long 必須可開多，候選 short 必須可開空，且通過同 underlying/name、quote/search/capability 過濾。組合生成後再按 filter AST、sort numeric AST 和 metrics AST 計算。
- `market.opportunities` 先按 `underlying:name` 分組，每組內部排序並截取 groupLimit，再按組首項排序並截取 limit；`group.opportunities` 只展開指定 underlying/name 的全部已排序組合。
- Opportunity expression context 固定 `states=null`、`params=null`；因此機會 filter/sort/metric 只依賴行情/time，不能偷讀賬戶倉位。Hedging list 的 metric context 才注入賬戶 position。
- `hedging.list` 以 search、strategy、statuses 和 metrics 分頁；`hedging.insert` 直接接收 long/short/scale/quantity/status/strategy/params，`hedging.update` 只改 id/scale/status/strategy/params。
- 0.0.80 的內置指標註冊表把 open/close/last/mark/index/premium/funding spread、倉位名義、淨偏離、強平風險和逐腿盤口成本表達成同一個表達式 AST；Threshold 複用 boolean AST 並帶可選 parameter/notify。
- 0.0.80 後期把實體名 hedge 統一爲 hedging、target 列改爲 quantity、multiplier 改爲 scale，並明確 quantity 單位是 long leg 合約張數、scale 是 short-leg quantity 比率。
- Public Hedging DTO 並不返回 internal `notional`/`keyword`：`id,long,short,scale,quantity,status,strategy,params,createdAt`。SQLite 行額外保存 nullable `notional` 和 keyword；說明 written notional 是 strategist 去抖內部狀態，不是用戶編輯目標字段。
- Leg 是 market/pair/account 的編碼值；arbitern API insert 的兩腿因此天然綁定賬戶，而非另存一組可選 account projection。
- Public Adjustment DTO 精確爲 `id,hedging,strategy|null,expression,notional,quantity,timestamp`。
- Public Episode DTO 精確暴露 status/openTime/closeTime、兩腿 cashFlow/basisNotional/baseFee/fee/funding、open/close/peak quantity/notional 和 count；short 另帶 scaled quantity 字段。
- Expression AST 支持數值/空值/變量、二元運算、三元、單目負號、函數；boolean AST 另支持數值比較、邏輯運算和 `!`。已確認函數集合爲 abs/min/max/snap/sign/sqrt/pow/exp/log。
- 市場能力是 product-level bitmask；arbitern 0.0.80 有 20 個 public market identifiers（含 Aster），Hedging 不能僅按 Venue 粗粒度校驗。
- Hedging 和 Episode 都有預計算的小寫 keyword 搜索鍵；列表不是把完整對象拉回前端再臨時篩選。
- arbitern 0.0.80 `hedging.list` 在 SQLite 內按 search/strategy/statuses 篩選，search 的 LIKE 模式顯式轉義 `%`、`_`、`\`，順序爲 `createdAt DESC,id ASC`；`hedging.get` 返回 nullable item，`episode.latest` 同 openTime 取 id 升序首項。
- arbitern 通用 `Uc` 遊標分頁的 limit schema 僅要求非負，沒有 100/200 查詢上限；日誌的 200 是批量落庫切片，不是查詢頁上限。`limit=0` 按 `Ny` 返回空 items 和 null cursor。
- arbitern `strategy.list` 不是裸數組：按 strategy id 升序，以 id 字符串爲遊標，支持 any/builtin/custom 來源篩選，並通過 Hedging 分組計數返回每條策略的 `attached`。
- Hedging insert/update 的已確認同步校驗：short market 必須支持 open-short；兩腿不得是同一 market+pair；strategy 必須存在；params 數量必須與 strategy slots 完全一致且不得含 null；目標狀態爲 running/reduce-only 時檢查任一輸入 leg 是否已被其他活躍 Hedging 佔用。
- Hedging update 不允許換腿或手工改 quantity；只改 scale/status/strategy/params，並無條件把 internal written notional 清空，使 strategist 下一輪按“策略變化”閾值重新計算。
- arbitern handler 本身沒有在 insert 時查詢賬戶存在性；Leg schema 保證 account 字段存在，賬戶/行情不可用由後續投影/執行健康鏈路處理。實現時不能憑直覺新增一個與 arbitern 不同的同步拒絕條件。
- `Lse` 只在 short leg 上檢查 open-short capability；long leg 可以是普通現貨或合約，只要不是與 short 完全同一個 market+pair。
- 最終 Adjustment schema 允許 `strategy` 爲 null，字段爲 id/hedging/strategy/expression/notional/quantity/timestamp；後期 schema 遷移同時給 Hedging 增加 nullable written notional。
- Metric 最終至少包含 id/name/short/note/expression/dimension/binding；Threshold 至少包含 id/name/note/expression/param，後續遷移增加 notify。
- arbitern 最早的 fills/carries 表有 episode 列，但 0.0.80 後續遷移刪除永久 episode 歸屬，查詢時按 Hedging/Episode 時間窗推導歸屬。
- 強平/ADL 成交會減少所屬 Hedging target quantity，並將 `running` 切換爲 `reduce-only`，避免執行器自動補回風險敞口。
- Executor 每 500ms 掃描 running/reduce-only Hedging：long delta=`quantity-actualLong`，short delta=`-quantity*scale-actualShort`；reduce-only 會丟棄任何擴大倉位的逐腿計劃。
- 每腿用當前 ask/bid 加減 5*tickSize 形成價格（arbitern 固定 5 tick；本項目按用戶明確要求保留默認 5 且可覆蓋），quantity 按 lotSize 朝零吸附；opening 需滿足 minNotional，closing 仍受 lotSize/市場 reduce 規則約束。
- 兩腿先併發 prepare；任一腿盤口過期或 prepare 失敗時，本輪兩腿都不 place。兩腿均可執行後再併發 place；這不是跨交易所原子提交。
- Guardian 收到屬於唯一活躍 Hedging 的第一筆新 Fill 時按 fill timestamp 創建 Open Episode；Fill/Funding 逐條摺疊更新 cash flow、basis、base fee、quote fee、open/close/peak/count。
- 當 Hedging quantity=0 且兩腿實際倉位都低於 lot/minNotional 殘量門檻，持續 5 秒後：若本輪沒有 Fill/Funding，刪除空 Episode；否則標爲 Settling，10 秒後補拉兩腿 fills/fundings 並重算爲 Closed。Settling 失敗按 30 秒退避重試。
- Fill/Funding 事實先以 leg+id 冪等落庫；晚於已關閉 episode replay watermark 的舊事實不會新開 Episode，也不會修改 target。
- 當前倉庫早期實現的 `entry_threshold_bps` / `exit_threshold_bps`、自動選擇較優方向和等量正負 target 並非 arbitern 0.0.80 語義，需要糾正。

## 當前倉庫差異
- `docs/project-status.md`、`docs/control-api.md`、`docs/strategy-consumption.md` 和架構圖仍把 PairStrategyWorker 的進/出場閾值、較優方向選擇與 revisioned PairTarget 描述爲已實現能力；這些描述只能代表當前代碼，不能代表 arbitern 兼容性。
- `crates/domain/src/control.rs` 將 Opportunity/Strategy 合併爲同一個 PairDefinition，並在 Strategy 上保存固定目標數量與 entry/exit bps；arbitern 則把 Opportunity 作爲派生查詢，把 Strategy/Threshold 作爲獨立表達式資源，把 Hedging 作爲賬戶綁定的持久狀態。
- `crates/ports/src/control_state.rs` 與 SQLite `pair_definitions`/`pair_targets` 因此也採用了錯誤的資源所有權，需要按新的 Domain/Port 契約遷移，不能只在 PWA 改字段。
- 可保留的基礎設施包括 TickStore + MarketChangeHub 的逐 tick 喚醒、同讀鎖雙腿 BBO、2 秒 TTL、AccountMirror、事實賬本和 SQLite adapter 外殼。
- 當前錯誤模型已經貫穿 `control.rs`、`ControlStatePort`、SQLite `pair_definitions/pair_targets`、PairStrategyWorker、ControlProjection、REST DTO、PWA contracts/forms、項目狀態和架構圖；正確遷移需要一次縱向契約替換。
- 當前 PairStrategyWorker 內置“preferred direction + entry/exit hysteresis + signed equal-size PairTarget”，而 arbitern 的方向由 Hedging long/short 身份固定，Strategy 只輸出總目標名義；必須保留 worker 的 tick/TTL 調度骨架但替換其業務狀態機。
- 當前 SQLite 賬本和控制狀態共用一個 adapter 文件；新 Hedging/Strategy/Adjustment 表可繼續屬於 `ControlStatePort`，Episode/Fill/Funding 歷史仍屬於事實/查詢端口，不應合併成一個巨型 Port。
- 原 PWA “運行日誌”只顯示瀏覽器內臨時記錄，不符合 arbitern：日誌必須由 App tracing 寫入 SQLite，再由受保護 API 返回；本輪已按獨立 OperatorLogStatePort 完成，不污染 ControlStatePort 或 Domain 的內向依賴。
- 原 Episode PWA 只拉最多 200 條後在瀏覽器本地搜索，fills/fundings 固定最多 1000 條，不能表達 arbitern 的完整歷史契約；本輪改爲 Port 後端篩選、複合遊標頁和逐頁加載。
- Adjustment 原接口固定返回最多 200 條且按 id 倒序，PWA 再截 20 條；本輪改爲 arbitern 的 id 升序複合遊標，並在 Episode 詳情展示本輪時間範圍內調倉。

## Pair catalog task (2026-08-19)
- 用戶明確要求爲每個交易所實現幣對目錄 Adapter，並讓 PWA 像 arbitern 一樣搜索後端緩存目錄。
- arbitern 0.0.72 的 `markets.pairs` 不按鍵實時請求交易所：各 active market 的 `pairs` stream 持續寫入進程內 `Map<market, Map<pairId, pair>>`；查詢只做 `trim + lowercase` 後匹配 `pair.name`/`pair.id`，再排序分頁。
- 當前倉庫 21 條 `MarketDataAdapter` 已支持運行期 `AdapterCommand::SetDesiredSubscriptions`，但 `RunningPipeline.command_tx` 只由 composition root 持有，Control API 僅接收靜態 `registered_markets`，因此任意目錄幣對要真正啓動監控還需共享動態訂閱協調器。
- 現有低頻 `InstrumentMetadata` 已包含 venue/market_type/instrument/base/quote/status 等統一字段，適合作爲 catalog item 的領域基礎；現有 Adapter 只爲已訂閱 instrument 拉 metadata，未維護全量 catalog。
- 目錄協議必須留在各交易所 crate；同一交易所可共享無狀態 HTTP/解析能力，但不同 MarketType 的 catalog 結果與動態訂閱集合保持隔離。
- 僅新增搜索 API 不足：Control API 的 `resolve_leg`、TickStore/MarketChangeHub allow-list 與 pipeline desired subscriptions 都必須支持新幣對，否則 UI 會展示不可啓動的虛假選項。
- 已定位現有官方 catalog 端點/解析基礎：Binance `exchangeInfo`（spot/fapi/dapi，stock 由 fapi product type 篩選）、OKX `public/instruments`、Bybit `instruments-info`、Bitget v3 `market/instruments`、Gate contracts/currency_pairs/stock/crossex、Hyperliquid `metaAndAssetCtxs`/`spotMetaAndAssetCtxs`、Kraken Futures instruments/Spot AssetPairs。
- 現有 Adapter 多數已具備“爲單個訂閱從完整響應中取 metadata”的 parser；目錄實現應複用並提升這些無狀態解析器，避免另寫協議或把 JSON 解析放進 arb-engine。
- 當前 `RunningPipeline` 已保存每條產品管線的 `command_tx`，但 `start_all_pipelines` 返回後才啓動 Control API，且 Control API 只拿靜態 registered market；裝配順序和 ownership 需要調整爲先啓動管線/構造 coordinator，再把 coordinator 注入 Control API。
- 八個 Venue 目錄實現現已落在七個交易所 crate 內；Gate 與 Gate CrossEx 共用 crate 但各自實現獨立 `PairCatalogPort`，目錄刷新失敗可按 Venue 保留舊快照。
- Bybit 目錄遵循 `nextPageCursor` 分頁；其他當前端點返回完整集合或當前受支持範圍。所有解析只接納交易所標記爲可交易/在線且未退市的產品。

## Initial repository facts
- `docs/project-status.md` 明確當前只有 `AccountEventStreamPort`，八 Venue 私有 WS Adapter 未實現。
- `AccountSupervisor` 已負責初始快照、週期 REST reconcile、1–30 秒私有流重連退避和獨立健康狀態。
- `AccountMirror` 已接收統一 `AccountEvent`，並將 Fill/Funding 放入有界事實隊列。
- 當前工作樹只有用戶對根 `AGENTS.md` 的未提交修改；不得覆蓋。
- adapters 局部規則要求產品級獨立生命週期，僅共享無狀態協議/可複用會話引擎；私有消息不得完整記錄。
- 倉庫按 7 個 Adapter crate 表達 8 個 Venue；第八個是 Gate CrossEx，和 Gate 共用 crate 但賬戶生命週期必須獨立。
- 現有 `AccountEvent` 只有 Position/Balance/Fill/Funding；訂單 open/partial/filled/cancelled、強平與 ADL 需要 Domain 增量類型，Mirror 目前也只保存倉位/餘額並轉發 Fill/Funding。
- `AccountSupervisor` 已在 Adapter 返回/異常時統一做 1/2/4/8/16/30 秒外層重連；Adapter 應負責單次已認證連接（含 token 獲取/續期、心跳和訂閱），避免再疊一層無界重連。
- 本機 `.` 下未發現目錄名或源碼引用爲 referencetools/arbiternbot 的獨立倉庫；項目文檔僅說明曾復刻 arbitern 0.0.72 的賬戶事實與 `lr` 行爲。
- Binance/OKX/Gate 已具備 WS 依賴；Bybit/Bitget/Hyperliquid/Kraken 清單目前缺對應私有 WS 運行所需的 `tokio-tungstenite`/`futures-util` 等依賴。

## Open questions to resolve from code/reference repos
- 八個 Venue 的精確枚舉及 26 個賬戶產品 Adapter 分佈。
- `AccountEvent` 能表達哪些訂單終態、強平/ADL/資金費語義，是否需要 Domain 擴展。
- referencetools、arbiternbot 在本機的位置與可複用協議/生命週期實現。
- 哪些 Venue 使用 ListenKey/token、哪些使用直連鑑權，以及續期責任邊界。
- 參考倉庫若不在本機，需要從公開代碼託管搜索可驗證來源；若爲私有倉庫則只能依據現有文檔和官方協議實現。

## Reference/source findings
- 公開搜索只找到 Arbitern Tools 使用手冊，未找到其交易所 Adapter 源碼，也未定位到用戶所指 arbiternbot 源碼；因此不能聲稱複製其私有實現。
- Arbitern Tools 文檔可驗證運行假設：Binance/OKX/Bitget 配置爲單向持倉；Bybit 使用統一賬戶；Kraken Spot 與 Futures 需要分別的 API key；Hyperliquid 查詢賬戶地址與 API wallet signer 需分離。這些與倉庫現有 REST Adapter 設計一致。
- 官方協議確認：OKX private WS 直連登錄並訂閱 account/positions/orders（fills 頻道受 VIP 限制，應從 orders 提取成交）；Bybit private WS 提供 wallet/position/order/execution；Bitget classic/private 提供 account/positions/orders，orders 同時覆蓋創建、部分/完全成交和撤單，並通過 system tradeSide 區分 liquidation/ADL。
- `OrderState` 已存在幷包含 Pending/Open/PartiallyFilled/Filled/Cancelled/Rejected/Expired，可複用；需要增加賬戶歸屬與觸發原因包裝，而非複製訂單狀態枚舉。
- 本地參考實際位於 `SourceCode/qqq-bot-analysis`：0.0.72 pretty bundle 與靜態分析，以及 `SourceCode/qqq-bot-analysis/sources/reference-tools/666d6a73` 前端構建快照。此前按目錄名搜索漏掉了嵌套路徑。
- arbitern 0.0.72 明確使用成交原因 `User | Liquidation | Adl | Other`；外部強平/ADL 成交會同步降低 hedge target，避免執行器立即補回。當前任務先在賬戶層保真保存 `AccountOrderCause`，策略 target 調整仍不應偷偷塞進 AccountMirror。
- arbitern 的 Binance 實現可驗證 `ACCOUNT_UPDATE`、`ORDER_TRADE_UPDATE`、Spot `executionReport`、listenKey start/keepalive 與 `listenKeyExpired` 處理；這支持當前按產品獨立 listenKey 生命週期的設計。
- 26 個產品矩陣已覈對爲 Binance 4、OKX 3、Bybit 4、Bitget 2、Gate 5、Gate CrossEx 4、Hyperliquid 2、Kraken 2。
- Kraken 官方當前把 `fundingRealisation`、`realizedFunding` 暴露在認證 Position History REST，而已覈對的 Futures 私有 WS feed 不提供等價到賬事實；因此不得從餘額/倉位差額猜測，當前明確保留給後續 `ExecutionHistoryPort`。
# arbitern 0.0.80 Aster 賬戶證據（2026-08-21）

- arbitern Venue 註冊表包含 Aster，產品固定爲 `aster-futures` 與 `aster-spot`；Aster 是八個邏輯 Venue 之一，Gate CrossEx 不是獨立賬戶 Venue。
- Aster credential schema 只有 `apiPrivateKey`，形狀爲 `0x` + 64 位十六進制；`create()` 從私鑰派生 Ethereum 地址作爲賬戶 `id`。
- Aster 私有 REST 簽名逐字語義：EIP-712 domain `AsterSignTransaction`/`1`、chainId `1666`、zero verifying contract；Message 類型爲 `Message(string msg)`。請求參數後追加 `signer`、單調微秒 `nonce`、65 字節 Ethereum signature。
- 保存門禁只請求 `GET https://fapi.asterdex.com/fapi/v3/balance`；成功後固定發現 Futures 與 Spot 兩個錢包，不先用 Spot `canTrade` 阻斷賬戶保存。
- Futures 私有端點使用 `https://fapi.asterdex.com`，Spot 使用 `https://sapi.asterdex.com`；listenKey 分別爲 `/fapi/v3/listenKey` 與 `/api/v3/listenKey`，WebSocket 分別爲 `wss://fstream.asterdex.com/ws/` 與 `wss://sstream.asterdex.com/ws/`，30 分鐘續期。

# arbitern 0.0.80 賬戶主鍵與兼容遷移結論（2026-08-21）

- arbitern 0.0.80 的 `accounts` 表聯合主鍵是 `(id, venue)`，其中 `id` 是 Venue `create()` 返回的交易所賬戶身份；alias 另有全局唯一索引。`account.add` 在發現身份後檢查 alias 或同一 `(id, venue)`，重複賬戶不會創建第二行。
- 本地早期 schema v3 曾缺少 `identity_verified` 字段。兼容語義必須是“待重新發現”，不能默認僞造爲已驗證；規範化寫回不改變密文 AAD，因此現有憑據可繼續通過 AES-GCM 認證。
- 舊記錄重新發現到已有 arbitern 聯合主鍵時，不得啓動第二個 AccountSupervisor。當前保留舊密文記錄供人工確認/刪除，API 返回 `pending_rediscovery`，PWA 以紅色狀態明確顯示；有效賬戶運行時不受影響。
- systemd 實測賬戶路由嚴格爲 20：Binance 3、OKX 2、Bybit 2、Bitget 2、Gate 5、Hyperliquid 2、Aster 2、Kraken 2。當前 2 個有效賬戶運行時均爲 running，1 箇舊重複記錄無運行時。

# arbitern 0.0.80 執行 capability 縱向修復結論（2026-08-22）

- 已把 arbitern 20 個賬戶產品的開多、開空和 `reduceExemptMinNotional` 固定爲 Domain 單一事實源；Gate 物理 CrossEx 兼容 Venue 只做同義映射，不新增第三套業務語義。
- 20 個產品中 Binance Futures、Aster Futures 和 Kraken Futures 的減倉豁免 minNotional；其他 Futures、所有 Spot/Stock/CrossEx 均不豁免。
- PositionConvergence 現在只對開倉計劃執行 prepare；任一開倉行情/規則阻塞或 prepare 失敗會抑制本輪全部開倉，但不阻斷同輪可執行減倉。開倉/減倉方向由 Hedging long/short 腿角色決定，不能只從持倉正負猜測。
- Hedging 創建不再額外要求本地賬戶或目錄在請求當刻存在，只驗證 arbitern 靜態產品能力、兩腿結構與可做空邊界；這與 arbitern insert handler 的同步校驗一致。
- Episode dust 與執行器共用同一產品 capability，糾正此前“所有衍生品/Stock 減倉都豁免 minNotional”的錯誤。
- 文檔中此前寫成 500ms EpisodeSettler 的內容已糾正爲 2 秒；arbitern 的 500ms 是 PositionConvergence Executor。Open Episode funding 每 60 秒回填、Settling 滿 10 秒全量重建 Closed 仍未裝配。

# arbitern 0.0.80 20 產品 prepare/place 取證（2026-08-22）

- 權威執行註冊表是 bundle `86824–86845`，精確爲 Binance Futures/Spot/Stock、Bybit Futures/Spot、Bitget Futures/Spot、Gate Futures/Spot/Stock、OKX Futures/Spot、Hyperliquid Futures/Spot、Aster Futures/Spot、Kraken Futures/Spot、Gate CrossEx Futures/Spot，共20 產品。
- 9 個 Futures 都有非空 prepare，但語義並不相同：Binance/Aster 用 leverage bracket；Bybit 先 pre-check agreement 再按賬戶模式設槓桿；Bitget Classic/UTA 各自選 tier 並設槓桿；Gate Futures 同時設 leverage 與 risk limit；OKX 按張數 tier 設槓桿；Hyperliquid 同時阻止 delisted/open-interest-cap 並設槓桿；Kraken 遇到用戶自定義 leverage preference 直接拒絕；Gate CrossEx 按 risk limit 設槓桿。
- 其餘 11 個 Spot/Stock 產品的 prepare 在 arbitern 中都是顯式 void；Stock 的品種/交易時段/暫停檢查發生在 place 內，不能移到 prepare 後改變減倉路徑。
- arbitern `Mr` 不把“已受理但成交量爲 0”當成 place 成功。直返交易所成交量的產品必須大於零；需查單的產品通過 `wl` 最多 10 次、每次 200ms 確認終態成交量。當前 Rust 多個 Adapter 返回 `immediately_filled=0` 即成功，已確認爲執行語義偏差。
- 完整矩陣和源碼行號已固定在 `docs/arbitern-execution-matrix.md`；後續實現需以該表爲驗收清單，不用現有 Adapter 文件數推斷對齊率。

# arbitern 賬戶綁定執行鏈修復結論（2026-08-22）

- 原 `OrderPreparationPort` 只接收訂單 delta，無法復現 arbitern 以 `abs(current position + delta) * price` 選擇風險檔位的語義；新增 `PrepareOrder.current_quantity` 後，當前倉位仍由 Engine 提供，交易所檔位協議仍由 Adapter 處理，未破壞六邊形邊界。
- arbitern 的產品實例同時擁有賬戶事實、prepare、place 和 query；Rust 對等實現採用 `(AccountScope, MarketType)` 註冊表。註冊時機必須晚於該產品首次權威快照，停止或替換賬戶時必須註銷，不能由 UI 健康文案推斷可交易。
- arbitern `Mr` 在 place 失敗或成交確認失敗時一律把樂觀 guard settle 爲 0；“Indeterminate 保留全部意圖”等待私有流的舊 Rust 語義與 arbitern 不一致，現已糾正爲一律回滾、後到私有事實再權威對賬。
- Hedging 執行必須同時解析 long/short 兩個賬戶產品端口；任一不存在時整輪不 place，不能因爲另一腿可下單就製造無對沖敞口。開倉 prepare 失敗仍允許同輪的風險減倉腿執行，這是 arbitern executor 的既有語義。

# arbitern Bitget Futures Classic/UTA 執行證據（2026-08-22）

- arbitern 用 `/api/v3/account/settings` 的 transition code 識別 Classic/UTA，不能把兩種賬戶合併成一條 v2 路徑。
- Classic 在 create 時分別用 `BTCUSDT + USDT-FUTURES` 和 `BTCPERP + USDC-FUTURES` 捕獲 `posMode`；symbol 以 `PERP` 結尾時歸 USDC-FUTURES，其餘歸 USDT-FUTURES。place 使用 v2，hedge mode 的 `side` 表達持倉角色、`tradeSide` 表達 open/close；one-way 才使用真實買賣方向和 `reduceOnly`。
- Classic prepare 用 `/api/v2/mix/market/query-position-lever` 的 `endUnit/leverage` 第一覆蓋檔位；crossed 或 one-way 只傳 `leverage`，isolated hedge 同傳 long/short leverage；錯誤碼 `40814` 與 arbitern 一致視爲無須改動。
- UTA 從 settings 捕獲全局 `holdMode` 和逐 symbol 的 `marginMode/leverage`；prepare 使用 `/api/v3/market/position-tier` 的 `maxTierValue/leverage`，place 使用 v3 的 `category/qty/marginMode/posSide|reduceOnly`，成交確認查 `/api/v3/trade/order-info`。
- 兩條路徑都以 `abs(current + signed delta) * price` 選檔，且都必須 PollOrder 確認正成交量，不能用 accepted order id 或 0 fill 作爲成功。

# arbitern Hyperliquid Futures/Spot 執行證據（2026-08-22）

- Futures 的資產索引不是單一 universe 下標：主 DEX 使用原下標，非主 DEX 使用 `110000 + (dexIndex - 1) * 10000 + universeOffset`；Spot 使用 `10000 + universe.index`。
- Futures prepare 讀取 margin table，以 projected notional 選擇最後一個 lowerBound 覆蓋檔位；open-interest-cap 產品拒絕開倉，isolated-only 固定 1 倍，否則按 arbitern 公式計算安全槓桿併發送 `updateLeverage`。
- 共享下單價格不是“精度不符即拒絕”，而是先按產品最大小數位，再按 5 位有效數字吸附；買單向上、賣單向下，避免方向錯誤。
- Futures 直返 `filled` 纔算成功；Spot prepare 明確爲空操作並複用同一 DirectResult 成交確認邊界。

# arbitern Aster Futures/Spot 執行證據（2026-08-22）

- 當前 Rust Aster crate 沒有任何 OrderPreparation/Execution/Recovery 實現，生產執行註冊表因此缺 Aster Futures/Spot 兩條路徑。
- Aster 私有請求必須繼續使用現有 EIP-712 `signer + monotonic nonce + signature` 查詢串；Futures 私有基址是 `fapi.asterdex.com`，Spot 是 `sapi.asterdex.com`。
- Futures 初始化讀取 position-side mode、account positions/leverage 與 leverage brackets；prepare 還需用公開 `leverageOiRemainingMap` 同時約束 projected notional 和本次 order notional，再選擇最高可用槓桿。
- Futures place 爲 LIMIT IOC + RESULT，直接要求 `executedQty > 0`；Spot prepare 是顯式 no-op，place 後通過同一路徑查單，最多 10 次、每次 200ms 確認正成交量。
- Aster Futures 選檔是雙重上限：`projected = abs(current + delta) * price` 必須不超過 bracket `notionalCap`，且 `order = abs(delta) * price` 必須不超過公開 BAPI 返回的同槓桿 `leverageOiRemainingMap`；滿足時取最高 `initialLeverage`。
- Futures 在 hedge mode 使用 `LONG/SHORT` positionSide 且不傳 reduceOnly；one-way 使用 `BOTH`，只有逆着腿角色的訂單傳 reduceOnly。下單字段固定 `LIMIT + IOC + RESULT`。
- Spot 產品創建還會讀取 `/api/v3/account` 並拒絕 `canTrade=false`；這不是賬戶保存前門禁，而是產品運行時初始化門禁。Spot 訂單受理後查單直到 `FILLED/CANCELED/REJECTED/EXPIRED`，終態零成交仍失敗。
- 0.0.80 字符串映射已用倉庫自帶 decoder 精確恢復：Futures `/fapi/v3/accountWithJoinMargin`、`/positionSide/dual`、`/leverageBracket`、`/positionRisk`、`/leverage`、`/order`；Spot `/api/v3/account`、`/api/v3/order`；公開 OI 端點爲 `https://www.asterdex.com/bapi/futures/v1/public/future/common/symbol/leverageoi/remaining`。
- arbitern Futures initialization 的槓桿緩存來自 `accountWithJoinMargin.positions`，position mode 來自 `positionSide/dual`，檔位來自 `leverageBracket`；這些是產品註冊前必需狀態，不得按需猜默認 one-way 或默認槓桿。
- arbitern 下單沒有主動構造客戶端訂單號字段；Rust 保留內部 `ClientOrderId` 作爲執行 guard 關聯，但不會額外向 Aster 發送 arbitern 未發送的 `newClientOrderId`。

# arbitern Binance/Gate Stock 執行證據（2026-08-22）

- 兩個 Stock 產品的 prepare 都是顯式 no-op；所有交易階段、品種可交易與暫停校驗都發生在 place 內，不能前移到 prepare 後阻斷同輪風險減倉。
- Binance Stock create 先要求 equity open-orders 接口可用，再加載 Equity API 的 product rules + calendar phase；place 同時檢查當前 phase/tradability、延長時段碎股能力和本地暫停集合。請求固定 `quoteAsset=USDC`、`LIMIT`、`DAY`、`walletType=MAIN`、`tokenize=false`，tradingSession 由 RTH/PRE/POST 映射爲 RTH/EXTENDED/CLOSED。
- Binance Stock place 只有響應 `status=S` 纔算受理；隨後用最近 5 分鐘訂單歷史 + 當前 open orders 合併判定，最多 10 次/200ms。首次超時會撤單並再做一輪同樣確認，終態零成交失敗。
- Gate Stock create 以 `/stock/users/assets.user_exists=true` 爲產品門禁；規則來自分頁 `/stock/symbols/detail`，可交易語義由 arbitern 的 `Jxt` 映射決定。place 拒絕不可交易或暫停 symbol，請求固定 `side=2/1`、`price_type=market`、`trading_session=regular`、`time_in_force=day`，隨後用 active orders + history order 查單確認。
- 當前 Rust 已有兩邊賬戶快照和公共股票規則/行情解析，但兩個 `stock/mod.rs` 都沒有 order 模塊；因此應複用現有憑據與 HMAC 簽名，不能複製一套賬戶身份邏輯，也不能把公共行情 metadata 狀態直接當成訂單確認。
- Gate 公共規則端點和私有 Stock 賬戶端點已經存在於當前 crate；新 Order Adapter 只持有產品級規則/暫停/確認狀態。Binance 現有 public Equity metadata 已包含 tradability/fractionable/order filters，但還缺 arbitern 產品運行時使用的 calendar phase 和完整延長時段能力字段。
- arbitern Gate `tradable` 可還原爲：`trade_status != closed` 且 `trade_mode` 同時允許開多和關多；bit 1 表示買入、bit 2 表示賣出、bit 4 表示雙向。因此訂單產品要求完整買賣能力，不只是“非 closed”。
- 精確端點已解碼：Binance 私有 `/sapi/v1/equity/order/place|cancel|open-orders|history`，公共 calendar `/bapi/equity/v1/public/equity/calendar/periods`；Gate 私有 `/stock/users/assets|orders|orders/history|positions`，公共 `/stock/symbols/detail`。
## arbitern Binance USDM standard history evidence (2026-08-22)

- arbitern 0.0.80 standard Binance USDM execution object exposes `fills(pair, start, end)` through its signed user-trades endpoint (`p[679]`), chunked/paginated by arbitern's shared `Mo(..., Gu, ...)` helper with `limit = Pa`; each record maps trade id, order id, signed quantity (sell negative), price, commission as a negative fee, commission asset, `User` cause, and exchange time, then sorts ascending by timestamp.
- The same object exposes `fundings(pair, start, end)` through its signed income endpoint (`p[329]`) with the symbol, funding-fee income type, start/end, and the same limit; mapping is delegated to the shared Binance funding-history helper `hL`.
- This is direct product behavior from the arbitern bundle, not an inferred endpoint design. Exact decoded endpoint strings and the portfolio-margin variant still need the narrow client-constructor inspection before implementation.
- arbitern's decoded Binance USDM record schema is `qty`, `commission`, `commissionAsset`, `price`, `orderId`; order placement is `BUY/SELL`, `LIMIT`, `IOC`, `RESULT`. The abstract client method names decode to `userTrades` and `income`, with `FUNDING_FEE` as the income type.
- The bundle contains separate Binance clients: one constructor around lines 63974–63975 uses `/fapi/v1/income`, while `kue` around 64462–64476 has its own user-trades/income routes. These must be decoded separately because arbitern selects different clients for classic and portfolio-margin account modes.
- Exact arbitern Binance history endpoints are now decoded: classic USDM uses `https://fapi.binance.com`, `/fapi/v1/userTrades`, `/fapi/v1/income`; portfolio-margin USDM uses `https://papi.binance.com`, `/papi/v1/um/userTrades`, `/papi/v1/um/income`. The same product object chooses the client at account initialization and exposes the selected client's history functions.
- The Rust Binance order adapters already retain the exact credential/account-mode state needed for history. `BinanceUsdmFuturesOrderAdapter` has a single signed request helper and `portfolio_margin`; Spot and Stock each retain signed clients. Implementing `ExecutionHistoryPort` on these initialized objects will keep account selection exact and allows production to switch from `from_adapter` to `from_adapter_with_history` without another credential store or product abstraction.
- The history port is cursor/page shaped but arbitern's Binance window calls are finite time-window pages. Rust history records must populate the caller's exact `AccountScope` and `MarketType`, use inclusive-exclusive nanosecond windows, positive-received/negative-paid funding convention, signed sell quantities, negative fees, and `AccountOrderCause::Regular` for REST user-trade history.
- Binance has an existing account-layer signed GET helper but it accepts no query parameters; the order adapters already have the required signing primitives. A venue-local history request helper should preserve `AccountDataError` categories instead of converting history failures into order-placement errors.
- arbitern's Binance history retrieval is not ordinary cursor pagination: it partitions the requested inclusive millisecond range into at most 7-day windows (`604800000` ms), requests each at limit 1000, and recursively bisects any saturated time range until every leaf returns fewer than 1000 rows; a saturated single-millisecond leaf is an error. Therefore each Rust `ExecutionHistoryPort` call can exhaust the requested window internally and return `next_cursor = None`, preserving exact arbitern completeness semantics despite the generic page contract.
- arbitern funding history then filters `incomeType == FUNDING_FEE` and the requested symbol, maps transaction id, income amount, asset, and time, and sorts ascending. Its time windows are inclusive while Rust is inclusive-exclusive, so the adapter must convert Rust `end_ns` to the last included millisecond carefully.
- arbitern's Binance USDM user-trade decoder requires `buyer`, `commission`, `commissionAsset`, `id`, `maker`, `orderId`, `price`, `qty`, `quoteQty`, `realizedPnl`, `side`, `positionSide`, `symbol`, and `time`. Its income decoder requires `symbol`, `incomeType`, `income`, `asset`, `info`, `time`, `tranId`, and `tradeId`. This fixes the authoritative fields for Rust parsing and lets REST liquidity map from `maker`.
- arbitern Binance Spot history also exhausts saturated time windows internally, calls the Spot `userTrades` client method with symbol/start/end/limit 1000, maps sell by `isBuyer == false`, negates commission, sorts ascending, and returns no funding. Unlike USDM, it uses a Spot-specific maximum time slice (`a0t`) rather than the 7-day futures slice; decode that constant before implementation.
- arbitern Binance Stock history has a distinct execution schema: `executionId`, `orderId`, `symbol`, `quote`, `side`, `price`, `qty`, `executionAt`; its order-history schema is separate. The stock fill path therefore must use execution history, not reinterpret order rows.
- arbitern Binance Spot uses 1-day (`86400000` ms) outer windows, then the same 1000-row recursive bisection, and the client method is `/api/v3/myTrades`. Sell direction is `!isBuyer`; funding is an explicit empty result.
- arbitern Binance Stock history is more involved and must not be reduced to trade rows: for the requested symbol/window it fetches current open orders plus *all* paginated order-history and trade-history pages (`size=100`, max 200 pages). It groups executions by order, accepts an order only when summed execution quantity covers `filledQty` within `1e-9`, treats it as finished only when absent from open orders, computes volume-weighted average execution price, signs quantity from order side, negates the order-level fee in USDC, emits one stable aggregate fill per finished nonzero order, and sorts ascending. Its native endpoints are `/sapi/v1/equity/order/open-orders`, `/sapi/v1/equity/order/history`, and `/sapi/v1/equity/trade/history`.
- arbitern Binance Spot's authoritative REST history schema is exactly `id`, `orderId`, `symbol`, `price`, `qty`, `commission`, `commissionAsset`, `time`, `isBuyer`, `isMaker`. REST fill liquidity can therefore preserve Maker/Taker rather than Unknown.
- arbitern Binance Stock aggregate fill timestamp is the order's `updatedAt` (decoded index 4564), not an arbitrary execution row; fee is the order's `fee`, filled quantity is `filledQty`, and the internal aggregate carries `finished`, `filled`, `order`, `avgPrice`, and `feeAsset`. The stable emitted fill identity is derived from `orderId` plus the absolute filled quantity.
- The Rust Binance Spot, USDM (classic and portfolio margin), and Stock order products now all implement `ExecutionHistoryPort` and are registered with `from_adapter_with_history`; exact account credentials and the initialized product object are shared across preparation, placement, recovery, and history.

## arbitern remaining product history mapping (in progress)

- The arbitern block around 84570 is Gate Futures, not Hyperliquid: fills are fetched through a contract trade-history helper with a normalized time window, while funding uses paginated ledger records filtered to `type == fund` and the requested contract, mapped in USDT. Gate Spot immediately follows and delegates fills to the shared Gate spot-trade helper while funding is empty.
- Remaining arbitern history blocks must be assigned from the enclosing product constructor, not guessed from endpoint-shaped field names. The source order interleaves Aster, Binance, Bitget, Bybit, Gate, Hyperliquid, Kraken, OKX, and Gate CrossEx products.
- arbitern Aster exact history endpoints are Futures `/fapi/v3/userTrades` + `/fapi/v3/income` at `https://fapi.asterdex.com`, and Spot `/api/v3/userTrades` at `https://sapi.asterdex.com`. Futures schemas match the Binance-style trade/income fields; Spot has its own decoder but follows the same arbitern time-slicing and empty-funding pattern.
- arbitern Aster Spot uses the shared 7-day outer history window (not Binance Spot's 1-day window). Its REST schema has `symbol`, `id`, `orderId`, `side`, `price`, `qty`, `quoteQty`, `commission`, `commissionAsset`, `time`, `maker`, and `buyer`; sell direction comes from `side == SELL` and liquidity from `maker`.
- Aster Futures and Spot now implement the account-scoped history port using their initialized order objects. Production registration was explicitly limited to the two Aster routes after catching and reverting an overly broad mechanical replacement that had temporarily touched adjacent Hyperliquid Spot and Bybit Futures routes.
- The arbitern block around 81940 is Bitget Futures and the following block is Bitget Spot. Futures selects classic or UTA account mode, fetches fills with category filtering, maps potentially multi-asset `feeDetail`, maps order cause from `tradeSide`, and fetches funding by querying all native funding business types then filtering symbol. Spot classic uses `/api/v2/spot/trade/fills` with `idLessThan` cursor pages of 100; UTA uses `/api/v3/trade/fills`. Both use arbitern's 7-day `Lm` window wrapper and have empty funding.
- arbitern `Lm` differs from saturated-page bisection: it only partitions into 7-day windows and special-cases a one-millisecond window by querying `end+1` then filtering returned records back to the requested timestamp. Native Bitget pagination remains inside the product-specific fetch function.
- Exact Bitget history endpoints decoded: classic futures `/api/v2/mix/order/fill-history` and `/api/v2/mix/account/bill` (the client preloads `businessType=contract_settle_fee`); UTA futures `/api/v3/trade/fills` and `/api/v3/account/financial-records`; classic Spot `/api/v2/spot/trade/fills`; UTA Spot `/api/v3/trade/fills`.
- UTA futures fill rows expose `execId`, `orderId`, `symbol`, `side`, `execPrice`, `execQty`, array `feeDetail[{feeCoin,fee}]`, `createdTime`, `category`, and `tradeSide`; UTA funding rows expose `id`, `symbol`, `coin`, `type`, `amount`, `fee`, `balance`, `ts`. UTA endpoints return `list` plus a cursor.
- Classic Bitget futures fill history returns `fillList` + `endId`; rows are `tradeId`, `symbol`, `orderId`, `price`, `baseVolume`, array `feeDetail[{feeCoin,totalFee}]`, `side`, `tradeSide`, `posMode`, `cTime`. Classic funding bills return `bills` + `endId`; rows are `billId`, `symbol`, `businessType`, `amount`, `fee`, `coin`, `cTime`.
- arbitern queries UTA funding once for each of four native financial-record types (`I0t.literals`) and then filters returned `type == requested type`; the exact decoded literal strings are still required before coding this branch.
- The four arbitern UTA funding types decode to `CONTRACT_MAIN_SETTLE_FEE_USER_IN`, `CONTRACT_MAIN_SETTLE_FEE_USER_OUT`, `MARGIN_SETTLE_FEE_USER_IN`, and `MARGIN_SETTLE_FEE_USER_OUT`.
- The existing Rust Bitget Futures order product already captures Classic versus Unified mode in its initialized runtime and owns the exact signed GET implementation, so history should branch on that same runtime. The existing Spot order product is classic-only and does not capture arbitern account mode; full alignment requires migrating its Unified initialization/order/recovery behavior before its history route can be considered complete.
- arbitern's Bitget fee reducer requires all fee entries in one fill to use the same asset; it sums them and throws on mixed assets. Futures history negates that sum. An empty fee array maps to zero in the venue's settlement asset.
- UTA futures pagination is cursor-based with limit 100 for both `/api/v3/trade/fills` and each `/api/v3/account/financial-records` type; it stops on an empty list or null cursor. arbitern filters fill categories to USDT/USDC futures and filters each financial row back to the requested type and symbol after retrieval.
- arbitern Bitget Spot account creation calls the same account-mode probe as Futures: Unified builds the V3 product (`Mgt`), otherwise Classic builds the V2 product (`Tgt`). Unified Spot history paginates `/api/v3/trade/fills` with category `SPOT`, 100-row cursor pages inside 7-day windows, filters symbol/category, maps via the shared UTA fill mapper, and has empty funding.
- arbitern's shared UTA fill mapper negates the summed same-asset fee array, signs sell quantity negative, maps order cause from `tradeSide`, and uses `createdTime`; this now drives Rust UTA Spot history too.
- Rust Bitget Spot is no longer classic-only: product initialization captures Classic versus Unified with the same diagnostics probe used by Futures; placement, order confirmation/cancellation, and history all branch on the captured account mode. Both Bitget products are now registered with history.
- arbitern Bybit Futures history uses 7-day windows. Fill records come from V5 execution list pages and include symbol/order/orderLinkId/side/execId/execPrice/execQty/execFee/feeCurrency/execType/execTime; funding comes from V5 account transaction-log pages with id/symbol/type/funding/currency/transactionTime. Spot uses the same execution schema, cursor pages of 100, filters to accepted Spot executions, and returns empty funding.
- arbitern Bybit Futures explicitly drops `execType == Funding` from fills. Its funding mapper accepts only the requested symbol, the funding transaction type, and non-null `funding`, preserving signed exchange funding and currency.
- Exact Bybit endpoints are `/v5/execution/list` for both linear and Spot histories and `/v5/account/transaction-log` for linear funding; Futures transaction-log is requested with `accountType=UNIFIED`, `category=linear`, baseCoin, currency, `type=SETTLEMENT`, 50-row cursor pages. Execution pages use limit 100.
- The existing Rust Bybit Futures/Spot products already share V5 signing and product-specific category behavior, so history can be added directly without changing product initialization or order semantics.
- arbitern Bybit execution normalization signs `Sell` negative, negates `execFee`, preserves `feeCurrency`, and maps causes: `Trade`/`BlockTrade` Regular, `BustTrade` Liquidation, `AdlTrade` ADL, other delivery/settlement/move/spread/unknown types Other (represented as Regular in Rust's intentionally narrower cause enum). Spot admits executions whose mapped cause is user-like or whose `orderLinkId` starts `arbitern-s-`.
- Rust's existing Bybit authentication matches arbitern V5 REST signing (`timestamp + apiKey + recvWindow + query`, HMAC-SHA256 hex, sign type 2), so a common history GET helper can preserve account error categories without altering order recovery.
- Bybit Futures and Spot now implement the account-scoped execution history port with the exact arbitern V5 endpoints, cursor semantics, seven-day slicing, sign normalization, cause mapping, and Spot acceptance filter. Both product routes are explicitly registered with history in the production account execution registry.
- arbitern Gate product blocks are anchored by the final execution registry rather than endpoint names: Gate Futures uses the contract `my_trades` plus `account_book` history, Gate Spot uses Spot `my_trades` with no funding, and Gate Stock reconstructs fills from paginated stock order history with the authoritative open-order set and no funding. Gate CrossEx remains a separate pair of product blocks later in the bundle and must not be conflated with Gate Futures/Spot.
- arbitern Gate Futures funding accepts only account-book rows whose type is `fund`, contract matches the requested pair, and timestamp falls in range. Gate Stock history pages at 100 rows, combines current open order ids with historical rows to decide completion, derives a single aggregate fill from each order, and sorts by timestamp.
- arbitern Gate Futures private schema is explicit: trade rows contain `id/create_time/contract/order_id/size/price/role/fee/text`; account-book rows contain `id/time/change/type/text/contract`. Futures history queries `/futures/usdt/my_trades` and `/futures/usdt/account_book` with `from/to/limit/offset`, page size 1000, after expanding the requested range through the common second-boundary helper.
- arbitern Gate Spot private schema uses `/spot/my_trades` rows with `id/create_time_ms/currency_pair/side/role/amount/price/order_id/fee/fee_currency/text`; it reads product/account mode during initialization but history itself maps trades directly and has no funding.
- arbitern Gate Stock private history endpoint is the stock order-history API rather than Spot trades. Each row carries `order_id/symbol/side/fill_volume/avg_fill_price/time_done`; fees are reconstructed from the catalog commission rate, side signs quantity, and only non-zero aggregate fills survive.
- The Rust Gate product separation already matches arbitern structurally: `GateFuturesOrderAdapter` owns USDT contract multipliers and account mode, `GateSpotOrderAdapter` owns Spot order/recovery, and `GateStockOrderAdapter` owns its lazily refreshed stock-rule catalog. History should be implemented on those same initialized objects so multiplier and commission semantics are not duplicated elsewhere.
- Existing Gate signing computes HMAC-SHA512 over `METHOD\n/api/v4{path}\nquery\nsha512(body)\ntimestamp` and sends `KEY/Timestamp/SIGN` plus decimal-size header, matching the arbitern Gate REST client. A shared history request helper can reuse that signing without changing execution behavior.
- Gate history must emit the existing unified Domain records (`TradeFill` and `FundingPayment`) and the Adapter-level `AccountDataError`; the Bybit implementation provides the current repository pattern for strict account/product/window validation, exact half-open nanosecond filtering, chronological sorting, and no cursors leaking above fully drained exchange pagination.
- arbitern's Gate mapping helpers are centralized immediately before the product create blocks (`xK` futures trade, `ohe` Spot trade, `a2t` Spot paging, `rF` aggregate-order-to-fill). Their definitions, rather than raw field names alone, are the next authority for sign, fee and liquidity normalization.
- arbitern Gate Futures normalizes exchange contract `size` by multiplying the native quantity with the per-contract `quanto_multiplier`; the signed native size therefore carries direction. Spot signs `amount` negative for `side == sell`. Both negate the exchange fee for the unified account convention and preserve Gate's fee-asset fallback ordering (ordinary fee currency, then point/GT fee assets).
- arbitern Gate Spot history is split into 30-day windows, then expands each window to Gate whole-second `from/to` boundaries, pages 1000 rows, re-filters to the caller's exact millisecond interval, and only admits arbitern/user-classified `text` rows. Futures uses the same whole-second boundary expansion and page size 1000 without the 30-day outer split.
- arbitern Gate execution-cause mapping from `text` is exact: `liquidation`, `liquidate`, `pm_liquidate`, `comb_margin_liquidate`, `scm_liquidate`, `insurance`, `clear`, prefixes `liq-`/`hedge-liq-` mean liquidation; `auto_deleveraging` means ADL; web/API/app/mobile/empty/`t-` texts mean user; other values mean Other. Rust's narrower three-value enum maps arbitern Other to Regular while preserving liquidation and ADL.
- arbitern's generic sign helper is `Ct(value, negate)`: zero remains zero and otherwise `negate=true` makes it negative. Gate therefore stores exchange fees as negative account costs, contract sizes keep their native sign before multiplier conversion, and Spot sells become negative base quantity.
- Existing Rust Gate private-stream normalization already trims Gate's required `t-` transport prefix before exposing `client_order_id`, preserves Maker/Taker, and negates fees. REST history should use the same external Domain convention while upgrading its cause mapping to the exact arbitern `text` classifier.
- arbitern's Gate point-fee asset is literally `POINT`. Gate Futures/Spot history now implements the exact contract/Spot paging, quantity, fee-asset fallback, fee sign, cause and time filtering behavior; Gate Stock implements the authoritative open-order plus paginated order-history aggregate-fill behavior using its initialized commission catalog.
- All three ordinary Gate execution products are explicitly switched to the history-capable production registration path. `adapter-gate` compiles after these additions.
- arbitern Gate CrossEx Futures and Spot share `/crossex/history_trades` plus `/crossex/history_orders`, page size 1000. Trades are joined to order `closed_type`; `LIQ` maps liquidation, `ADL` maps auto-deleveraging, missing/`COMMON` maps user/regular, other values map Other (Rust Regular). The order-history query requests attributes `LIQ,ADL,REDUCE,SETTLEMENT`.
- CrossEx trade normalization is exact: `transaction_id` fill id, `order_id`, `symbol`, Sell-negative `qty`, `price`, negative `fee`, `fee_coin`, `match_role`, and numeric-string millisecond `create_time`.
- arbitern CrossEx Futures funding collects `position_id` from current `/crossex/positions` and paged `/crossex/history_positions`, pages `/crossex/account_book` for `statementType=FUNDING_FEE`, requires every candidate `business_id` to match `^(\\d+)_\\d+$`, then retains only rows whose parsed position id belongs to the requested symbol. Spot returns empty funding.
- Both Gate CrossEx products now implement the shared arbitern trade/order join, while Futures additionally implements the position-id-linked FUNDING_FEE ledger path and Spot returns no funding. They are explicitly registered as history-capable account products, and `adapter-gate` still compiles.
- arbitern Hyperliquid Futures and Spot both read `/info` `userFillsByTime`; Futures applies a 2000-row saturation splitter and Spot a 2000-row splitter as well. Futures funding reads `/info` `userFunding` with a 500-row saturation splitter. Each returned row is still filtered to the exact requested coin and time range and sorted.
- Hyperliquid fill normalization (`v5`) uses `tid` as fill id, `oid` as order id, `coin`, `sz`, `px`, `feeToken`, negated `fee`, and timestamp `time`; side `A` is negative. Missing liquidation metadata is user/regular, liquidation method `backstop` is ADL, and other liquidation metadata is liquidation.
- Hyperliquid funding accepts only ledger rows with `delta.type == funding` and matching `delta.coin`, uses the ledger `time` as both payment identity and timestamp, preserves signed `delta.usdc`, and fixes asset to USDC. Spot funding is empty.
- arbitern's generic saturation helper fetches a whole requested interval once; if the response length reaches the endpoint cap it recursively bisects into `[start, midpoint]` and `[midpoint+1, end]`, and errors when a single millisecond still returns a full page. Hyperliquid history must preserve this loss-prevention behavior rather than assume endpoint pagination.
- Existing Rust Hyperliquid initialized products already retain the normalized trading-account address in `HyperliquidCredentials`; execution history must query that account address, never derive the user from the API Wallet signer. Mainnet/testnet `/info` selection is likewise already encapsulated by the credential.
- Hyperliquid Futures/Spot now implement the arbitern saturation-bisection history algorithm, exact fill/liquidation normalization, and Futures funding ledger mapping against the trading-account address. Both products are registered with history and `adapter-hyperliquid` compiles.
- arbitern Kraken Futures execution history pages `/api/history/v3/executions` at 500 rows using `continuationToken`, ascending `since/before`; each wrapper contains `event.execution.execution`. It maps execution uid/order uid/tradeable, Sell-negative quantity, price, negative `orderData.fee`, fixed USD fee asset, `executionType` cause, and timestamp.
- Kraken Futures cause mapping is product-specific: `liquidation` means liquidation; `unwindBankrupt`, `assignee`, `unwindCounterparty`, and `unwindPosition` mean ADL; maker/taker/`market` mean user/regular; other values are arbitern Other (Rust Regular).
- arbitern Kraken Futures funding pages `/api/history/v3/account-log` at 500 rows with `info=funding rate change`, ascending `since/before`, and `from` as the previous last id + 1. It accepts `info == funding rate change`, case-insensitive matching contract, non-null `realized_funding`, parses ISO `date`, preserves signed funding, and uses USD.
- arbitern Kraken Spot pages `/0/private/TradesHistory` recursively by offset: whole-second floor/ceil start/end, each page's object-valued `trades`, next offset `ofs + row_count`, stop on empty or offset >= count. It filters exact pair/time, signs sells negative, negates fee, uses pair quote asset, marks Regular, and has no funding.
- Decoded Kraken Futures cause values refine the mapping: `assignor`, `assignee`, `unwindBankrupt`, and `unwindCounterparty` are ADL; `liquidation` is liquidation; `maker`, `taker`, and `takerAfterEdit` are user/regular. The earlier generic wording must not substitute a nonexistent `unwindPosition` token.
- Rust's existing `KrakenPrivateOrderClient` owns both independent Spot and Futures credentials and already implements the two exact signing schemes. History belongs on this client so product adapters reuse those secrets without exposing or duplicating them; Futures and Spot wrappers then implement the history port by delegation.
- Kraken Spot trade rows do not carry a fee asset. arbitern obtains it from the initialized pair object's normalized quote asset. The Rust history path must therefore resolve the requested `altname` through Kraken `/0/public/AssetPairs` (`wsname` quote), not guess a suffix from the instrument string.
- The repository already depends on `time` with RFC3339 parsing, matching arbitern's `Date.parse` requirement for Kraken Futures account-log funding timestamps without adding a dependency.
## 2026-08-22 Kraken Rust history scaffold status

- `crates/adapters/kraken/src/common/history.rs` landed completely: shared validation, signed Futures GET, signed Spot `TradesHistory`, public `AssetPairs` quote resolution, exact Futures fill/cause mapping, and timestamp/decimal helpers are present.
- `KrakenPrivateOrderClient` now exposes crate-local HTTP client/credentials and the existing Spot/Futures signature helpers are crate-visible, so history implementations can reuse the authoritative arbitern-aligned credential/signing path rather than creating a second signer.
- The next implementation boundary is narrow: implement `ExecutionHistoryPort` on Kraken Futures/Spot adapters, register both routes, then compile the crate.
- Kraken executable adapters are `KrakenFuturesOrderAdapter` and `KrakenSpotOrderAdapter`; both own the shared `KrakenPrivateOrderClient`, so the history port belongs directly on those order adapter types (the same integration pattern already used by Bybit/Bitget).
- `ExecutionHistoryPort` returns exhaustive, sorted `ExecutionHistoryPage` values and the existing Bybit implementation confirms the repository convention: adapters internally exhaust venue pagination/windows and expose `next_cursor: None` to the reconciler.
- Kraken Futures/Spot history implementations now compile and both executable routes have been switched to the history-capable wrapper.

## 2026-08-22 OKX arbitern history behavior

- arbitern 0.0.80 delegates both OKX Swap and Spot fills to the same `Mxe` helper, parameterized by `instType` (`SWAP`/`SPOT`), exact instrument, time window, and a quantity transform. Swap converts venue contracts to base quantity with the contract multiplier; Spot uses raw size.
- OKX Swap funding uses bills type `8`, accepts subtype `173` or `174`, filters the exact `instId`, maps `billId`/`balChg`/`ccy`/`ts`, and sorts ascending. Spot funding is always empty.
- The existing Rust OKX executable types already own a shared private client; the missing work is isolated to an OKX history helper plus `ExecutionHistoryPort` impls and registry promotion.
- Exact `Mxe` fill pagination: `/api/v5/trade/fills-history`, `limit=100`, `after=last.billId`, request `end = requested_end + 60_000ms`, then retain exact pair and `start <= fillTime <= requested_end`; normalize `tradeId`, `ordId`, `instId`, signed `fillSz`, `fillPx`, `fee`, `feeCcy`, fill source/reason, and `fillTime`, sorted ascending.
- Exact bills pagination is also 100 rows with `after=last.billId`; arbitern selects `/api/v5/account/bills` for windows <= 6 days and `/api/v5/account/bills-archive` otherwise, then applies the exact requested timestamp bounds.
- Existing OKX `prepare_request` already performs the authoritative v5 signing and success normalization, so history can safely reuse it without duplicating credential/signature logic.
- arbitern fill normalization is `tct`: signed `fillSz` from `side == sell`, positive venue `fee` preserved as returned by the OKX SDK representation, `feeCcy` normalized, and `subType` mapped by `Zlt`. The account stream uses a separate `category` mapper; REST history must use the subtype mapper.
- arbitern REST subtype cause groups decode as: `100,101,102,103,104,105,106,107,110,111` → liquidation; `125,126,127,128` → ADL; `1..6` → user/regular; all other subtypes → regular in the Rust three-value cause model.
- Existing Rust OKX stream mapping preserves the venue fee sign (`fillFee`/`fee`) and maps category `adl`/liquidation consistently, so REST history should preserve fee sign too and apply the decoded subtype groups.
- OKX Swap/Spot history now compiles and both registry routes use history. A full registry inspection shows exactly 20 calls to `from_adapter_with_history` and zero remaining production calls to the non-history wrapper: the complete arbitern product registry is now history-capable.
- `EpisodeReconciler` already exists in Engine and the application already owns an `AccountExecutionRegistry` implementing `ExecutionHistoryResolverPort`; only lifecycle scheduling/wiring remains before arbitern episode finalization is active in production.
- Current production main starts `EpisodeSettler` at 500ms before stored account runtimes are registered, but does not start `EpisodeReconciler`. The account-bound history resolver is obtained later from `account_runtimes.execution_registry()` and is currently passed only into the control API.
- Wiring can reuse the same SQLite adapter for `ControlStatePort`/`EpisodeStatePort`, a `LedgerService` over that adapter, the existing pair catalog/tick store, and the account execution registry. Shutdown should join both settler and reconciler tasks before stopping persistent logging.
- Previously recovered arbitern cadence remains authoritative: the settler/reconciler loop is 2 seconds; Open funding repair waits 10 seconds at startup, is scheduled every 60 seconds, and has an internal once-per-clock-hour gate. The current Rust settler's 500ms loop is a confirmed mismatch and must become 2 seconds.
- `ControlApiState` already constructs its own `LedgerService` from the same persistence adapter; main may construct another lightweight service facade over the shared port for the reconciler without adding a new persistence component.
- Architecture impact is `changed`: production now has an `EpisodeReconciler` Tokio task and new account-product history flows from all 20 private Adapter products through `ExecutionHistoryResolverPort` into Engine/ledger/SQLite. The architecture source JSON, generated HTML, runtime contract, architecture/integrations docs must describe this exact topology.
- Current architecture artifacts are stale in several explicit places: the private-trading view says terminal history is closed; `ledger-service` and `episode-engine` tags say history/funding pending; `architecture.md` and `integrations.md` say execution/history are not composed; the execution matrix still lists prepare/place/history/registry gaps that are now implemented.
- The existing diagram already has components for private order adapters, account snapshot/history port, ledger service, episode engine and SQLite. Minimal accurate topology change is to update those component semantics and add/adjust the account-bound execution/history → Episode reconciler relationships; no new external Venue/data source is introduced.
- The code-side architecture contract currently type-checks `EpisodeProjector` and `EpisodeSettler` only. It must add `EpisodeReconciler` plus an assertion for the authored history-port-to-episode-engine relationship, so diagram and production lifecycle cannot drift back to “history pending.”
- Architecture contract tests also hard-code the old execution/account card language (Aster missing, arb-engine not composed, history not covered). Those assertions must be inverted to require the new 20-product account-bound execution/history facts, otherwise the contract itself would enforce stale architecture.
- The order architecture test currently imports only the former 23 protocol wrappers and is even named `unwired`; it does not import Aster/Stock order types. The corrected contract should retain broad protocol checks but add a separate compile-time 20-product `ExecutionHistoryPort` matrix and rename the test to the production arbitern contract.
- `architecture.md` has stale statements in current status, module table, data-flow diagram, strategy/account paragraphs, lifecycle steps, known issues, and todo. It must now state the actual account-bound 500ms convergence, three confirmation modes, 20 history routes, 2s Settler/Reconciler, hourly repair, and atomic Closed rebuild.
## 2026-08-22 documentation / Archify preflight

- `docs/arbitern-execution-matrix.md` 已替換爲 arbitern 0.0.80 的 20 個產品級成交/資金費歷史路徑矩陣，並記錄當前 Rust 對齊狀態。
- 上一次合併讀取 Archify schema 與 worked example 時輸出被截斷；在執行 `deliver` 前必須按區間重新完整讀取，不能把截斷輸出視爲已滿足前置要求。
- Archify 當前安裝包沒有舊路徑 `references/architecture-schema.md` / `examples/architecture/worked-example.md`；實際權威輸入是 `schemas/architecture.schema.json`，架構示例爲 `examples/*.architecture.json`。後續按 `SKILL.md` 指定的現有資源執行。
- 已完整讀取當前 `architecture.schema.json`（154 行）與 `production-deployment.architecture.json`（72 行）；本項目架構 JSON 使用的組件、邊界、連接、卡片字段均屬於 schema v1，最終採用 `quality=standard`。
- 首輪驗證發現兩個局部問題：架構 guided-view note 超過 140 字；刪除無 history 構造器後，`account_execution` 單測仍調用舊構造器且 Mock 尚未實現 `ExecutionHistoryPort`。二者都屬於局部遷移遺漏，不改變設計。
- 已將測試 Mock 補齊爲空歷史頁實現並改用 `from_adapter_with_history`；架構註釋壓縮到 schema 允許的 140 字以內。
- 第二輪確定性校驗通過 schema 但發現 1 條新 history→Episode 連線穿過外部賬戶 API 節點，以及 2 個新增標籤與節點重疊；契約測試另有兩條舊文案斷言和尚未重生成 HTML 的預期失敗。應先按診斷修連線/標籤，再同步精確斷言並執行 deliver。
- 具體幾何：history resolver 位於 `[400,1720]`，Episode Reconciler 位於 `[2380,1900]`，中間有 Exchange Account APIs `[1240,1850]`；可把 history→Episode 路線放到 y=1988 再從 Episode 左側進入。訂單 API 標籤按診斷移到 `[1875,1632]`；history 標籤放到路線下方、避開 Episode Domain。
- 代碼事實確認控制面真實路由是 `GET /api/v1/records`。本機控制面卡片目前未寫該字面量，因此契約應繼續驗證真實 endpoint，並把卡片對應條目補成明確路由，而不是把斷言降爲模糊文案。
- 源契約 6/6 已通過。Archify `validate --json` 當前失敗發生在 CLI 對 artifact-check stdout 的二次 `JSON.parse`，並非輸入 JSON（直接解析爲 60,233 字節、1,739 行且 renderer 已成功輸出 HTML）；需單獨運行 artifact checker 判斷是工具收據格式問題還是產物問題。
- 獨立 artifact checker 的語義結果爲 `ok=true`、`profile=standard`、0 error / 134 warning，但 checker stdout 本身不是合法 JSON（解析在 position 65452 / line 772 失敗）。這是本機 Archify 收據序列化缺陷；不能把它誤報爲架構產物失敗，仍需定位尾部污染並決定是否能用工具內置 `deliver` 完成原子提交。
- 根因已定位到 Archify checker 使用 `console.log(JSON.stringify(...))` 後進程立即退出；當 standard 收據超過約 64 KiB 且 stdout 是 pipe 時，Node 異步寫入被截斷。檢查計算本身通過。可用進程級同步 console preload 讓原有 `deliver`/checker 完整寫出收據，無需修改項目架構或降低質量檔。
- 第一版同步 console 墊片仍只調用一次 `fs.writeSync`；管道對大 buffer 允許短寫，實測仍只寫出 65,452 字節。墊片必須循環寫完全部字節，再重試 Archify 原子 deliver。
- 同步墊片現已處理短寫與 `EAGAIN`；checker 的完整 161,067 字節收據可被 JSON.parse，結果爲 `ok=true`、`errors=0`、`warnings=134`（standard 的既有密集拓撲提示）。
- `scripts/render-architecture.sh` 已成功完成原子 deliver（SHA-256 `0ac1d11467d1b5be478a549efbb9b475298030b9e9789f7ed32a6dddd9315aed`，812,805 bytes）、14/14 架構契約、二次 validate/deliver 與字節一致性檢查。環境有 `/usr/bin/google-chrome`，可用於最終明暗主題像素審查。
- 已用真實 Chrome 在 1800×1400 下檢查最終 HTML 的 Light/Dark 像素：標題、guided views、20 產品區域、運行時/執行/賬戶/Episode/控制面分區均可見，主題對比和連線顏色正常，無節點遮擋或頁面橫向溢出；未觸發視覺修正，`visual_review=passed`、`correction_rounds=0`。
- 清理了 `docs/architecture.md` 中唯一仍稱生產執行/歷史未裝配的舊段落。複查顯示 `account_verifier.rs` 恰有 20 次 `from_adapter_with_history`；剩餘 `AccountRuntimePorts::from_adapter` 屬於 snapshot/stream 組合，不是被移除的無 history 執行構造器。文檔唯一“未裝配”是明確不在本次 arbitern 對齊範圍的資金劃轉。
- 統一門禁的 workspace 測試已全部通過；Clippy 階段發現 7 個代碼風格錯誤：Engine `if_not_else`、Aster/OKX history 參數過多、OKX initialize 缺 Errors 文檔、Gate CrossEx doc/borrow、Gate fee 分支、Gate Stock history impl 過長。均是可機械修復的 lint，不是行爲測試失敗。
- Lint 修復邊界已確認：Aster 可把 base/path/instrument/window/extra 收爲 history request；OKX 可把 instType/instrument/window/multiplier/source 收爲 fill spec；Gate Stock 可把 `fetch_fills` 主體移到私有 helper，trait impl 只轉發。其餘爲條件順序、文檔反引號/Errors 和無意義借用。
- Aster history helper 僅有 Spot fills、Futures fills、Futures funding 三個調用點；OKX fill helper 僅有 Spot/Swap 兩個調用點。引入只讀 spec 結構不會擴散到賬戶/Engine 契約，也不會改變分頁或簽名參數順序。
- Clippy 結構修復已落地：Aster/OKX 使用不可變 history spec；Gate Stock 把規則/活躍訂單上下文、分頁和單行歸一拆開；其餘條件/文檔/借用 lint 已按建議修正。下一步先跑受影響 crates 的 fmt+clippy+test，再回到統一門禁。
- 受影響的 `arb-engine-core`、Aster、OKX、Gate 已通過 `cargo clippy --all-targets -D warnings`，並通過 138 個單元測試（66+13+30+29）及 doc tests；行爲保持不變。
- 第二次統一門禁再次全部通過 workspace tests；Clippy 繼續暴露先前未編譯到的 6 個 lint：Hyperliquid/Bybit similar_names、Kraken 條件表達式與 initialize 文檔、Bybit initialize 文檔、Binance history 參數過多與 u64→usize cast。仍無業務測試失敗。
- Binance time-sliced history 只有 Spot fills、USDⓈ-M fills、USDⓈ-M funding 三個調用點，可與 Aster 同樣改爲不可變 request spec；Stock page size 是本地常量，使用 checked `usize::try_from` 可消除 32 位截斷 lint且不改變 wire 值。
- 第二組定向 Clippy 已清除 Binance/Kraken/原 Hyperliquid/Bybit 問題，僅剩 Bybit 兩個穩定幣響應變量仍被 `similar_names` 命中，以及 Hyperliquid 舊測試裏的常量 `28.min(20)`；改爲語義名與等價值 `20` 即可。
- Binance、Bybit、Hyperliquid、Kraken 已通過定向 `clippy --all-targets -D warnings` 與 127 個單元測試（62+24+24+17，另 1 個手工 benchmark ignored）及 doc tests。
## 2026-08-22 unified gate follow-up

- `scripts/check.sh` completed workspace and doc tests successfully, then stopped in `adapter-bitget` Clippy.
- The remaining failures are three structural lints in Bitget order adapters: one 109-line futures trait method, one 8-argument futures history helper, and one missing `# Errors` section on spot initialization.
- No runtime or behavior test failure was reported in this pass; the Bitget code needs behavior-preserving extraction before rerunning the unified gate.
- The Bitget futures preparation branch can be split along its existing Classic/UTA runtime boundary without changing request paths, payloads, cache semantics, or arbitern behavior.
- The classic history helper's eight positional arguments should be represented as one immutable request specification, matching the same cleanup already applied to other venue history adapters.
- Bitget was refactored along those existing boundaries and now passes format, all-target Clippy with warnings denied, and 22 unit tests plus doc tests.
- The next unified gate again passed workspace/doc tests and all adapters, then exposed four app-layer Clippy issues: supervisor argument grouping, one collapsible registration guard, a needless owned error parameter, and an overlong target-execution method. These are app assembly/structure lints, not failing behavior tests.
- `run_supervisor` already receives one logical lifecycle bundle (identity, ports/registry, mirror/status, shutdown), so grouping it in a dedicated input struct preserves lifecycle behavior while fixing the positional-argument lint.
- `execute_target` has a natural split after resolving persisted state, fresh BBO, mirrored positions, metadata, and execution ports: planning/executing the two legs can move to a helper without altering Tick ordering or convergence semantics.
- `HedgingRecord` is a cloneable domain value and the worker already owns all runtime registries; a small resolved-execution context can carry the two positions, metadata, ports, and BBO into the convergence helper without changing ownership or introducing another runtime component.
- `FreshPairBboSnapshot` is copyable and `MarketStore::instrument` returns `Arc<InstrumentMetadata>`; therefore the resolved convergence context can own all inputs safely and remain a local implementation detail of the worker.
- The app-layer lifecycle/convergence extraction now passes `arb-engine` all-target Clippy and all 84 application tests. The only explicit lint allowance documents the unavoidable owned callback signature required by `Result::map_err`.
- Final `scripts/check.sh` exited 0: formatting, full workspace tests/doc tests, warnings-as-errors Clippy, architecture runtime contract, source/HTML semantics, and deterministic Archify re-delivery all passed.
- Final architecture artifact remains SHA-256 `0ac1d11467d1b5be478a549efbb9b475298030b9e9789f7ed32a6dddd9315aed`, 812,805 bytes, with 9/9 standard validation checks, 0 errors, and 134 non-blocking dense-topology warnings.
- Both user systemd services are enabled and active: `arbitern-engine.service` (cargo-watch auto-reload) and `arbitern-pwa.service` (Vite HMR). The PWA returns HTTP 200 on `127.0.0.1:59137`; the engine listens on `127.0.0.1:8787` and its process RSS is about 212 MiB, far below the prior 11 GiB runaway.
- The guessed `/api/health` path does not exist (HTTP 404), so engine health must be checked using a real control route from the router rather than treating that 404 as a process failure.
- Runtime logs show expected unavailable-source conditions for unconfigured Gate CrossEx and unreachable Aster, plus one actionable Gate Futures metadata error (`market_order_size_max` absent). That Gate field requirement needs comparison with the current arbitern-derived adapter semantics before declaring runtime fully healthy.
- The actual engine liveness route is `/api/v1/health`; `/api/health` was only an incorrect probe path.
- arbitern 0.0.80's extracted source contains `max_market_size` in its market model, but no `market_order_size_max` occurrence. The Rust Gate Futures adapter currently hard-requires `market_order_size_max`, so its live protocol error is a likely migration divergence rather than an account-credential issue.
- arbitern 0.0.80's standard Gate contract schema includes `quanto_multiplier`, `order_price_round`, and `enable_decimal`, but does not include either `order_size_min` or `market_order_size_max`. Its runtime derives tick size and lot size from those schema fields, confirming the Rust adapter must not reject the contract solely because the optional maximum-market-order field is absent.
- arbitern publishes Gate Futures metadata with `minNotional: 0` and `lotSize = quanto_multiplier * decimal-step(enable_decimal)`; it does not synthesize minimum/maximum order quantities from undocumented response fields. The Rust fix should mirror that exact observable behavior.
- arbitern's decimal-contract factor is exactly `0.1` when `enable_decimal=true`, otherwise `1`. The Rust Gate parser currently returns no quantity step for decimal contracts, so both the rejection and decimal lot-step behavior need correction together.
- Gate Futures metadata now mirrors arbitern 0.0.80: no dependency on removed min/max order fields, normal and decimal lot steps are derived exactly, and `minNotional` is zero. `adapter-gate` passes strict all-target Clippy and all 29 tests.
- The full unified gate was rerun after the Gate runtime fix and again exited 0; the deterministic architecture hash and 9/9 validation result are unchanged.
- Live `/api/v1/health` returns HTTP success with two of two account runtimes running; the reloaded engine RSS is about 223 MiB and both services remain enabled/active.
- The health payload still hardcodes `trading_ready=false` and blocker `account_binding_and_execution_not_wired`, even though account-scoped execution products are now registered after initial snapshots. This is stale control-plane projection from before the arbitern execution migration and must be corrected rather than reported as a live blocker.
- Gate's `market_order_size_max` warnings occurred only on the pre-fix process; the current process started at 16:54:53. A post-reload log window is still needed to prove the error no longer recurs.
- The health projection receives logical-account runtime counts but not the account-scoped execution registry, even though that registry is already built and passed into the Hedging runtime. The precise fix is to expose the registered product-route count to `ControlApiState` and derive `trading_ready` from actual registered execution products, not infer it from account sync alone.
- `docs/control-api.md` still explicitly describes the pre-migration hardcoded false state and says convergence execution is unwired. Code and documentation must be updated together so operators see actual execution readiness and actionable blockers.
- Health readiness is now designed to require both all logical accounts synchronized and at least one registered account-product execution route; its payload exposes the exact ready-product count and removes the obsolete migration blocker. A pure readiness helper makes these semantics directly testable.
- The live-health projection update passes strict app Clippy and all 86 app tests, including readiness/blocker tests for synchronized, waiting, empty, and zero-execution-route states.
- The final full unified gate after the health correction again exited 0 with the same deterministic architecture receipt.
- Post-reload runtime proof: `/api/v1/health` reports `status=ok`, `trading_ready=true`, `account_sync_ready=true`, five registered execution products, two of two logical accounts running, and no blockers. The current engine RSS is about 161 MiB; PWA returns HTTP 200.
- No Gate Futures `market_order_size_max` or metadata failure appears after the new process started; the old protocol error did not recur in the post-reload window.
- `git diff --check` passes. The worktree remains intentionally broad and dirty from the cumulative arbitern migration; no unrelated user changes were reset or deleted.
- Final PWA production build (`tsc -b && vite build`) passed: 4,565 modules transformed and production assets emitted successfully.

## 2026-08-22 goal-level completion audit resumed

- The persistent objective is broader than “the repository builds”: completion requires strategy-setting through execution, ledger, Episode closure, failure handling, restart recovery, and operator-facing behavior to be proven against arbitern 0.0.80.
- The previous plan had all 38 phases marked complete, which is insufficient evidence by itself. Phases 39–43 now reopen a requirement-by-requirement audit against the current worktree and runtime.
- `findings.md` is chronological and intentionally retains obsolete pre-fix observations (for example the old unwired execution blocker). The new completion audit must use current source/runtime as authority and record present-tense evidence separately rather than treating every historical bullet as current truth.
## 2026-08-22 context recovery pagination note

- `findings.md` 已積累爲長時序記錄；一次讀取 121-240 行輸出過大並觸發上下文壓縮，後續按 40-60 行窗口完成全量恢復。
- 歷史段落包含修復前事實，只用於追蹤；完成性審計必須以當前代碼、當前 arbitern 0.0.80 源碼和可復現檢查爲準。
- 已恢復 121-240 行：該段固定了 arbitern 的 Executor/Guardian/Episode 主鏈、20 產品註冊表、賬戶綁定和 Bitget/Hyperliquid/Aster 執行證據；其中“仍未裝配”“缺少實現”等是當時狀態，必須逐項用當前代碼複覈，不能直接沿用爲結論。
- 已恢復 241-360 行：該段補全 Aster、Binance、Bitget、Bybit、Gate/Gate CrossEx、Hyperliquid、Kraken、OKX 的 arbitern 執行歷史語義與階段性 Rust 落地記錄；完成審計需要重點驗證初始化、prepare/place/query/cancel/history 是否都由同一賬戶產品實例註冊，而不是隻看 history trait 是否存在。
- 已恢復 361-500 行：該段記錄 EpisodeReconciler 裝配、20 條 history 註冊、架構產物/門禁和運行時健康修復；這些是重要工程證據，但沒有覆蓋策略 CRUD、表達式、機會派生、Hedging 修改限制、失敗語義和重啓閉環的逐項矩陣，因此仍不能據此結束目標。
- `findings.md` 當前共 455 行，已恢復到 EOF；`session-catchup.py` 無額外提示，當前規劃文件不存在可檢測的遺漏會話事件。

## 2026-08-22 current completion audit — first pass

- 當前工作樹是累計遷移狀態：142 個文件、約 13,794 行新增/4,582 行刪除，且包含大量未跟蹤的新 Adapter/執行文件；必須保留這些修改，不能用重置方式縮小審計範圍。
- `docs/project-status.md` 與已記錄的當前代碼/運行證據明顯衝突：仍稱 20 產品 history、EpisodeReconciler、目標到賬戶綁定、prepare/place/恢復和真實執行“未裝配”，但同一工作樹此前已實現並通過門禁。這證明項目狀態文檔已過期，也說明完成審計必須同時修正文檔事實。
- 項目狀態同時保留舊 `PairStrategyWorker` 閾值目標路徑與 arbitern HedgingRuntime；需要覈對該舊路徑是否仍在生產裝配。如果它會生成第三套業務目標，必須移除或明確隔離，不能與 arbitern 語義並存。
- `docs/arbitern-0.0.80-parity.md` 本身也落後於當前執行矩陣：仍說 Episode history/funding、20 產品賬戶綁定執行與恢復未裝配，而 `docs/arbitern-execution-matrix.md` 已聲明 20/20、500ms 收斂、2s Settler、10s Reconciler、60s funding 全部生產裝配。文檔相互矛盾是完成門禁缺陷。
- 執行矩陣給出了完整 20 產品 prepare/place/history 語義，是產品級驗收基線；下一步不能重複逐 Adapter 猜測，而要覈對生產註冊表恰好 20 條且所有端口來自同一初始化實例，並審計策略到該註冊表的實際調用鏈。
- 當前 `main.rs` 明確同時啓動固定 `PairStrategyWorker` 和控制面內的 `HedgingRuntime`，也真實裝配 2 秒 Settler 與 Reconciler、10 秒後每 60 秒 funding 修復。舊 Worker 是否構成第三套目標語義取決於它的輸出用途；需繼續覈對其 state 是否只投影“監控”，還是會寫 PairTarget/觸發執行。
- 當前啓動順序在賬戶運行時初始註冊之後取得 `AccountExecutionRegistry` 並注入 EpisodeReconciler 與控制面，說明賬戶綁定執行/歷史並非項目狀態文檔所說的“未裝配”。
- 固定/動態 `PairStrategyWorker` 的代碼註釋仍稱“Projection 負責 target 持久化”，並從兼容 `PairDefinition` 構建；這一路徑需要高優先級覈對。`HedgingRuntime` 則明確逐 Tick 讀取 arbitern Strategy、決策 quantity、對 active Hedging 執行賬戶綁定倉位收斂，是真正交易路徑。
- `HedgingRuntime` 當前僅在兩腿行情 Watch 變化時調用 `execute_target`；賬戶倉位/執行失敗本身不會喚醒。arbitern Executor 是獨立 500ms 掃描，執行矩陣也聲稱 Rust 500ms 收斂，因此當前源碼與文檔很可能存在實質節奏偏差：若行情不變但一腿部分成交/失敗，目標不會繼續推進。必須繼續讀完並修復或用現有其他定時任務證僞。
- 繼續讀完 `HedgingRuntime` 後確認：執行確實直接掛在行情求值函數尾部，沒有獨立 500ms 定時器。用戶已明確允許“消費部分逐 Tick”這一差異，因此業務上可保留，但執行矩陣中“Rust 500ms 收斂”的描述必須糾正；應把逐 Tick 觸發、TTL 和同版本去重作爲唯一明確偏差固定測試。
- 兼容 `PairDefinitionKind::Strategy` 確實會把 `PairStrategyWorker` 產生的方向/目標持久化到 `pair_targets`。如果對外仍允許創建這種“策略”，它與 arbitern 的 Formula Strategy + Hedging quantity 是兩套不同可寫業務模型，違反“不要第三套流程”；需審計路由/PWA 暴露並決定移除兼容 Strategy 寫入口，只保留固定監控投影。
- 已確認兼容寫模型的業務語義是 `target_position + entry_threshold_bps + exit_threshold_bps + per-leg slippage`，還會自動選擇價差較優方向；這正是 arbitern 0.0.80 明確清空且不可稱爲兼容的舊規則模型。
- arbitern 路徑的 `create_hedging`/`update_hedging` 已符合兩條關鍵 DTO 約束：創建寫 long/short/scale/quantity/status/strategy/params，更新不允許換腿或直接改 quantity，並在持久化後重建運行時。但創建註釋仍聲稱同步校驗賬戶/目錄，實際 `validate_hedging_leg` 需覈對是否只做靜態產品能力，避免偏離 arbitern insert。
- 公共 `POST /api/v1/opportunities` 仍接受 `kind=strategy` 並測試該寫法，PWA contracts 仍公開 `target_position/entry_threshold_bps/exit_threshold_bps`；因此舊第三套 Strategy 不是僅數據庫兼容物，而是當前可寫 API。必須收斂爲只創建監控，arbitern Strategy 只走 `/api/v1/strategies`，交易實例只走 `/api/v1/hedgings`。
- 當前 `opportunity-query` 僅從“已顯式激活訂閱”的行情快照計算候選；arbitern 則從啓用賬戶市場的持續 pairs/latest 讀模型派生。由於本項目公共行情按需訂閱，這可能是除逐 Tick 以外的重大差異。需要對照用戶已確認範圍與配置架構：至少 API 不應聲稱完整 arbitern Opportunity；若要 100% 主要功能，對啓用賬戶市場需要建立可控的全量 latest 流或明確後端訂閱策略，而不能打開頁面靜默返回空候選。
- `validate_hedging_leg` 當前只校驗 arbitern 靜態產品 capability 與 shortable，符合 arbitern insert 不同步要求賬戶/目錄存在的語義；創建註釋“驗證賬戶和目錄”是錯誤文案，應修正。
- `ControlStatePort` 自己已把 PairDefinition/PairTarget 標註爲遷移期 legacy，但 App 仍大量使用並對外暴露 Strategy 分支；這是可直接修復的架構債，而非需要用戶決策。目標狀態應爲：PairDefinition 只承擔本項目固定監控兼容，不能再產生 target；arbitern Strategy/Hedging 是唯一交易策略寫模型。
- arbitern 0.0.80 直接源碼 `88170–88450` 再次確認：交易寫入口只有 `hedging.insert/update/delete` 與 `strategy.insert/update/delete`；Hedging update 僅寫 scale/notional=null/status/strategy/params。`market.opportunities` 是派生查詢，不存在保存 Opportunity/PairTarget 的 handler。
- arbitern schema `56670–56950` 明確把 Opportunity 請求定義爲 search/metrics/sort/direction/filter/underlyings/quotes/limit/groupLimit，把 Strategy list/source 和 Hedging list 分離；因此 Rust 的 `POST /opportunities kind=strategy` 無直接對應物，必須移除。
- 當前 PWA 創建監控實際只發送 `kind: "opportunity"`，沒有 UI 入口創建舊閾值策略；因此可安全把 API/DTO 收窄爲監控專用並清理舊 Strategy 分支，不會破壞用戶當前表單。
- 但 bootstrap 仍投影舊 `HedgeView`（進入/退出閾值、PairTarget revision），`OpportunityRuntime::restore` 仍會恢復舊 Strategy 行；必須在遷移時停用/刪除這些行，並讓“策略”欄只讀取 arbitern Hedging API，避免重啓後舊語義復活。
- 當前真正策略面板已經使用 `ArbiternPanels.tsx` 的 `/hedgings` 查詢；`App.tsx` 裏舊 `HedgeList(HedgeView)` 只是未引用死代碼，仍展示“執行鏈尚未啓用”的過時文案。刪除舊 PairTarget 投影時應同步刪除該死組件和對應前端 contracts，避免未來誤接回第三套流程。
- 當前監控表單僅需 A/B 市場；把 `CreateOpportunityRequest` 收窄爲 `first/second` 並在後端固定 `PairDefinitionKind::Opportunity` 是兼容現有用戶行爲的最小改動。
- 實際主界面策略欄在 `App.tsx:2186` 使用 `ArbiternHedgingList`；舊 `HedgeList` 未引用，bootstrap 的 `hedges` 只被 `useControlPlane` 被動維護，確認可以連同舊 hedge event 投影安全刪除。
- 遷移策略：保留 Domain/SQLite 對舊 PairDefinition Strategy 的反序列化能力用於升級讀取；啓動恢復時將其 tombstone 並不再啓動 Worker。公共 API、運行投影和 PWA contracts 不再暴露舊策略/PairTarget。這既保護已有數據庫可啓動，也消除活躍第三套流程。
- 第一輪收斂代碼已落地：`POST /opportunities` DTO 只剩兩腿；舊 Strategy 行在 restore 時 tombstone；監控 projection 不再持久化 PairTarget 或發佈 hedge event；PWA 舊 HedgeView/閾值組件已刪除。
- 定向驗證：`cargo check -p arb-engine` 通過但暴露 3 個待清理 warning（未用 request、舊 decimal parser、舊方向 helper）；PWA build 因 `App.tsx:1912` 仍讀取 `snapshot.hedges.length` 失敗。屬於預期的遷移殘留，下一步刪除引用並補遷移測試。
- 清理後應用測試編譯列出 41 個錯誤，全部位於舊行爲測試夾具（構造舊 CreateOpportunity strategy 字段、斷言 bootstrap.hedges、舊 PairTarget 恢復）；生產代碼沒有新的類型錯誤。測試應刪除“舊策略繼續工作”的斷言，並改成“restore tombstone 舊策略且不啓動任務”。
- 舊行爲測試已替換：刪除 blocked PairTarget 投影/舊策略創建測試；新增 `runtime_tombstones_legacy_pair_target_strategy_on_restore`，斷言舊 Strategy 行被移出定義表、寫入 tombstone、無 Worker/機會投影。監控創建測試已改爲只驗證兩腿與 monitor ID。
- 定向驗證完成：`arb-engine` 84/84 單測通過；PWA `tsc -b && vite build` 通過（4,565 modules）。第三套閾值策略已從活躍 API/運行/PWA 路徑移除，舊數據庫記錄只走遷移停用路徑。

## 2026-08-22 Strategy / Hedging contract audit

- 當前 Domain 已獨立定義並驗證 Strategy/Metric/Threshold/Hedging/HedgingUpdate/HedgingTargetUpdate；SQLite 在 insert/update Hedging 時調用 `validate_hedging_strategy`，並有活躍腿衝突、目標原子寫和 forced reduction 的確定性測試。
- 舊 `PairStrategyThresholds`/PairTarget 單測仍存在於 Engine crate，但生產 App 已不再創建或持久化該策略；後續可保留爲本項目監控算法內部單測，前提是配置中的 fixed monitor 不附加 threshold/target。配置 loader 仍支持 slippage/target 的可能性需覈對。
- Formula 資源 CRUD API 位於 `/strategies`、`/metrics`、`/thresholds`，Domain 已檢查參數槽精確覆蓋；下一步覈對 arbitern builtin 的可編輯/刪除/restore 失敗語義及 Hedging 附着時 Strategy 刪除約束是否完全一致。
- 發現第二項確定語義偏差：SQLite `validate_hedging_strategy` 對每個參數使用 `Option::is_none_or`，因此即使 Hedging 爲 `running`/`reduce-only` 也允許 null 參數。arbitern handler 在 active status 下額外執行參數完整性校驗；文檔基線也明確運行前不得含 null。Rust 必須按 status 區分：disabled 可保存 null，active 必須每槽 Some 且範圍合法。
- 資源更新/刪除已有 arbitern 風格聯動 helper：Strategy shape 變化會清不兼容 params，刪除會重綁 manual strategy；需讀取完整實現與測試，確認不是憑註釋聲明。
- arbitern 源碼定位到 `eh = [sn[1267], sn[523]]`，insert/update 都只在 status 屬於該 active 集合時調用 `FK` 參數完整性檢查；需解碼兩個枚舉值，但結合已恢復狀態集合應爲 running/reduce-only。Rust 應以現有 `HedgingStatus::is_active()` 對齊。
- SQLite 資源聯動實現是事務內執行：更新 Strategy 參數數量/維度變化後清 attached params；刪除 custom Strategy 先把 attached Hedging 重綁 `none` 並清 params，再刪除資源。現有測試 `strategy_shape_change_and_delete_rewrite_attached_hedgings_like_arbitern` 覆蓋這一路徑。
- arbitern 狀態已直接解碼爲 `Disabled/ReduceOnly/Running`，active 集合精確是 `[Running, ReduceOnly]`。Rust 已將 `validate_hedging_strategy` 改爲接收 status：Disabled 允許 null 槽；Running/ReduceOnly 每槽必須非 null 且滿足參數範圍。
- 新測試 `active_hedging_requires_every_strategy_parameter_like_arbitern` 覆蓋 disabled 可保存 null、running insert 拒絕 null、reduce-only update 拒絕 null；SQLite 25/25 與 arb-engine 84/84 測試通過。

## 2026-08-22 arbitern parity continuation — truncated evidence read

- The combined read for arbitern Formula resource helpers (`Wht/Kht/Ght/Jht/Qht/Yht`) and current Formula CRUD/SQLite linkage tests was truncated during context compaction. No conclusion is accepted from that partial output; re-read the exact helper definitions and Rust ranges in narrow slices before changing or certifying behavior.
- Direct arbitern 0.0.80 evidence at pretty source lines 78964–79088: strategy insert validates expression/params before insert; strategy update fails when missing, validates replacement, detects parameter surface changes by length/name, and clears every attached Hedging `params` before updating; deleting a custom strategy rebinds attached Hedgings to the built-in manual strategy and clears params, while built-ins cannot be deleted. Metric insert/update validates numeric expressions; metric update reports missing rows; built-ins cannot be deleted. Threshold insert/update validates expression/param/notify; built-ins cannot be deleted. This confirms current Rust linkage tests should preserve active-but-unevaluable Hedgings after a strategy shape change rather than silently disabling them.
- Current Rust API handlers still expose non-arbitern mutation response bodies: strategy create returns the full resource instead of arbitern `{id}`, strategy update returns the full resource instead of arbitern `{paramsCleared}`, and metric/threshold creates similarly return the full resource. Persistence linkage itself matches the direct arbitern behavior (shape changes clear attached params; custom strategy deletion rebinds to manual; built-ins are protected), but wire-level parity still needs route/schema evidence before changing status codes and bodies.
- The SQLite suite still contains legacy `PairDefinitionKind::Strategy` / `PersistedPairTarget` persistence tests. That path is now migration-only and tombstoned by the active runtime; it must be clearly isolated or removed after migration compatibility is audited so it cannot be mistaken for a supported third live strategy model.
- arbitern dispatch evidence at pretty source lines 88370–88476 confirms mutation result semantics: `strategy.insert` forwards `{id}`, `strategy.update` forwards `{paramsCleared}`, `strategy.delete` is void; `metric.insert` forwards `{id}`, metric update/delete are void; threshold insert/update/delete are all deliberately converted to void even though the internal insert helper creates an id. Lists return `{items}` (strategy list additionally has cursor and attached count). The Rust REST transport may keep HTTP status conventions, but its JSON bodies must not invent additional business output if claiming arbitern behavior parity.
- The PWA does not consume any Formula mutation response body; it always refreshes resource lists after a successful write. Therefore changing Rust strategy/metric/threshold mutation bodies to the arbitern shapes is backward-safe for the active UI. To emit arbitern’s meaningful `paramsCleared` result, the control-state update contract must return whether the strategy parameter surface changed instead of discarding that persistence fact.
- Current `ControlStatePort::update_strategy` returns `()`, and SQLite computes `structure_changed` internally before discarding it. It currently compares parameter count plus `dimension`; the direct arbitern property used in the comparison is still obfuscated (`r(2130)`), so this field must be decoded from arbitern’s parameter schema before modifying the contract. Do not accept the earlier provisional “name” interpretation without that schema proof.
- The arbitern schema read resolves `r(2130)` as `dimension`: the strategy parameter schema is base dimension bounds plus `label` and optional `default`, and the same property is explicitly assigned as `dimension` by metric insert. Therefore Rust is correct to clear attached Hedging params only when parameter count or per-index dimension changes; label/min/max/step/default edits do not clear values. The previously provisional “name change clears” interpretation was wrong and is superseded by this evidence.
- arbitern caps a strategy at 10 parameters (`Ou = 10` and schema max 10). A fresh source read shows Rust already sets `MAX_FORMULA_PARAMS = 10` and reuses it across Formula parsing/resources; the earlier note claiming 16 was stale and is superseded. The PWA also caps additions at 10, so no fix is needed for this row.
- The decoded arbitern shape-change field is conclusively `dimension`, and SQLite already compares count + dimension correctly. `ControlStatePort::update_strategy` can safely return that existing `structure_changed` boolean with no extra query. The API needs small arbitern-shaped result DTOs (`{id}` and `{paramsCleared}`); the PWA callers ignore the values and only need their TypeScript return types adjusted.
- `control_api.rs` currently has no route-level Formula mutation response-shape tests. Add focused handler/router coverage while changing the DTOs so future UI refactors cannot reintroduce invented mutation output.
- The current PWA `writeJson` always parses a JSON body, so arbitern-void metric/threshold writes require a separate `writeVoid` helper. Existing delete calls already prove the UI is comfortable with successful no-content responses. Built-in `/restore` routes are a separate likely non-arbitern extension and remain pending direct UI/route audit rather than being silently conflated with the mutation response fix.
- Current Rust `query_opportunities` enumerates every catalog pair whose route belongs to a non-disabled account, groups compatible underlyings, but reads ticks only from the global store for pairs already activated by explicit monitor/strategy creation. Its own comment claims arbitern only activates explicit A/B combinations. That claim is not yet supported by direct arbitern evidence and creates a functional contradiction: an account-wide candidate query will normally return no rows until every candidate was manually monitored. This is now a high-priority parity row.
- The Rust candidate construction includes ordered long/short combinations, forbids spot on the short side, scales normalized contract groups, evaluates Formula metrics/sort/filter, sorts nulls last, applies per-group/global limits, and filters catalogs by enabled account routes. These mechanics must each be compared to arbitern's `market.opportunities` handler; the subscription scope question cannot be decided merely from the catalog code.
- arbitern `market.opportunities` schema (pretty lines 56850–56872) is a pure query with search, metrics, required sort, direction, optional filter, underlyings, quotes, limit, and groupLimit; its success is paged/grouped output. There is no monitor identity or explicit A/B pair in this input. This strongly contradicts the Rust comment that the query should only see manually activated pairs; the handler implementation is the remaining decisive evidence.
- Direct arbitern handler evidence at pretty lines 87615–87765 and 87997–88031: every opportunity query reads all non-disabled accounts' enabled markets from the database, constructs and caches compatible combinations from the complete pair catalog, filters by search/quotes/underlyings, derives the unique legs required by all candidate combinations, fetches their ticker maps from the shared ticker store, evaluates filter/sort/metrics, groups by normalized underlying/name, and applies group/global limits. It does not consult a persisted/manual monitor list. Therefore the current Rust “explicit A/B activation only” behavior is a real business-parity defect, not a resource-saving implementation choice.
- arbitern's candidate builder excludes a short leg unless its market/pair capabilities allow the required short behavior, rather than merely checking `market_type != Spot`. Rust's hardcoded spot exclusion is only equivalent for current static products if spot/margin capability mapping has been proven; this row remains open.
- Direct arbitern ingestion evidence at pretty lines 79370–79472: a 5-second reconciler maintains one live market service for the union of (a) Hedging legs, (b) open Episode legs, and (c) every enabled market on every non-disabled account. Each market service continuously feeds its pair catalog and chunked ticker stream into the shared hot store (`qht`). Thus opportunity queries have live data for entire enabled account products without creating per-pair monitors. arbitern does not open one independent pair task for every candidate; it consumes each product adapter's bulk ticker stream. This distinction explains why naively expanding Rust's per-pair tasks previously risked extreme memory use, but it does not justify returning empty opportunity results.
- Rust's `SubscriptionRegistry::ensure_bbo_many` already batches all newly requested symbols per `(Venue, MarketType)` into one complete desired-set command and reconciles the three shared Store allow-lists before producers emit. This is the correct place to translate arbitern's product-wide bulk ticker requirement into the repo's fixed `MarketFrame` architecture. The missing piece is a lifecycle reconciler that supplies all catalog entries for enabled account routes (plus Hedging/Episode legs), not independent candidate workers and not a query-time side effect.
- Startup currently creates public market pipelines and `SubscriptionRegistry` only after restoring account runtimes. The control API then restores monitor/Hedging legs, but no 5-second account/episode/hedging market-scope reconciler exists. `ensure_bbo_many` is additive only, so deleted monitors or disabled accounts also never shrink desired subscriptions. Correct arbitern lifecycle parity therefore needs ownership-aware reconciliation, not simply calling `ensure_bbo_many` inside the opportunity query.
- Binance Spot and USDⓈ-M market adapters currently translate every desired instrument into an individual WebSocket subscription and also start per-instrument REST warm-up/reference polling. Feeding the full catalog directly through the existing desired set would create hundreds/thousands of explicit subscriptions and polls, unlike arbitern's product-level bulk ticker stream. Product-wide opportunity parity therefore requires adapter-level bulk ingestion modes (or equivalent bounded bulk REST/WS paths) across the supported product matrix; a registry-only expansion would repeat the earlier resource-exhaustion failure mode.
- arbitern Hedging wire/handler evidence at pretty lines 57010–57045 and 88226–88313: insert accepts exactly long/short/scale/quantity/status/strategy/params and returns void; update accepts exactly id/scale/status/strategy/params, clears internal notional, and returns void; delete returns void even when no row existed; get returns `{item: null}` when missing; list returns enriched metrics plus cursor. Active insert/update performs strategy parameter completeness and active-leg uniqueness checks, while disabled rows skip those active-only checks. Compare current REST output/failure semantics next.
- Current Rust Hedging API exposes a third execution-policy surface absent from arbitern: create/update accept `execution`, list/get/create/update serialize `HedgingRecord { state: StoredHedging, execution }`, and the PWA lets users set distinct long/short slippage ticks and displays internal `keyword` / `written_notional`. arbitern fixes execution tolerance at 5 ticks and does not expose internal written notional or keyword in its public Hedging DTO. Under the user's clarified “only per-Tick + TTL may differ” rule, this API/UI surface and any persisted non-default execution value must be retired or normalized to the fixed default.
- Current Rust Hedging create/update return full records instead of arbitern void, and get returns a bare optional record rather than `{item}`. More importantly, Rust list/get accept no `metrics` formulas and return no evaluated metric values, whereas arbitern's handler enriches both via `S(..., metrics)`. This is a functional read-model gap, not merely transport naming.
- arbitern enriched Hedging schema (pretty lines 55339 and 87534–87576) is `{hedging, long:{leg,pair,position}, short:{leg,pair,position}, metrics}`. It intentionally omits SQLite-only keyword/notional and any execution policy. Metrics are arbitrary requested numeric expressions evaluated against current pair metadata, account exchange state, positions, tick maps, scale, and Hedging params. Rust needs an App read-model projection over its existing ControlState, PairCatalog, AccountMirror and TickStore rather than exposing persistence rows directly.
- Rust already has every core ingredient for the enriched read model: `AccountMirror::position`, `PairCatalogStore::get`, `TickStore::market_snapshot`, and the exported `build_formula_context` with correct short-side scaling, position notional and liquidation-risk behavior. Add a reusable Engine metric evaluator that preserves arbitern's number/null/error-string union, then let the App projection assemble pair/position fields; do not move exchange state or Formula parsing into persistence.
- arbitern metric evaluation (`EB`, pretty 56376–56410) distinguishes missing inputs from null: a referenced variable whose accessor is unavailable becomes a non-empty diagnostic string (`缺數據：…`), while an available nullable ticker remains null and valid numeric output remains a number. Rust Formula evaluation already returns `MissingVariable` versus `Ok(None)`, so this union can be represented deterministically without inventing new Formula semantics.
- arbitern evaluation failure strings are explicit (`qse`, pretty 56203; constants 55990–55995): 除數爲零, `snap 網格必須爲正`, and non-finite sqrt/exp/log/pow messages. Rust currently exposes English `FormulaEvaluationError::Display`; the Hedging metric read model needs a arbitern-facing formatter rather than changing internal error types used by logs/tests.
- Implemented and unit-tested an Engine `FormulaMetrics` evaluator that returns arbitern's number/null/error-string union and maps controlled failures to arbitern-facing Chinese reasons. The remaining read-model work is App assembly plus REST/PWA contract changes.
- The active PWA currently both submits per-leg slippage values and displays persisted execution/internal strategist state. These are live UI dependencies, so retiring the non-arbitern surface requires an atomic API-contract + component change; hiding only the backend fields would break status updates and list rendering.
- SQLite persists execution overrides in a separate compatibility table and `ControlStatePort::update_hedging` currently accepts them. To guarantee arbitern's fixed 5-tick behavior even for old databases and non-HTTP callers, normalize insert/load/update to `HedgingExecutionSettings::default()` and remove execution from the update port contract; merely removing the form would leave historical overrides active.
- Hedging mutations now accept only arbitern fields and return no content; persistence normalizes create/update/load to the fixed five-tick default, and the PWA no longer submits or displays execution overrides/internal strategist notional. Targeted SQLite + engine tests (25 + 84) and the PWA production build pass. The read endpoints still serialize the internal record shape and remain explicitly open in the completion audit.
- Hedging list/get now project arbitern's public `{hedging,long,short,metrics}` structure from ControlState + PairCatalog + AccountMirror + TickStore, return `{item}` on get, and accept up to 50 JSON-encoded metric expressions. The PWA uses the public Hedging and actual two-leg position fields. Engine 67/67, app 84/84, and PWA build pass. Remaining read-model limitations: account-level liquidation probability is not represented, and nonzero position notional falls back to fresh LastPrice then entry price because `AccountPosition` lacks an authoritative notional field; keep this row partial until those are resolved or proven irrelevant per product.
- Long-lived parity documentation is materially stale: `docs/arbitern-execution-matrix.md` still says the Rust Hedging runtime converges every 500ms, while production is per committed Tick; `docs/arbitern-0.0.80-parity.md` still claims executor/history/reconciler/funding paths are unassembled even though the current code and 84-test engine suite include them. These documents cannot be used as completion evidence until rewritten from the final code/test state.
## 2026-08-22 Strategist / Episode 證據讀取備註

- 對 arbitern `pretty.js` 的 `88820..89420` 寬範圍讀取發生截斷；該次局部輸出不用於形成結論，必須改用窄範圍逐段重讀並記錄直接證據。
- arbitern `88820..88980` 實際是 Executor：`jyt = 500` 毫秒；只處理非停用 Hedging。它從兩腿賬戶快照取持倉，分別計算多腿 `quantity - longPosition` 與空腿 `-scaled(quantity, scale) - shortPosition`，以盤口買一/賣一加減固定 `Dyt = 5` tick 生成限價單；只減倉狀態會跳過開倉方向；盤口缺失/不新鮮會發布 `book / 盤口不新鮮` 阻斷原因。任一腿存在盤口阻斷或撤單失敗時，兩腿都不繼續下新單；撤單與下單均以兩腿併發執行。該證據確認 arbitern 公開模型沒有用戶可調滑點，固定 5 tick 屬於 Executor 內部參數。
- arbitern `88980..89140` 顯示 Executor 的生產循環從數據庫選擇所有非停用 Hedging，以 500ms 週期運行；隨後進入 Settler。Settler 對已關閉 Episode 的兩腿分別補拉 `[openTime, closeTime]` 成交和現金流，按 `(timestamp,id)` 排序/去重寫入 Ledger，若策略仍存在則回填 fill 的 scale；缺少賬戶市場/交易對時以 `SettlementBlocked` 阻斷結算而不是僞造結果。
- arbitern `89140..89300` 的終局結算會把非計價資產手續費和資金流水折算成 quote；無法取得資產價格時以 `SettlementBlocked` 保留待重試。它按兩腿聚合開/平成交、手續費、資金費、峯值倉位和現金流，空腿歷史成交缺失 scale 時明確保留“缺數”語義，最後僅在完整彙總後把 Episode 更新爲 settled。
- arbitern `89300..89480` 的 Episode 關閉條件是 Hedging 目標 `quantity == 0` 且兩腿賬戶實際倉位都爲零或小於各產品最小數量/名義價值；條件需要連續保持 5 秒。若本 Episode 時間窗內完全沒有成交和資金流水，則直接刪除空 Episode；否則置爲 closing 並記錄 closeTime，等待 10 秒後做終局對賬。Settler 每 2 秒掃描，終局失敗按 Episode 至少間隔 30 秒重試。另有資金流水補漏路徑按 60 秒週期、最多向前回看 2 小時補入已開啓 Episode。
- `rg` 直接定位 arbitern Strategist 主實現起點爲 `pretty.js:90878` 的 `strategist.apply`，此前 `88820` 附近不是 Strategist 而是 Executor，後續對齊必須分別處理。
- arbitern `90620..90890` 顯示 Threshold Monitor 是獨立的 5 秒通知循環：只讀取 `notify` 已啓用且有目標值/可求值的閾值，對全部 Hedging 建公式上下文，命中時發送包含策略名、多腿、空腿和閾值描述的通知。Strategist 前置判定 `E3t` 根據當前 quantity 與目標量的差值、written/notional 一致性以及加倉/減倉各自 step 來決定是否需要動作；這不是用戶手動 PairTarget 的替代品。
- arbitern `90870..91040` 固定了 Strategist 完整主分支：僅掃描 `Running` Hedging，每 1000ms 一次；按策略表達式和 params 建上下文。表達式返回錯誤字符串時不寫目標，返回 null 時發佈 strategy 阻斷（提示檢查 `??` 兜底），返回負數時發佈阻斷；返回 0 且當前目標非零時把目標歸零。正數目標要求兩腿元數據和 LastPrice 齊全、組合價格爲正、可求公共 lot step 與最小變動步長；然後把目標名義額量化爲兩腿共同可執行的目標數量，僅當偏差超過對應加/減倉 step 才寫入。
- arbitern `strategist.apply` 使用帶 `id + Running + 原 strategy id` 條件的原子 UPDATE 同時寫 `quantity` 和 `notional`，更新成功後才插入一條 Adjustment：公式自動調倉記錄 strategy id，內部再量化/對齊型調倉不記錄 strategy id；記錄還包含 expression、notional、quantity、timestamp。生產裝配確認 Strategist、Executor、Settler、Guardian/補漏和 Threshold Monitor 是獨立生命週期任務。
- 當前 Rust `hedging_strategy.rs` 已覆蓋 Running/strategy 一致性、公式求值、零目標、組合 LastPrice、公共 lot step、量化、最小可執行步長和 Strategy/Price 兩類 Adjustment，但仍需用 arbitern 的 `l7e/u7e/pXe` 直接實現證明 `strategist_steps` 中 `10 quote` 與 `50% current` 漂移閾值完全一致，不能憑函數形狀認定。
- 當前 Rust 對公式解析/求值錯誤、缺行情/元數據等全部產生帶英文 reason 的 `Preserve`，而 arbitern 主循環對錯誤字符串及多數缺數據分支是靜默保持，只對 null 與負數主動發佈 strategy blocker。需要審計 Runtime 是否把這些 Rust `Preserve` 都發布爲用戶可見阻斷；若是，則失敗語義並未百分百對齊。
- arbitern `l7e/u7e/pXe` 直接證據確認：公共 lot step 算法與 Rust 結構一致；目標數量按 `notional / (longPrice + shortPrice*scale)` 向零量化；`executable = ceil_to_lot(max(longMinNotional/longPrice, shortMinNotional/(shortPrice*scale), lotStep))`；`drift = max(executable, 10/priceSum, 0.01*currentQuantity)`。
- 複覈 `rust_decimal::Decimal::new(1, 2)` 的含義是 `0.01`（mantissa=1, scale=2），不是 0.5；因此 Rust `strategist_steps` 的 quantity 漂移項與 arbitern 的 `0.01 * currentQuantity` 一致，上一條初讀疑點已排除。
- 當前 Rust `hedging_runtime.rs` 把 Strategist 與 Executor 合在每個 Hedging 的雙腿 Tick worker 中；這屬於已批准的“逐 committed Tick + TTL/version 去重”差異。它每次重新加載 Hedging，Running 才求策略，Running/ReduceOnly 均執行目標，並使用條件原子寫保存 Adjustment，核心寫路徑與 arbitern 對應。
- Rust `StrategistDecision::Preserve` 目前只寫 debug 日誌，沒有變成外部通知；公式解析錯誤也靜默保持。因此前述“所有錯誤會錯誤發佈給用戶”的疑點排除，但 Rust 尚無與 arbitern `strategy` blocker 事件等價的診斷通道，null/負數僅 debug，屬於可觀察失敗語義缺口。
- Rust Threshold Monitor 目前在每次腿 Tick 後 `tokio::spawn` 一個獨立任務並立即遍歷閾值、發送通知；arbitern 是單一 5 秒受控循環。高頻行情下該實現會產生無界併發通知任務與重複提醒，既不對齊 arbitern，也構成現實資源耗盡路徑，必須改爲有界/週期化生命週期。
- Rust Executor 現在在取不到 fresh pair BBO、賬戶快照、元數據或執行端口時只靜默 debug/return；arbitern 對盤口不新鮮、撤單失敗、下單失敗會發布分腿 stage/reason blocker。還需審計現有執行 report/診斷 API，補齊持久或可查詢的可觀察失敗狀態。
- Formula runtime 仍把 `account_liquidation_probability` 固定爲 None；Hedging read 投影也缺權威 notional。這兩項繼續阻止公式/讀模型宣稱百分百 arbitern 對齊。
- 當前裝配只創建一個 `HedgingRuntime`，並把 `NotificationService` 直接注入每個 Hedging worker；沒有獨立 Threshold 生命週期。arbitern 則把 Threshold Monitor 作爲與 Strategist/Executor/Settler 並列的獨立任務。修復應在應用裝配層建立一個固定 5 秒全局 Threshold 任務，避免把網絡通知阻塞到逐 Tick Hedging 執行路徑。
- 已實現上述生命週期修復：`HedgingRuntime.restore` 冪等啓動一個全局 `ThresholdMonitor`，固定 5 秒、missed tick 採用 Skip、隨運行時取消並 join；逐 Tick worker 中原有的每 Tick `tokio::spawn` 已刪除。第一次針對 Hedging runtime 的測試通過，但當前測試模塊殘留未使用 `NoopDelivery` 警告，需要用行爲測試覆蓋 monitor 或移除。
- `NotificationService` 自身按“通知渠道 + 完整消息”應用 cooldown，併發只發生在固定渠道集合內；因此全局 monitor 順序遍歷 Hedging 後調用它不會重新引入隨行情速率增長的任務數。閾值純函數已驗證四行 arbitern 消息格式和 notify/param 條件。
- 當前 Rust `EpisodeSettler/Reconciler` 已有 arbitern 的 5 秒歸零確認、10 秒終局延遲、30 秒失敗重試和 2 小時資金流水重疊窗口，終局也會重拉兩腿成交/資金費、折算並重建彙總；這部分不是空殼。
- 發現確定的 Episode 安全偏差：`EpisodeSettler::leg_is_dust` 在賬戶鏡像從未完成權威同步（revision=0）時因 positions 爲空直接返回 true；arbitern `sF` 在賬戶實例或 pair 未就緒時返回 false 並阻止關閉。Rust 必須先要求賬戶 revision>0，不能把未知倉位當零倉位。
- Rust Episode 掃描每輪硬限制 1,000 條，而 arbitern 查詢沒有該業務截斷；在超過 1,000 個 Open/Settling Episode 時會餓死後續行。需要改成可完整遍歷或至少按穩定遊標分頁，不能用擴大常量冒充語義等價。
- Rust `funding_iteration` 當前用 `funding_hour` 強制每個鐘點只執行一次；此前 arbitern 直接代碼顯示外層週期常量爲 60 秒，但仍需重讀 `_yt` 裝配段確認是否內部另有小時門控。未確認前不把這一項標成偏差結論。
- `crates/engine/src/episode.rs` 當前沒有本文件級單元測試；Episode 行爲主要由 SQLite 集成測試間接覆蓋。剛加入的“revision=0 不可判定爲 dust”安全語義需要補一個可復現測試，否則未來容易回退。
- arbitern `89470..89630` 已確認資金費補漏的真實調度：外層每 60 秒檢查一次，但用小時號去重，每個自然小時只執行一次，並在啓動後先等待 10 秒。Rust `funding_hour` + main 的 10 秒延遲/60 秒 tick 與之對齊，此項不是偏差。
- Rust main 的 Episode Settler 每 2 秒運行，Reconciler 終局也每 2 秒，資金費修復啓動延遲 10 秒後每 60 秒，均與 arbitern 直接代碼常量一致。
- `EpisodeStatePort::list_episodes` 目前只有 limit、沒有遊標；Engine crate 也沒有 adapter-sqlite dev dependency。爲覆蓋賬戶未同步的 dust 語義，最小可靠方案是把單腿 dust 判定提取爲接收 `AccountMirror/MarketStore/TickStore` 的私有純運行時函數，然後直接用未同步 Mirror 做單元測試，無需僞造龐大的 Port。
- 已把單腿 dust 判定提取並加入 `unsynchronized_account_is_not_authoritative_dust` 測試；`arb-engine-core` 定向測試通過。閾值生命週期修改後的 `arb-engine` Hedging runtime 測試也通過且無殘留 warning。
- arbitern Hedging delete handler 直接執行 SQL DELETE 並返回 void；不存在 id 時同樣成功。當前 SQLite `delete_hedging` 在 affected rows=0 時返回 NotFound，HTTP 因而不是冪等 204，屬於已確認的小型公開語義偏差。
- 已把 SQLite Hedging delete 改爲冪等，並在原子目標/Adjustment 集成測試中連續刪除兩次；adapter-sqlite 25/25 全部通過。
- Episode 領域已有 `EpisodeQuery/EpisodeCursor` 和 `query_episodes` 分頁契約，因而 Settler/Reconciler 不必受舊 `list_episodes(...,1000)` 截斷；可用穩定 `(open_time_ns,id)` 遊標完整掃描指定狀態。
- SQLite 舊 `list_episodes` 會先在內存按 status 過濾再 `take(limit)`，並限制 1..=1000；它適合兼容讀，不適合作爲後臺全量生命週期掃描。後臺任務應遷移到分頁 query，而不是放寬這個兼容接口。
- `query_episodes` 已由 Port 暴露並驗證 `EpisodeQuery`，控制 API 也以 `(cursor_open_time_ns,cursor_id)` 傳遞完整複合遊標；可以直接複用到後臺掃描，不需要改 Port。
- 已把 EpisodeSettler、終局 Reconciler 和 Open funding repair 三條後臺掃描統一改爲 `query_episodes` 複合遊標全量分頁；Engine 68/68、arb-engine 定向測試和 SQLite 25/25 通過。
- arbitern Guardian 的賬戶產品裝配直接訂閱每個 Exchange 實例的私有 fill 流；每條 fill 先經過 Guardian 記賬/歸屬，失敗只記錄單條錯誤且流繼續，然後才向外發佈 fill 事件。賬戶或產品實例死亡由獨立 Supervisor 狀態處理，不會停止其他產品。
- arbitern `86780..87120` 固定 Guardian fill 語義：只在恰好一個 active Hedging（Running/ReduceOnly）擁有該 leg 時歸屬；先用涉及腿的最新 closed Episode closeTime 作重放水位，舊/等於水位 fill 只存 Ledger 不開輪次、不調目標；非重放 fill 確保 open Episode 後再聚合；fill 全局鍵重複則不重複聚合。
- arbitern 強平/ADL 只在成交符號確實減少對應腿時生效（多腿負成交、空腿正成交）；多腿扣 `abs(qty)`，空腿扣 `ceil(abs(qty)/scale, 1e-12)`，目標再向零量化到 `1e-12` 並 clamp 到零；同時清空 written notional，Running 切 ReduceOnly，原 ReduceOnly 保持。Rust 現有 `apply_forced_hedging_reduction` 需要逐公式覈對這一 1e-12 量化，而不能只看冪等測試。
- Rust 生產接線位於 `account_runtime::persist_and_project`：每個 AccountFact 先持久化到 Ledger，再交 EpisodeProjector；這與 arbitern“先全局 fill Ledger，再按重放/歸屬決定 Episode 聚合”的順序一致，下一步需檢查異常處理是否會錯誤終止整個產品消費者。
- 已確認一個 Guardian 故障隔離偏差：Rust `run_account_fact_projection` 對任一單條 Ledger/Projector 錯誤使用 `?` 終止整個事實消費者，並觸發全局 shutdown；arbitern 對每條 fill 的 Guardian 錯誤 catch/log 後繼續消費並繼續發佈外部 fill。特別是“一個 leg 被多個 active Hedging 佔用”在 arbitern 只告警且不歸屬 Episode，Rust 當前會讓全系統退出。
- Rust 強平減倉公式也缺 arbitern 的 `1e-12` 網格：空腿直接 `abs(qty)/scale`，持久層直接相減；arbitern 空腿 reduction 向上量化到 1e-12，剩餘目標向零量化到 1e-12。需要在 Engine 計算 reduction、SQLite 原子寫 target 兩端分別固定並測試。
- 已開始修復 Guardian：事實消費者改爲逐條錯誤隔離並繼續；Engine 空腿強平 reduction 改爲除 scale 後向上量化 12 位，SQLite 剩餘目標改爲向零量化 12 位並 clamp 到零。原有測試只覆蓋整數 5−2，需要補非整除 scale/超 12 位用例。
- 已補 Engine 非整除 scale（1/3 → 0.333333333334）和錯誤方向不減倉測試，以及 SQLite 剩餘目標 12 位向零量化斷言。`account_runtime.rs` 自帶測試模塊，可繼續增加“首條投影失敗、第二條仍被消費”的故障隔離驗收。
- `PersistencePort` 只有 7 個方法，但爲完整 consumer 行爲測試還需同時構造 `EpisodeProjector` 的 Control/Episode Ports；直接 mock 成本較高。當前先以代碼結構（循環只調用不返回 Result 的 isolated wrapper）+ 全包測試固定，後續端到端重啓/故障注入驗收再補消費者連續性。
- Guardian 修復後的驗證：arb-engine-core 69/69、account_runtime 6/6 通過；SQLite 網格測試首次因測試內第二個 active Hedging 複用同腿而正確觸發唯一性衝突，刪除第一條後重跑通過。該失敗是夾具衝突，不是生產邏輯迴歸。
- SQLite `record_episode_fill` 已正確在一個 immediate transaction 中做 event 去重、按 Hedging 讀取 open Episode、按 `MAX(close_time_ns)` 阻止水位前重放、新建 Episode、校驗腿、聚合與落行；這與 arbitern Guardian 的 replay/open/dedup 順序一致。
- 仍發現 Guardian 開放輪次手續費折算疑點：Rust `normalize_fill_fee` 只處理當前 pair 的 quote/base 資產，第三手續費資產直接記 null；arbitern `aF` 會嘗試通過同 Venue 的資產/計價 pair 與 fresh LastPrice 折算。終局 Reconciler 雖可能修正，但 Open Episode 的實時聚合仍可能不一致，需讀取 arbitern callback 和 Rust conversion 路徑後修復。
- arbitern `87380..87420` 已確認 Guardian callback 每條 fill 都加載 pair catalog、全 pair 集合與當前時間，調用 `aF` 折算 fee；pair 缺失才返回 feeQuote null/baseFee 0。`aF` 支持 quote/Gate POINT|GT、base×own fill price、以及第三資產通過同 Venue 轉換 pair 的 fresh LastPrice。
- Rust 終局 `EpisodeReconciler::asset_in_quote` 已有與 `aF` 對應的第三資產轉換能力，但實時 `EpisodeProjector` 未複用，只做 base/quote。應把轉換邏輯抽成共享 Engine helper或給 Projector 增加同等異步路徑，避免 Open 與 Closed Episode 的 fee 字段口徑跳變。
- 已把第三資產換算提取爲共享異步 helper，實時 Projector 與終局 Reconciler 現在使用同一 catalog/fresh LastPrice 路徑；實時 funding 也隨之支持第三資產。新增 BNB/USDT 轉換測試通過。
- 當前生產有 22 條唯一 `(Venue,MarketType)` 公共行情物理管線；`SubscriptionRegistry` 能按 route 一次發送完整 desired set 並先統一擴容三個 Store，但它是純 additive，沒有 owner/refcount，也明確假設“控制面查詢級而非全市場級”。這正是 arbitern 產品 scope 遷移要修改的協調點。
- 大多數非 Binance/OKX/Aster 行情路由使用共享 `adapter-polling`；是否能安全承載整產品取決於其 Source 是“單個請求返回全市場後過濾”還是“按 symbol 逐個請求”。必須按 Source 類型覈對，不能直接把幾千 Pair 塞入現有 desired set。
- `adapter-polling::poll_group` 明確先按 instrument 串行循環，再逐 instrument 調 Source；reference metadata 也逐 instrument 串行請求。Bybit Futures Source 進一步對傳入 instrument 單獨請求 `/v5/market/tickers?category=linear&symbol=...`。因此把完整 catalog 直接加入 desired 會導致每秒 O(symbols) REST 請求，是不可接受的資源/限頻故障路徑。
- 要對齊 arbitern，公共行情 Port 需要顯式“產品級 bulk snapshot/stream + catalog 元數據”能力：價格循環每產品一次/少量分頁請求後只投遞 owner scope 內行；reference 直接複用 PairCatalog/批量 instruments-info，而不是按 symbol 重拉。默認 per-symbol 路徑只能繼續服務手工少量訂閱，不能承擔 Opportunity 全產品 scope。
- 裝配順序允許實現 arbitern scope reconciler：`AccountStore` 與賬戶運行時先恢復，22 條公共管線和 `SubscriptionRegistry` 隨後啓動；此時可用同一個 AccountStore 每 5 秒讀取非禁用賬戶的 `enabled_markets`，映射爲擁有者 product scope。賬戶新增/更新/刪除無需額外事件總線也能在下一輪收斂。
- 賬戶模型確實以 `RuntimeAccount.enabled_markets: Vec<MarketType>` 保存產品；但賬戶產品到公共行情 route 不是總是同名（例如槓桿產品可能複用 Spot 行情，Gate 邏輯/物理 Venue 也有映射），需要以 arbitern 產品註冊表/現有 verifier route 爲證據建立顯式映射，不能直接 `(account.venue, market_type)` 拼 route。
## 2026-08-22 PublicMarketSource inventory note

- A repository-wide `rg -l 'impl PublicMarketSource' crates/adapters | sort` output was truncated by the terminal. No implementation count or adapter conclusion was formed from that output; rerun it with bounded output before using it as evidence.
- The bounded inventory proves 16 explicit `PublicMarketSource` implementations: Binance Stock; Bitget Futures/Spot; Bybit Futures/Spot; Gate Futures/Spot/Stock and CrossEx Futures/Spot; Hyperliquid Futures/Spot; Kraken Futures/Spot; OKX Spot; plus the shared polling test/source implementation. Binance Spot/CrossMargin/USDM, OKX Swap, and Aster use separate adapter lifecycles rather than this trait.
- `PublicMarketSource` exposes only subset-based `poll(subscriptions, group)` plus one-subscription-at-a-time metadata. `AdapterCommand` currently exposes only `SetDesiredSubscriptions(HashSet<Subscription>)`. Therefore arbitern product-wide scope cannot be represented truthfully without extending the port/lifecycle; stuffing an entire catalog into the current command would also force per-instrument metadata and, for most REST implementations, per-instrument polling.
- The shared polling lifecycle confirms the resource hazard: `run_realtime` calls `poll_group`, which groups desired subscriptions by instrument and invokes the exchange source once per instrument every 1 second (5 seconds for Gate CrossEx); `run_reference` likewise fetches metadata one subscription at a time. Product-wide catalogs must not be fed through this path unchanged.
- The repository already has nine venue-level `PairCatalogPort` adapters (Binance, OKX, Bybit, Bitget, Gate, Gate CrossEx, Hyperliquid, Kraken, Aster), and `PairCatalogRuntime` atomically replaces each venue snapshot. This is the correct existing source of normalized product membership; the missing component is a product-wide ticker producer/activation scope, not another symbol catalog cache.
- Direct arbitern product-service evidence refines the lifecycle: for Binance/Aster futures, each market service always runs slow full-product requests (`premiumIndex`, all `bookTickers`, all `tickerPrices`) on the 5-second slow cadence and full 24h/funding metadata on the two-minute cadence; only the explicit `watch` set gets the one-second fast per-symbol requests/WS depth. Spot follows the same slow-full/fast-watched split. Therefore account enablement filters which market products Opportunity may compare, but it does not start the slow product ticker producer. Rust parity should add an always-running native bulk slow lane to every product adapter, while retaining current desired subscriptions as the fast lane.
- arbitern stock is a product-specific exception implemented by its own adapter: a shared `price` stream covers the catalog, watched instruments get fast quote streams, and a paced full BBO scan covers the whole catalog. This confirms the abstraction must permit each adapter to own its official product-wide transport rather than forcing one universal request shape.
- `PairCatalogEntry` currently contains normalized identity/group only; execution metadata (tick size, lot size, minimum notional) remains in `MarketStore` and is fetched by the market-data adapter. A product opportunity cannot safely become an executable Hedging unless product-wide metadata is also available or the selected legs are explicitly activated before strategy execution.
- Endpoint inventory shows many current per-symbol implementations already call an all-tickers endpoint and then filter one symbol (Bitget, Bybit, Gate spot/futures, Kraken futures, Hyperliquid), multiplying identical full responses by the number of desired symbols. These sources can expose one native bulk parse with a relatively small parser change. Binance Spot/USDM, OKX Swap, and Aster have bespoke lifecycle code; Kraken Spot and OKX Spot use explicitly symbol-scoped endpoints; stock/CrossEx need product-specific handling.
- Binance Spot/USDM and OKX Swap bespoke pollers are currently gated entirely by `!watched.is_empty()` and only publish selected symbols. However, their existing exchange-info/instruments metadata calls already return the full product and then filter it to watched symbols. arbitern instead publishes the full product metadata and slow tickers continuously. These bespoke pollers need a slow full-product lane independent of the watch set, while keeping their present fast/auxiliary/history work limited to watched symbols.
- Current Binance USDM fast path issues two REST requests per watched symbol plus WS depth, auxiliary issues three per symbol, and OKX Swap can issue four per watched symbol. This is the intended arbitern fast-watched lane, but cannot be reused for full product scope. The full lane must use official all-symbol endpoints (`ticker/price`, `bookTicker`, `premiumIndex`, product metadata) at arbitern cadence.
- Existing catalogs already duplicate Binance/OKX spot entries into `CrossMargin`, so product allow-list reconciliation can use catalog identities directly for those routes. Bybit's catalog intentionally contains Spot and linear Futures only; there is no separate Bybit CrossMargin public pipeline in the current topology.
- Parser feasibility: Bybit, Bitget, Gate and Kraken futures parsers currently locate one item in an all-product array; they can be refactored into “parse root once + parse each item” without changing field semantics. Hyperliquid's context endpoint is already product-wide but BBO/trades are per instrument, so only context-derived slow fields can be bulk without a different official transport. OKX Spot can use `/api/v5/market/tickers?instType=SPOT` for the slow lane while retaining `/ticker?instId=` for watched fast data.
- `MarketFrame` exposes `pair_id` as a public field rather than an accessor. The initial Bybit product parser test used a nonexistent `MarketFrame::pair_id` associated method; this is a test-only compile error and must be corrected to `frame.pair_id`.
- Gate Spot and Gate USDT Futures use official endpoints that become product-wide by omitting `currency_pair`/`contract`; Futures `/contracts` can provide the auxiliary funding schedule/multiplier set in one response. Gate Stock already owns a product-wide `stock.tickers` WS producer, while per-symbol orderbook polling is the watched fast lane.
- Gate CrossEx's current watched poll batches all desired symbols into one `symbols=` query and signs the request. Its product-wide behavior cannot be inferred by simply omitting `symbols`; this path needs direct arbitern/official endpoint evidence before enabling a full scan.
- Direct arbitern Hyperliquid evidence (`76880..77340`) shows the exact split: Futures all-product LastPrice comes from one `allMids` request per perp DEX on the 5-second slow cadence; all-product Mark/Index/Premium/Funding/Volume/OI comes from `metaAndAssetCtxs` on the two-minute slow cadence plus the `assetCtxs` stream; settlement schedule is recomputed globally. Spot uses `allMids({})` every 5 seconds and `spotMetaAndAssetCtxs` every two minutes plus `spotAssetCtxs`. BBO is a separately paced full scan and watched fast l2Book path. The Rust Hyperliquid bulk lane must therefore add `allMids` and context parsing, not fabricate LastPrice from mark price.
- Startup currently resets TickStore/MarketChangeHub/MarketStore to configured pairs before remote catalogs start, then creates `SubscriptionRegistry` only after all pipelines. Product-wide frames are therefore dropped unless the registry later reconciles all catalog identities into the three allow-lists. This must be one serialized union with the watched desired sets so catalog refresh and manual activation cannot erase each other.
- `MarketStore::is_warm` requires Instrument metadata for every active identity. If product catalog identities are added to MarketStore's active set without publishing all-product InstrumentMetadata, global readiness can never become true. Product-wide ticker allow-listing should initially expand TickStore/MarketChangeHub only; MarketStore remains watch/execution-metadata scoped until every adapter publishes full metadata exactly like arbitern.
- Direct arbitern Kraken evidence (`77340..77880`) confirms Futures `/tickers` is the complete five-second slow lane, while Spot makes two no-pair `tickers({})` calls (regular and `asset_class=tokenized_asset`) every five seconds. Kraken Spot maintains AssetPairs wire-key/wsname/altname maps; a Rust all-product parser cannot use raw result keys as catalog instruments without the same mapping cache.
- Binance Spot/CrossMargin parsers already accept one-or-many price and 24h payloads; adding all-book parsing lets the bespoke poller reproduce arbitern's five-second `tickerPrices + bookTickers` lane and two-minute `ticker24hr` lane with a bounded two/one requests respectively. Binance USDM required plural parsers for all price/book/premium/24h/funding endpoints; these are separate from its existing watched fast lane.
- arbitern OKX market services are located at `78033..78566`; exact endpoint/cadence behavior still needs a bounded direct read before modifying the bespoke Swap poller.
- Direct arbitern OKX evidence (`78020..78580`) is exact: Swap five-second slow lane joins `swapTickers`, `swapMarkPrices`, `swapFundingRates`, and `indexTickers`; two-minute slow lane uses `swapOpenInterests`. Watched one-second lane uses all mark prices plus per-instrument ticker/funding/index, separate BBO, and 30-second OI. Spot five-second slow lane is one `spotTickers` call; watched one-second ticker/BBO remain separate. Rust OKX Spot product polling now matches the slow ticker endpoint; Swap plural parsing and the five-call split remain to implement.
- The Aster Rust adapter currently has only watched depth WS plus desired-only exchangeInfo metadata; it has no ticker REST producer at all. arbitern Aster uses Binance-shaped product-wide futures `premiumIndex + bookTickers + tickerPrices` every five seconds and `ticker24hr + fundingInfo` every two minutes, with analogous Spot all-price/all-book/all-24h lanes. This is a real product-wide Opportunity gap, not merely an optimization.
- Direct arbitern Aster API definitions (`63180..63490`) confirm the native paths: Futures `/fapi/v3/ticker/price`, `/fapi/v3/ticker/bookTicker`, `/fapi/v3/premiumIndex`, `/fapi/v3/ticker/24hr`, `/fapi/v3/fundingInfo`; Spot `/api/v3/ticker/price`, `/api/v3/ticker/bookTicker`, `/api/v3/ticker/24hr`. The Aster crate does not currently depend on the shared polling crate, so its bespoke task should own the same bounded slow cadence without importing a second adapter lifecycle.
## 2026-08-22 Aster product-lane patch verification

- The previously truncated tool response did not mean the edit was lost: `crates/adapters/aster/src/market_data.rs` contains the independent product task, 5s/120s scheduler, native Aster bulk endpoints, product parsers, shutdown joining, and `ProductTaskStopped` error.
- The repository is heavily dirty with prior user-requested arbitern parity work. Continue with narrow edits and do not revert unrelated or overlapping modifications.

## 2026-08-22 Kraken Spot exact arbitern evidence

- arbitern 0.0.80 fetches both `AssetPairs({})` and `AssetPairs({ aclass_base: "tokenized_asset" })`, deduplicates by `altname`, and keeps three mappings: altname -> tokenized/wsname, wsname -> altname, and REST response key -> altname.
- Its slow product lane calls both `tickers({})` and `tickers({ asset_class: "tokenized_asset" })` every five seconds. REST response keys are converted through the response-key mapping before publishing Last/Bid/Ask/BaseVolume/QuoteVolume.
- Its watched fast lane partitions requested altnames into regular and tokenized requests and sends the correct `asset_class`; the WS path subscribes with wsname and maps wsname back to altname.
- Current Rust Kraken Spot only issues one request per watched instrument, does not run a product lane, does not include tokenized AssetPairs in the catalog, and assumes the first REST result belongs to the requested instrument. This is not arbitern parity.
- arbitern refreshes exchange pair catalogs on `ui = 300000` ms (five minutes). The Rust Kraken alias cache should therefore refresh on that cadence instead of refetching AssetPairs every five-second ticker poll.
- The shared Rust `PollingAdapter` already keeps its `PublicMarketSource` instance alive across product and watched calls, so the Kraken Spot source can own a synchronized five-minute alias cache without leaking Kraken protocol details into Domain or Engine.
- arbitern publishes Kraken Spot Last/Bid/Ask/BaseVolume/QuoteVolume from the same five-second product ticker response and from the same one-second watched ticker response. The shared poller therefore needs source-selectable field filtering; treating volume as a generic 120-second auxiliary lane would be a behavioral mismatch.
- Rust `PairCatalogEntry` can represent arbitern's tokenized equity grouping through `PairGroup::equity`; no new domain field is required for opportunity grouping, but Kraken catalog discovery must fetch and merge the second tokenized AssetPairs dataset.
- Rust `MarketFrame` intentionally stores only stable `PairId`, not the instrument string. Protocol tests for alias routing must compare against `market_pair_id(Venue::Kraken, MarketType::Spot, ...)` rather than inspect an unavailable string field.

## 2026-08-22 Gate Stock / CrossEx exact arbitern evidence

- arbitern Gate Stock does not subscribe only watched symbols for LastPrice. It refreshes the complete US stock catalog every five minutes, shards every discovered symbol across four `stock.tickers` WebSockets, caps each shard at 1000, and routes watched symbols to the fast publisher while all others use the slow publisher.
- Gate Stock BBO has two lanes: watched symbols are polled every second and subscribed to `stock.orderbooks`; all catalog symbols are paced across `EW = slow two-minute interval / 2`, i.e. a complete REST orderbook sweep every minute with concurrency 16. Rust currently only subscribes watched ticker symbols and issues sequential orderbook requests for watched symbols.
- arbitern Gate CrossEx uses the dedicated public CrossEx WebSocket for watched BBO and its product catalog is based on `/crossex/rule/symbols`. The current Rust watched REST endpoints are signed even though the arbitern product market plane is public; exact bulk slow-lane behavior still needs the untruncated CrossEx block before modifying it.
- The complete arbitern CrossEx block shows a more important difference: CrossEx pairs are parsed into `{exchange,business,base,quote}` and routed to Binance/Bybit/OKX/Gate/Kraken/Hyperliquid public market handles. Non-BBO upstream ticks are remapped onto the CrossEx pair; only pairs without a valid upstream route enter a rotating public CrossEx WS scan (one connection, 10-second dwell). Watched BBO gets priority on that same scanner.
- Therefore the current Rust signed `/crossex/market/tickers` polling is not a arbitern migration. Exact parity requires a cross-market routing task plus a fallback WS scanner, not merely an unsigned/bulk REST adjustment.
- Current Rust Gate stock catalog fetch is limited to page 1 with 500 rows, while arbitern paginates `page_size=500` until exhaustion and refreshes every five minutes.
- Gate Stock product ticker subscriptions can reuse the existing bounded/reconnecting WS session by feeding each shard a generated `HashSet<Subscription>`; the domain subscription is a plain venue/market/instrument/channel value. The source still needs a catalog coordinator so the four shard desired sets update every five minutes.
- Gate Stock REST orderbook payload contains only BidPrice/AskPrice, so a minute product sweep can safely run as the product Price group while continuous LastPrice remains on the four product-wide WebSocket shards.
- Gate Stock exact arbitern block `76370..76625` confirms the fifth WebSocket contract: channel `stock.orderbooks`, subscribe/unsubscribe payload is a plain symbol array, and each update carries `{symbol,bids,asks}` where bids/asks are decimal arrays. It ignores non-watched or non-catalog symbols and publishes Ask then Bid. Watched REST orderbooks run every one second with unbounded concurrency; product REST scan covers the catalog over one minute with concurrency 16.
- The four ticker shards enforce 1000 symbols per connection after arbitern's UTF-16 `charCodeAt` sum modulo 4 partition. A shard overflow keeps only its first 1000 catalog-order entries and reports the rest as unavailable for LastPrice.

## 2026-08-22 Binance Stock exact arbitern evidence

- arbitern subscribes the single global `price` equity WS channel once after a non-empty catalog is loaded; every catalog symbol's LastPrice is published, with per-symbol market-phase filtering based on exchange calendar plus the symbol's overnight/extended flags. It only subscribes `${symbol}@quote` for watched symbols.
- arbitern refreshes equity exchange info, tokenised assets, and equity calendar together every five minutes. Current Rust fetches only the first two for metadata and filters the global `price` stream down to watched symbols, so most stock opportunities have no LastPrice.
- arbitern watched BBO REST polling is every five seconds with unbounded symbol concurrency. Its product BBO sweep is paced over 15 seconds (`slow half-minute / 2`) with concurrency four, then repeated on that cadence. Current Rust sequentially polls only watched symbols through the shared one-second lane.

## 2026-08-22 OKX Swap index mapping evidence

- arbitern's five-minute SWAP instrument refresh records both `uly -> instId` and `instId -> uly`. Product `/api/v5/market/index-tickers?quoteCcy=USDT` rows are keyed by underlying/index `instId` and are remapped to the SWAP instrument before publishing IndexPrice.
- Current Rust watched path guesses the index by stripping `-SWAP`; this happens to work for simple pairs but violates arbitern's explicit “do not guess unknown index name” behavior. The product path does not request index-tickers at all.
- Rust OKX already parses the complete `/public/instruments?instType=SWAP` response for metadata, so the reference poller can own a five-minute `uly` mapping cache and use it in both watched and product index requests without changing Domain.
- `rest_protocol::IndexTicker` currently omits wire `instId` because it only supports a caller-supplied single instrument. Product parsing needs to retain `instId` and skip index rows that are absent from the explicit `uly -> swap` map, matching arbitern's behavior.

## 2026-08-22 Binance/Aster product open-interest evidence

- arbitern Aster Futures sets OI slow timeliness to ten minutes and runs a complete paced sweep over half that window (five minutes), concurrency eight. It first fetches exchangeInfo plus all premiumIndex rows, filters live perpetual supported-quote symbols, then calls `/fapi/v1/openInterest?symbol=...`; QuoteOpenInterest is `openInterest * markPrice`.
- Watched Aster OI is a separate fast 30-second lane. Current Rust watched path has no equivalent product OI sweep, and its product auxiliary lane only emits 24h/funding fields.
- arbitern uses the same structural pattern for Binance Futures (direct block locations around 71761 onward): product OI cannot be replaced by `/ticker/24hr` or premiumIndex because Binance has no bulk OI endpoint.
- Exact Binance values match Aster: OI slow timeliness ten minutes, full sweep window five minutes, concurrency eight; live `PERPETUAL` and `TRADIFI_PERPETUAL` symbols are included. Watched OI remains every 30 seconds.
- Rust's `parse_open_interest` already accepts an optional mark price and emits both base and quote OI, so the missing work is lifecycle/scheduling and symbol/mark discovery, not a new domain tick contract.
## Hyperliquid 差異定位（2026-08-22）

- arbitern 0.0.80 在 `76911` 起把 `perpDexs` 納入永續元數據狀態，並在 `77014`、`77026` 對 DEX 列表分別調用 `allMids({ dex })` 與 `metaAndAssetCtxs({ dex })`；Rust 當前永續產品輪詢只調用默認 DEX 的無參接口，因此缺少多 perp DEX 數據。
- Rust 當前 Hyperliquid 的 watched lane 對每個訂閱逐個請求 `metaAndAssetCtxs + l2Book + recentTrades`，而 arbitern 在 `76624` 起具有 `l2Book` REST/WS 管線，並在產品慢車道另有全市場行爲；下一步須從對應函數體提取節奏、標識映射和失敗語義後再改。
- arbitern 永續的產品 BBO 掃描由 `ufe` 執行：遍歷全部已發佈且未下架的交易對，在一個 `AW` 週期內均勻調度 `l2Book`，併發 8；watched BBO 另走 `l2Book fast=true` WebSocket。現 Rust 把 BBO、recentTrades、context 混在逐訂閱 REST 請求中，來源與節奏不一致。
- arbitern 永續元數據每 5 分鐘重建，DEX 列表爲默認 DEX 加 `perpDexs` 返回的命名 DEX；各 DEX 的 `allMids`、`metaAndAssetCtxs` 併發請求，名稱本身保留 API 返回的 `dex:coin` 標識。
- arbitern 現貨產品行爲：LastPrice 慢檔 5 秒，Volume 慢檔 2 分鐘，BBO 全量掃描週期爲 Ask/Bid 慢檔 10 分鐘的一半（5 分鐘），併發 8；watched LastPrice 1 秒、Volume 30 秒，watched BBO 使用 `l2Book fast=true` WebSocket。
- Rust Hyperliquid 目錄目前只請求默認 `metaAndAssetCtxs`，並把所有永續結算資產硬編碼爲 USDC；這無法表達 arbitern 通過各 DEX meta 的 `collateralToken` 解析結算幣種的行爲。
- arbitern 的具體頻率常量已確認：永續 Last 慢檔 5 秒、context 慢檔 2 分鐘、結算時間慢檔 5 秒、BBO 全量週期 5 分鐘；現貨 Last 慢檔 5 秒、volume 慢檔 2 分鐘、BBO 全量週期 5 分鐘。兩類 watched Last 都是 1 秒，watched context/volume 都是 30 秒。
- Rust 共享 polling 生命週期能夠給各來源覆寫 watched/product cadence 與字段過濾，但無法在同一個 `poll_product(Price)` 內既維持 5 秒 Last 又阻塞執行均勻鋪滿 5 分鐘的 BBO 掃描；Hyperliquid 的產品 BBO 和 watched WebSocket 應放在來源擁有的獨立 stream 任務中。
- Hyperliquid crate 目前沒有公共行情 WebSocket 實現，只有私有賬戶流；倉庫內 Binance Stock 與 Gate 已有符合統一 `LifecycleReporter`、desired watch、指數退避和有界 frame queue 的公共流模式，可在 Hyperliquid Adapter 邊界內複用該生命週期形態，但線協議必須按 arbitern 的 `subscribe/unsubscribe {type:l2Book, coin, fast:true}` 實現。
- `PairCatalogEntry` 已能保存交易所原生 `instrument`、base/quote 和 group，因此多 perp DEX 無需改 Domain；差異應限制在 Hyperliquid catalog、metadata 和 market-data protocol/stream Adapter 內。
- arbitern 將永續 `SettleInterval/SettleTimeNext` 與 watched 1 秒價格批次、產品 5 秒結算重算放在一起，而不是跟 30 秒/2 分鐘 context 一起；Rust 原先由 `parse_contexts` 每次順帶髮結算字段，頻率錯誤。實現已開始把結算幀拆成獨立生成函數。
- Hyperliquid 新公共流按同一物理 Adapter 啓動三條受控任務：watched 批量 REST（1 秒/30 秒）、watched `l2Book fast=true` WS、產品 BBO 5 分鐘均勻掃描併發 8；產品目錄通過同一 source 內的 5 分鐘緩存共享，避免每 5 秒重複拉取 `perpDexs/meta`。
- arbitern 的永續目錄初始化不是逐 DEX 拉 `metaAndAssetCtxs`：它併發請求 `perpDexs`、`allPerpMetas`、`perpConciseAnnotations`、`spotMeta` 以及各 DEX 的 OI-cap 列表；`allPerpMetas` 的數組順序與默認 DEX + `perpDexs` 對齊。Rust 目錄/緩存應改用該路徑，context 輪詢才逐 DEX 使用 `metaAndAssetCtxs`。
- arbitern 命名 DEX 分類規則已定位：`stocks|stock|indices|preipo`→Equity，`commodities`→Commodity（GOLD/SILVER/PLATINUM/PALLADIUM/BRENTOIL 映射），`FX|fx`→法幣組，`crypto`→Coin；另有 `xyz:SKHX→SKHYNIX`、`xyz:SMSN→SAMSUNG`、`mkts:USTECH→arbitern`、`mkts:US500→SPY` 映射。Rust 當前只按幣名默認分類，仍需遷移 annotations。
- 2026-08-22 公網只讀煙測中，`allPerpMetas` 返回了預期的 meta 數組；同一網絡路徑的 `perpDexs` 請求出現過 15–20 秒超時，說明適配器必須保留既有超時/重試與舊目錄快照，不能把一次 DEX 列表超時解釋成無產品。嚴格 Clippy 已通過。
- 當前環境沒有 `jq`，第二次結構化 curl 驗證未完成；該項僅記錄爲網絡煙測受限，不把失敗推斷成 Hyperliquid 協議錯誤。

## Gate CrossEx arbitern 證據（2026-08-22）

- Rust 當前 CrossEx Spot/Futures 都把 `/crossex/market/tickers` 當 watched REST 來源並簽名請求，同時把公共 CrossEx WS 只訂閱 desired；這與 arbitern 0.0.80 不同。
- arbitern 先解析 CrossEx symbol 的 `exchange/business/base/quote`，按 Binance、Bybit、OKX、Gate、Kraken Futures、Hyperliquid Futures 的原生 symbol 規則建路由。除 Ask/Bid 外，上游公開 ticker 直接改寫 pair 後發佈爲 CrossEx；可路由交易對不進入 CrossEx 掃描。
- 只有無法路由的 CrossEx symbol 進入公共 WS fallback scanner：Futures 頻道 `ticker + funding_rate`，Spot 頻道 `ticker`；均爲 1 條 scan 連接、每批駐留 10 秒。watched symbol 由專用 watch 連接持續訂閱並只提供 fast Ask/Bid。
- CrossEx Futures slow/fast：Last、Base/QuoteVolume 爲 5 秒/2 分鐘；Ask/Bid 爲 30 秒/2 分鐘；FundingRateNext、SettleTimeNext 爲 5 秒/10 分鐘。Spot 五類 ticker 均爲 5 秒/2 分鐘；watched Ask/Bid 爲 5 秒。
- arbitern 的 CrossEx candles/funding history 也轉發到上游 handle；Rust Ports 當前歷史 API 是否能複用上游需要單獨覈對，不能用簽名 ticker REST 代替實時路由。
- Rust 當前每個物理 Adapter 的 frame queue 直接進入統一 `MarketIngestor`，Adapter 之間沒有合法的 ticker 讀取/轉發端口；`MarketStoreWriter` 僅承載 reference data，不能用於實時路由。要復刻 arbitern CrossEx，路由器應位於應用裝配/統一 ingest 前後的顯式組件，而不能讓 Gate Adapter 反向依賴 Engine 或偷讀內部 TickStore。
- `TickStore` 只存 `PairId` 與 tick 值，缺少原生 symbol/venue 反向信息；CrossEx 路由映射必須由 `PairCatalogStore` 的目錄條目構建，並讓統一實時路徑按上游 `PairId` 改寫成 CrossEx `PairId`。這屬於真實架構變化，需要同步 `PipelineSpec`、架構 JSON/HTML 和架構文檔。
- arbitern `zm` 明確要求 CrossEx id 恰好是 `EXCHANGE_BUSINESS_BASE_QUOTE` 四段；Rust 目錄當前只剝離 `GATE_SPOT_`/`GATE_FUTURE_`，會把其他上游來源解析錯，必須先修正原生 identity 解析。
- arbitern 路由只複製非 BBO ticker：Futures 爲 Last、Base/QuoteVolume、FundingRateNext、SettleTimeNext；Spot 爲 Last、Base/QuoteVolume。Ask/Bid 始終來自 CrossEx watch/scan WS，不能把上游盤口直接改寫。
- 可在不破壞六邊形邊界的前提下實現：`adapter-gate` 提供純 Domain frame 的 `CrossExRouteTable`（目錄輸入、frame 輸入、派生 frame 輸出和 fallback scan watch）；Apps 負責把 PairCatalogStore 快照送入該 Adapter 組件，並在統一 ingest 邊界調用。Gate Adapter 不依賴 Engine，Engine 也不依賴 Gate。
- Rust `MarketFrame` 原本只能過濾值，不能保留原子幀語義地改寫 pair identity；已新增僅改 `PairId` 的 domain 操作，並以測試固定 source sequence、timestamp 和 payload 不變，供 arbitern CrossEx 路由使用。
- arbitern CrossEx 穩定結算幣過濾使用全局 `pr` 集合。對只含字面量字符串的混淆表做靜態提取並復現啓動時 470 次輪轉後，`i(4687)=USDC`、`i(4795)=USD1`、`i(4909)=USD`；精確集合爲 `USDT/USDC/USD1/FDUSD/USDE/USD/U`。Rust 已刪除猜測的 `USDS` 並採用該集合。
- 對可路由 CrossEx entry，Apps 可用實際上游 `PairCatalogEntry.group` 回填相同 identity 的 CrossEx 目錄 group；這比複製數百項硬編碼股票集合更穩且保持 arbitern 的“必須存在可交易上游 pair”語義。無法路由的 fallback 仍需 arbitern 本地分類表兜底。
- CrossEx 路由已按 arbitern 的 Binance/Bybit/OKX/Gate/Kraken/Hyperliquid native-symbol 規則實現；Hyperliquid 優先默認 DEX，同 base 僅在命名 DEX 唯一時選中。目錄變化每 5 秒原子重建 route + fallback scan set。
- CrossEx 公共 WS 已拆成 watch 與 scan 兩條連接：watch 只發 Ask/Bid；scan 每批最多 100 個、10 秒輪換，Futures 同時訂閱 `ticker/funding_rate`，Spot 訂閱 `ticker`。舊簽名 `/crossex/market/tickers` 輪詢路徑已從 source 移除。
- Apps 統一 ingest 邊界會先保留上游原幀，再將路由派生幀提交到同一個 `MarketIngestor`；沒有新旁路 Store 或無界通道。該數據流需要在架構契約和圖中明確增加 CrossEx Router。
## 2026-08-22 Gate CrossEx legacy cleanup

- `common/protocol.rs` no longer contains the legacy signed CrossEx REST/parser functions, but two stale tests and `MissingFundingResponse` remained; `push` was also orphaned.
- `common/ws.rs` has already been reduced to Gate Stock, leaving only mechanical stale state (`CROSS_EX_WS_URL` and unused profile parameters). CrossEx now belongs exclusively to `cross_ex/public_market.rs`.
- First focused compile passed for `arb-domain`, `adapter-gate`, and `arb-engine`; its only Gate findings were stale imports/error variants and the obsolete CrossEx signing module. The new router/application signatures compiled.
- Strict app-level Clippy next exposed two deterministic issues in the earlier Aster product OI sweep: a 105-line worker and floating-point `usize` pacing. These are implementation-quality failures, not arbitern semantic ambiguity; the pacing is being retained as an exact 5-minute sweep using integer nanoseconds.
- Gate strict Clippy reaches the new route/public stream code. Required cleanup is mechanical: eliminate the now-single-profile WS argument, use integer scan pacing, backtick CrossEx in public docs, and explicitly scope the fixed-hasher watch-channel constructor (a watch sender/receiver cannot be generic over independent hasher types).
- Gate CrossEx focused strict validation is green: `cargo clippy -p adapter-gate --all-targets -- -D warnings` and all 34 adapter tests pass.
- Gate Stock exact stream migration raises focused Gate coverage to 35 tests; strict Gate Clippy remains green. The next app-level strict pass reaches older product-wide work in OKX/Binance, not the Gate paths.
- After converting OKX item helpers to borrowed DTOs and Binance product sweep pacing to integer nanoseconds, app-level strict Clippy reaches only four application naming/documentation findings; all exchange crates now compile through this pass.
## 2026-08-22 Gate final public-path audit

- `Gate CrossEx` public websocket currently accepts optional decimals only when JSON encodes them as strings; arbitern-compatible handling must also accept numeric JSON values without silently dropping ticks.
- Gate Stock REST orderbook parsing currently emits bid and ask in one multi-tick frame, while the arbitern path invokes the tick emitter separately for ask and bid. It must be split into two one-tick frames (ask first, bid second), matching the already-migrated websocket path.

## 2026-08-22 最終完成性審計

- Opportunity 的產品 slow-lane 已正確把 Gate 邏輯 CrossEx 產品映射到物理 `Venue::GateCrossEx`，但查詢 handler 原先仍直接使用邏輯賬戶路由；這會讓 CrossEx 全產品候選泄漏或缺失。查詢現複用 `enabled_product_routes` 單一映射，定向迴歸測試固定 Gate 五產品行爲。
- 新增賬戶風險後，OKX `account` 幀合法地產生 Risk + Balance（Spot 另有 Position）；兩條舊測試仍假定 Balance 排第一或總數爲 2。測試已改爲驗證事件集合和 `Risk(None)`，不把內部事件排列誤當業務契約。
- 固定 arbitern 0.0.80 SHA 範圍內的 Formula、Hedging、Opportunity、20 產品執行/history、Ledger、Guardian、Episode、賬戶和 Operator 矩陣現均有直接證據、生產裝配和確定性測試；真實賬戶/API 當前聯網可用性繼續作爲獨立驗收邊界。
- systemd 運行態實測 Engine/PWA 都是 enabled + active/running；Engine 監聽 127.0.0.1:8787，PWA 監聽 127.0.0.1:59137。健康接口返回 `status=ok`、`trading_ready=true`、2/2 賬戶運行時 running、4 個已註冊執行產品。
- Engine systemd 通過 cargo-watch 自動重編譯，資源上限爲 MemoryHigh 1 GiB、MemoryMax 2 GiB、MemorySwapMax 512 MiB；本次觀測常駐約 770 MiB，沒有重現此前 11 GiB 失控。
- 當前公網日誌仍可出現地區網絡、上游空字段或端點漂移導致的公開行情 ProtocolError；這不改變固定版本遷移結論，也不得被隱藏爲“全部交易所當前在線”。

## 2026-08-22 arbitern account liquidation probability contract

- arbitern Formula obtains `{quantity, liqPrice, accountLiqProbability}` from each product account. `liq_risk` first derives `clamp(1 - abs(mark-liq)/mark, 0, 1)` when both mark and position liquidation price exist; otherwise it falls back to the account probability.
- arbitern clamps direct risk values with `pL(value)=clamp(value,0,1)` and reciprocal ratios with `B3(numerator,ratio)=null` for null/zero, otherwise `clamp(numerator/ratio,0,1)`.
- Bybit Futures and Spot cache `accountMMRate` from `/v5/account/wallet-balance` and private wallet updates for 90 seconds, then expose `pL`. Rust currently parses the same wallet response/private event but discards the account-level field.
- OKX Swap and Spot cache `mgnRatio` and expose `B3(1,mgnRatio)`; Gate unified Futures/Spot similarly use reciprocal maintenance ratio while standard accounts return null.
- Gate Futures only takes that reciprocal after `/futures/usdt/accounts.margin_mode` proves mode `1` or `2`, then reads `/unified/accounts.total_maintenance_margin_rate`. Gate Spot first reads `/unified/unified_mode`; only `multi_currency` and `portfolio` modes read the same unified-account ratio.
- Gate CrossEx `/crossex/accounts` is one account object, not an array. Its risk is `B3(1, maintenance_margin_rate)`. CrossEx Spot reconciles requested instruments from top-level `assets` by `(exchange_type, coin)` and does not call `/crossex/positions`; CrossEx Futures uses `/crossex/positions`.
- Hyperliquid Futures and Spot compute a clearinghouse-wide maximum risk from clearinghouse/spot state (`Lde`), and their private `webData2` stream contains the required state. Kraken Futures uses `B3(1, cached ratio)`. Products that arbitern declares `accountLiqProbability: () => null` must remain explicit null, not an invented estimate.
- Rust `FormulaLegInput` already has `account_liquidation_probability`, but both the Hedging runtime and read-model projection hardcode it to `None`. The correct boundary is an account-product risk state admitted by REST snapshots/private events into `AccountMirror`, then read by Formula consumers.

## 2026-08-22 arbitern Opportunity ownership correction

- arbitern `Ahe` derives its market scope from accounts selected with `disabled=false`, flattens their `enabledMarkets`, and reconciles that product ownership independently from watched BBO subscriptions.
- arbitern `market.opportunities` evaluates all catalog combinations in that enabled product scope, reads only the formula variables requested by metrics/sort/filter, rejects filter errors/missing values, and groups rows by the long leg's `underlying:name` before applying group and global limits.
- Rust already had product-wide slow lanes and a five-second catalog allow-list, but the allow-list incorrectly admitted every catalog route even when no enabled account owned that product. It now derives the allow-list from current non-disabled accounts and maps Gate's logical CrossEx products to their physical `GateCrossEx` routes.
- Opportunity query reads those product slow-lane snapshots without sending watched Adapter commands; explicitly saved A/B monitors still own fast BBO promotion. This matches arbitern's separate product/watch ownership rather than the stale code comment that claimed all opportunity rows were explicitly activated.

## 2026-08-22 arbitern Stock account fill polling

- arbitern Binance Stock seeds a bounded 2000-order terminal tracker from active orders plus 25 hours of paginated order/trade history, then repeats the same three-way query every 3 seconds. A terminal row is eligible only after grouped trade quantity covers `filledQty` within `1e-9`; initial terminal orders are not replayed.
- arbitern Gate Stock seeds the same tracker from active orders plus one 100-row terminal order-history page, polls both every 3 seconds, and derives fee from the symbol commission rate. Gate `time_done` is seconds and arbitern converts it to milliseconds before building the fill timestamp/id.
- Rust previously left both Stock `AccountEventStreamPort` implementations idle, so new Stock fills could not reach Ledger/Episode without a later history rebuild. Both paths now implement arbitern's initial seed, 3-second cadence, 2000-order bounded deduplication and terminal-only `AccountEvent::Fill` emission.
- The arbitern fill identity is order id plus terminal timestamp, not order id plus cumulative quantity. Binance/Gate Stock history normalization now uses the same identity; Gate history also fixes its former milliseconds interpretation of the seconds-valued `time_done` field.

## 2026-08-22 目標級重審：Executor 固定參數與可觀察失敗

- 固定 bundle SHA 再驗爲 `1ceb83b1e00d798110b54f16625fcb44110413831353b00b5ff27b4a219d0cdb`。arbitern `pretty.js:88837-88864` 把執行週期固定爲 500ms、價格侵略度固定爲 5 tick；`VK` 沒有任何外部滑點參數。
- 當前 Rust `position_convergence::LegPlanningInput` 仍公開 `slippage_ticks`，核心測試還明確證明調用者可以傳 2/8 tick；`hedging_runtime` 從 `HedgingRecord.execution` 取值。SQLite 雖會把記錄規範化爲默認 5，但核心與生產 DTO 仍保留可偏離路徑，現有完成性審計把這一項寫成 verified 的證據不足。
- arbitern `pretty.js:88939-88978` 會把不新鮮盤口按腿發佈 `stage=book` blocker；撤單失敗發佈 cancel blocker；下單被交易所拒絕發佈 place blocker，並且盤口/撤單任一腿阻斷會阻止兩腿繼續開新單。Rust 當前 `PairExecutionReport` 只在本輪函數返回，尚需證明是否進入可查詢/持久狀態；僅 debug 日誌不能直接視爲等價。
- `apps/arb-engine/src/config.rs` 與 `pair_strategy.rs` 中的逐腿 slippage 屬於舊固定監控 DTO 兼容面，按已批准差異可以繼續反序列化，但監控不能交易；它與 arbitern Hedging Executor 的固定 5 tick 必須從類型和調用鏈上隔離。

## 2026-08-22 目標級重審：Formula 資源設定與試算

- arbitern `pretty.js:78964-79116` 固定 Strategy/Metric/Threshold 寫語義；`pretty.js:88407-88473` 另有三條獨立試算 handler：`strategy.evaluate`、`metric.evaluate`、`threshold.evaluate`。它們在保存前按用戶提供的 long/short/scale/overrides/params 解析變量、讀取目錄/賬戶/行情並返回表達式、變量展開和結果。
- 當前 Rust Control API 只有 Strategy/Metric/Threshold CRUD 和 Hedging read-model 內部公式求值，沒有任何資源編輯期 evaluate 路由或 DTO。單元測試證明 AST 能求值，不能證明 arbitern 的“設定策略時即時試算”功能已遷移；完成性審計第 15-17 行因此至少爲 partial。
- arbitern Strategy/Metric evaluate 的 result 是 number/null，Threshold evaluate 的 result 是 boolean 或錯誤字符串；缺市場 pair/account 會返回結構化業務錯誤。實現應複用 Engine Formula context、PairCatalog、TickStore 和 AccountMirror，在 Apps 組裝 read model，不能把查詢職責塞進 SQLite 或 Adapter。
- arbitern `metric.list`/`threshold.list` 返回 `{items}`，Rust REST 當前返回裸數組；這是傳輸映射偏差，是否必須改動現有 REST 外形需與本項目 REST 約定一起評估，但不能再在審計中聲稱“固定 handler 契約完全一致”。

## 2026-08-22 源碼級生命週期清單複覈

- 已重新逐段固定 arbitern Formula、Hedging、Strategist、Executor、Guardian、Settler、Reconciler 與 funding repair 的輸入、週期、輸出和失敗語義；當前舊完成性審計不能繼續作爲完成證明。
- 最大生產偏差：arbitern Executor 獨立每 500ms 掃描 active Hedging；Rust Executor 仍內聯在逐 Tick Hedging worker，行情不變時不能繼續修復部分成交/單腿失敗。獲批的逐 Tick 差異只覆蓋 Strategist，不能覆蓋 Executor。
- 明確控制/資源偏差：內置 Formula update 保護過嚴；Disabled Hedging 仍錯誤允許 null 參數；Metric/Threshold list 缺 `{items}` 包裝；公開 Formula evaluate 的 missing/null/error 語義需要獨立 API 測試證明。
- 明確 Episode 偏差：同時間 fill 應按 native id 長度/字典序而不是 hash event id；缺 closeTime 的 Settling 嘗試應進入 30 秒退避；Open funding overlap 應讀取該 leg 的全局最新 funding；arbitern 公開 Episode/Hedging fills/fundings 路由與 enrich DTO 尚未完整映射。
- 異常恢復差異：arbitern 多 Hedging 同時匹配一條事實時告警並選第一條；Rust 返回 Ambiguous 並跳過。正常狀態由 SQLite 唯一約束保護，但遷移/損壞恢復語義仍不一致。
- 生產賬本重啓路徑需區分 EpisodeReconciler 的歷史重建與 `LedgerService::recover_account/backfill_execution_history`；後者目前沒有啓動調用證據，不能用前者替代證明。

## 2026-08-22 arbitern Formula 試算傳輸契約與啓動恢復邊界

- arbitern `pretty.js:46892-46930` 的 `Ur` 是 20 個產品 ID 的字面量聯合；`47380-47412` 的腿爲 `{market,pair,account}`，`56792-56815` 的試算腿把 `account` 變爲可選。Rust 試算入口此前自造 `{venue,market_type,instrument,account_id}`，現已只接受 arbitern 原生形狀並逐一固定 20 個 market ID；CrossEx 的精確拼寫是 `gate-crossex-*`。
- arbitern 沒有賬戶啓動時統一重放本地 Ledger 的流程。`87182-87371` 創建賬戶/產品，產品 Adapter 先取交易所權威 position/balance snapshot，再接 private stream；通用產品不做 startup open-order replay。
- Binance Stock `80798-80985` 與 Gate Stock `84975-85075` 是唯二啓動時 seed active/history order 去重緩存的特例，初始歷史不發佈爲新 fill；Rust 對應 Stock 輪詢已按這一邊界實現。
- Episode 歷史補拉完全屬於並行啓動的 Settler/Reconciler：`89391-89525` 負責 2 秒掃描、10 秒終局等待、30 秒失敗退避、60 秒輪詢與小時 funding gate。Rust `LedgerService::recover_account` 當前僅是未裝配 API，不應再被完成審計描述爲 arbitern 的生產啓動步驟。
- arbitern funding 某腿失敗仍在本輪結束更新小時標記，失敗腿等待下一小時；Rust `funding_iteration` 同樣在逐腿隔離錯誤後無條件寫入 `funding_hour`。

## 2026-08-22 arbitern Executor 生命週期修復

- arbitern 0.0.80 的 Strategist 與 Executor 是兩個獨立生命週期：Strategist 負責計算並持久化目標；Executor 固定每 500ms 掃描所有活動 Hedging，併發執行一次倉位收斂，不依賴新行情通知。
- Rust 舊路徑在每個 Strategist Tick 末尾直接執行收斂，導致沒有新 Tick 時無法修復部分成交、暫時失敗或賬戶事實更新後的殘差。
- 已把 Rust Executor 拆成 `HedgingRuntime` 持有的全局可取消 500ms 任務；每輪重新讀取 Hedging、BBO、賬戶鏡像、元數據和賬戶產品 Port，單個 Hedging 失敗只記錄並繼續其他條目。
- 定時迴歸同時發現生產 client order id 原爲 `q + 36 位 UUID`（37 字符），必然違反 Domain 的 32 字符上限，導致訂單在進入 Adapter 前失敗。現按 arbitern 的 `randomUUID().replaceAll("-", "").slice(0, 22)` 隨機段生成 23 字符可移植 ID。
- 迴歸要求只寫入一次 BBO，之後不再發布任何 MarketChange；初次執行後，定時任務仍必須跨過真實 500ms 週期繼續提交。
# 2026-08-23 — arbitern 0.0.80 最終完成證據（取代此前未完成判斷）

- 最終完成審計重新讀取公開 handler 後糾正一組舊結論：Strategy/Metric/Threshold 內部 mutation 函數會返回 `{id}` / `{paramsCleared}`，但 RPC handlers 在 bundle 88421–88473 全部 `asVoid`；Rust/PWA 已把這些公開 writes 改回 void，不再把內部函數返回誤當 wire 契約。
- 固定參考 bundle 爲 `arbitern-bot-0.0.80.pretty.js`，SHA-256 `1ceb83b1e00d798110b54f16625fcb44110413831353b00b5ff27b4a219d0cdb`；最終結論只針對該固定版本可觀察業務語義和五項用戶批准差異。
- 八 Venue 的賬戶創建與權益路徑已按 arbitern 錢包拓撲逐條落地：創建併發執行獨立 5 秒錢包權益探測，單錢包失敗保留賬戶並返回 `null`；嚴格權益查詢要求已保存、已驗證、未禁用且運行時 Ready，並要求全部錢包成功。
- arbitern 錢包名與拓撲固定爲：合約錢包、現貨錢包、統一賬戶、統一交易賬戶、股票錢包、跨所賬戶、鏈上錢包、共享資金池；每個 Venue 使用自身原生權益端點和公式，不再用行情同步狀態冒充私有賬戶有效性。
- 完成 opaque cursor、公開整數毫秒、raw query 數組、arbitern 專用 camelCase DTO、公開 Decimal JSON number、Metric `step`、Formula mutation void、16 metric 上限、參數槽校驗、Fill DTO、Formula evaluate、Adjustment 嵌套路由和 typed error details 的最終契約複覈。
- 舊審計關於 Strategy 創建序的判斷是誤判：arbitern 源碼明確按 `strategy.id` 升序，Rust SQLite 同樣按 `s.id ASC`；已在最終審計中糾正。
- `scripts/check.sh` 最終完整通過：workspace 524 passed、1 ignored（需真實 Binance 環境的手工基準）、0 failed；format、Clippy `-D warnings`、架構 source/HTML/runtime contract 與 Archify 確定性重生成均通過。PWA 生產構建通過。
- 賬戶適配器編譯曾在用戶服務 cgroup 的 1 GiB `MemoryHigh` 下發生持續 reclaim/linker 停滯；最終保持 `CARGO_BUILD_JOBS=1`，將軟閾值調整爲 1536 MiB，硬上限仍爲 2 GiB，swap 上限 512 MiB。該設置限制構建峯值且不改變運行時業務語義。
