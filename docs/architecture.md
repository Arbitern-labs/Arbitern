# 系統架構

本項目是 Rust 2024 Cargo workspace，使用 Domain、Ports、Engine、Adapters、Apps 六邊形邊界。架構圖 JSON/HTML 是用戶手動維護的輸入和產物；本文件是自然語言執行邊界，代碼和測試優先於舊圖。

## 運行時邊界

```text
Public WS/REST ─→ Market pipeline ─→ TickStore/MarketStore
                                      ↓ Watch
                           HedgingRuntime + pair lock
                                      ↓
                          product prepare/place Adapter

Private WS/REST ─→ AccountSupervisor ─→ AccountMirror ─→ Ledger/Episode consumers
                                      ↑
                     RepairCoordinator (333ms query / forced-fill compensation / explicit reduce)
```

Domain 保存統一行情、訂單、賬戶、卡片和賬本事實，不依賴異步 I/O 或交易所。Ports 表達快照、私有流、歷史和執行能力。Engine 負責行情狀態、賬戶監督、策略數學、數量和方向、訂單身份及純內存收斂。Adapters 只處理外部協議、認證、簽名、原生單位和連接生命週期。Apps 負責裝配、配置、進程級取消和停機 join。

## 核心與插件職責

Core 負責交易場所接入、行情與歷史資料（含 K 線和費率）、交易執行、賬本、業務判定、安全、插件平台、Core API v1 及最小控制台。控制台保留核心操作及插件管理入口。

插件以 TypeScript 在 Deno 中運行，透過 Core API 讀取授權資料，只能將自身資料存入獨立 SQLite 和小型 KV。獲明確授權時，插件可以提交卡片級命令，由 Core 驗證、受理和執行。插件不得發送原始訂單，亦不得存取交易密鑰、Core 資料庫或其他插件的資料。

1. 判定在 Core，投遞在插件。
2. 數據源在 Core，加工在插件。
3. 下單只在 Core。

## 控制面入站

`arb-control-api` 提供 HTTP 路由、靜態 PWA、認證、WebSocket 和頁面投影。Apps 注入目前的 BBO 配置和重置服務，並沿用共享取消信號啓停。預覽、分鐘線和費率歷史通過 `ControlMarketQuery` 使用既有產品路由。Engine 的 `OpportunityRuntime` 通過現有控制狀態與訂閱端口恢復、建立和刪除動態監控，經 `OpportunityObserver` 提供 Worker 狀態。控制面在邊界將 Engine 的錯誤和監控定義映射爲 HTTP 回應。

Engine 的卡片生命週期模塊統一處理控制台的建立、更新、換腿、刪除、顯式平倉、再平衡和全局設定，以及 Core v1 的設定快照與命令受理。HTTP 層負責授權、If-Match 解碼、指紋和 ETag。命令受理在 reset 鎖內重新驗證令牌，先查回執再核對版本。SQLite 經 `ControlStatePort` 在同一事務提交設定及版本，並保存回執作爲審計。完成持久化後才同步 Worker 或排入一次性再平衡。設定鎖與背景卡片持久化共用，顯式平倉由獨立修復器執行。

## 插件宿主

Apps 在控制面就緒後啓動獨立 supervisor。SQLite Adapter 透過插件持久化端口保存安裝狀態，控制 API 透過另一端口轉發管理與面板訊息。插件子進程只透過本機 Bearer Core v1 或有界的 stdin/stdout 訊框與宿主交互，Core v1 重用現有 scope、grants 與串流撤銷。實例令牌由 Core 簽發，隨插件進程退出而撤銷。見 [插件運行時](plugin-runtime.md)。

## 通知插件

內置 Deno 通知插件通過 `ctx.core.events` 消費 Core 已判定的事件，按獲批卡片與品種路由到各渠道。插件以自身 SQLite 保存游標、去重結果和回放缺口，按批准主機執行 HTTP 投遞。閾值、價格提醒及品種狀態判定留在 Engine，發佈仍沿用背景巡檢和執行鎖釋放後的邊界。

## Core 歷史查詢

Core 控制路由經本地目錄解析品種，由 `arb-history-service` 校驗窗口、透過公開行情 Port 讀取交易所資料，並管理 UTC 分鐘聚合和進程內分段快取。詳情圖使用 Core 價差歷史，缺口以分鐘線估算；溢價和已結算資金費率由費率路由提供。進階機會插件面板透過工作臺宿主讀取 Core 的 5 分鐘線。

## Venue 與產品構造

共用的靜態 `arb-venue-registry` 統一提供八所與 Gate CrossEx 的公開行情、私有帳戶、
執行／恢復、帳戶發現、錢包權益和交易對目錄。應用按產品的行情能力推導 `PipelineSpec`，
按公開帳戶能力與憑據規格推導帳戶目錄，並按控制台既有順序注入控制 API。Engine 的帳戶路由
查詢接收這份目錄。應用傳入已按產品篩選的
元數據與憑據，Adapter 配置各自的合約單位、帳戶模式與初始化步驟。Gate CrossEx 保留外部
`Gate/CrossExSpot`、`Gate/CrossExFutures` 與運行期 `GateCrossEx/Spot`、`GateCrossEx/Futures`
的身份映射，每條 CrossEx 行情管線從共享路由表獲得自己的掃描集合接收端。

Apps 按 `PipelineSpec` 核對產品身分，統一經 `start_pipeline` 啓動，並持有 join 句柄。Engine 訂閱 Registry 合併
配置、watched 與活躍行情租約的並集，先更新 Store 准入，再經 `MarketPipelineControl` 提交每條路由的完整目標訂閱。
控制 API 的行情背景會話經 `SubscriptionCoordinator` 替換或釋放單連線 BBO 租約，從 TickStore 複製快照並在鎖外編碼和發送。Engine 目錄 Worker 經同一 Port 替換 watched 範圍，經 `DerivedMarketRouter`
按目錄版本更新派生映射。Engine Consumer 對每幀同步查表，先提交並發佈原生幀，再按查表
結果順序提交並發佈派生幀。取消時關閉接收端並排空已提交幀。

啓動恢復和控制 API 共用 `account_discovery`，經 `VenueModule` 執行賬戶發現、傳輸重試與身份回填，
並共用首次驗證和舊記錄再發現的市場啓用規則。控制 API 負責請求市場列表的校驗與 HTTP 狀態碼映射，
啓動恢復直接取得可記錄的診斷訊息。通知所用的交易所和產品標籤，以及診斷生產者和保留期清理共用的
事件標識，由 Domain 定義。

控制面透過 `AuthPort` 讀寫 TOTP 與會話狀態，透過 `AccountRepositoryPort` 讀寫邏輯賬戶資料。
啓動恢復也使用賬戶 Port 取得已保存的產品配置與憑據。Apps 裝配解析控制目錄，並使用既有
`auth.json` 與加密 `accounts.json` 實作；HTTP 狀態碼、會話 Cookie 與錯誤文案由控制 API 處理。

Apps 注入由 `AccountVerifier` 實作的 `AccountPipelineFactory`，提供產品元數據就緒判斷、
已驗證的受管範圍及初始化完成的賬戶和執行端口。Engine 按啓用產品啓動 Supervisor，
經注入的 `AccountEventStreamPort` 運行私有流並傳遞取消令牌。首份成功快照後才向內存執行
Registry 註冊精確的賬戶與產品路由。範圍變更時先停止舊 Supervisor 並撤銷路由，再重建。

## 正常 Tick

Engine 的 `card_state` 保存跨 Worker 重建的卡片狀態。每次安裝 Worker 時重新初始化相位、比值數量區間與最近觀測。後臺寫入循環獨立於 333ms 原單巡檢，與卡片命令、Episode 輪次停用及人工全平收尾共用設定鎖。

Engine 的 `HedgingRuntime` 管理每張卡片的 Worker，訂閱兩腿行情 Watch。兩腿更新後讀取內存快照，按 source time、BBO、賬戶狀態、風險和當前信號取得精確兩腿組合鎖；Tick→place 不讀 ControlStatePort、SQLite 或日誌隊列，也不創建修復任務。SF/FF/FS/SS、FR/SR 的數量規劃在 Engine 分開實現，SF/SS 的 AB/pre-trade 與 Gate/Bitget 產品 pre-trade 通過共享執行端口進入原生 Adapter。

舊雙腿 `Ready` 總 gate、Episode 放行、`single_round` 目標鎖存、固定目標/網格/Formula 自動交易和週期正常下單不屬於當前架構。正常雙腿執行 Future 返回後，在組合鎖內非阻塞投遞一次結果日誌，再結束評估並釋鎖。控制面讀取內存診斷與賬本事實。

Apps 在策略和品種巡檢啓動前裝配進程內事件分發器。Engine 從既有卡片與品種判定產生類型化輸出，Tick 與修復於原組合鎖釋放後非阻塞送出。分發器分配游標並維護回放，控制 API 驗證 Bearer 權限、過濾主體和編碼 WebSocket 幀。內置通知插件消費獲批提醒事件。見 [Core v1 事件流](./core-api-v1.md)。

## 賬戶、修復和卡片

AccountMirror 保存精確賬戶產品的權威倉位、餘額、風險、訂單及 pending Intent。請求可能已發出的未知單保留原 client ID；RepairCoordinator 每 333ms 掃描，發送後至少 4.8 秒查詢原 locator，不能換 ID 重發。Tick pending 超過 8 秒的重調使用原數量和新 ID，普通最多 2 次，風險減倉最多 12 次；兩個 pending 或次數耗盡進入 stopTrade。 已取得終態的 Intent 保留爲已確認增量，直到權威倉位覆蓋：版本更新的私有流倉位幀，或一次 REST 快照——該快照須在結果確認至少一個查單間隔之後發起、請求期間該倉位 Intent 未變且數量與權威倉位一致（Binance/Aster 的 REST 倉位版本是 `updateTime`，不大於私有流事件時間，不能按版本比較覆蓋）。修復器按查單間隔重複請求快照直至覆蓋；未知訂單不受影響。

修復器不按全局目標創建普通策略批次，只執行凍結的 LIQ/ADL 剩餘腿補償及明確 close-only/reduce-only。人工全平（只減倉、目標 0）優先由此 owner 獨佔執行：Tick 不再重調原開倉，兩腿獨立減倉，後臺撤查本卡原單；舊開倉 pending 不阻塞已確認持倉，未知平倉僅阻止本腿重複發單。全平期間保護卡片分賬免受延遲 reset，風險補償不能停用或重複處理同一卡片。合約真實倉位已由外部平倉歸零但分賬殘留時，僅在人工全平的掛單檢查與新 REST 空倉覈驗後，複用持久 reset 清理本卡分賬並停用；不將未歸屬成交強行分配給卡片。缺少源時間 BBO、賬戶事實、產品能力或可執行數量時保持阻塞。卡片 reset 延遲 2.5 秒，只改變賬務投影並保留真實訂單、成交、倉位、賬本和 Episode。

跨賬號請求限流的分桶與上限取自 Domain 的 `ProductExecutionPolicy`，內存以 (Venue, bucket) 共享 key：Spot/Futures 爲 10/1000ms，Binance Stock 爲 2/1000ms，Gate CrossEx 共用 key。風險一次恢復可以 supersede 舊 pending 並清除 stopTrade/singleLeg；舊 ID 仍由原單查詢和賬本關聯，控制 active/update 不會清除 stopTrade。

## 時鐘與行情

每腿保留最近 100 個遞增交易所 source-time 樣本，按樣本間隔計算自適應 freshness 和跨腿 skew。應用啓動前 1200ms 不計算正常策略，NTP/交易所校準獨立異步啓動；聚合偏差絕對值超過 2222ms 會取消應用。NTP/HTTP 臨時失敗不僞造時鐘值，最終訂單仍受當前有效 BBO 和產品規則約束。

## 生命週期與維護例外

Engine 實作 Hedging、333ms 修復與卡片人工全平、Episode 結算與對賬、價差歷史採集、穩定幣匯率刷新和品種交易狀態巡檢。Apps 注入控制狀態 Port、訂閱協調器和有界日誌發送端，並驅動恢復和停機。
啓動時 Apps 以交易所賬戶身份呼叫 Engine 的 `recovery::restore_trading_state`。Engine 按全局帳本序號回放，再依序投影已歸屬成交、強制分攤和資金費對賬。Apps 等待恢復成功才啓動帳戶串流與交易 Worker。
Apps 注入共享 Store、既有 Ports 和取消訊號，持有任務句柄並等待退出。Episode Settler
先啓動，Reconciler 在執行註冊表就緒後加入。Application 先恢復控制面監控，再啓動匯率刷新，
恢復交易 Worker，啓動價差歷史與診斷，最後綁定 HTTP。清理未完成時跳過交易 Worker 恢復。
停機由 Application 廣播取消，依次等待控制面、交易 Worker、價差歷史、匯率與診斷退出。

Apps 啓動賬戶系統與行情管線，並持有進程級取消訊號和退出句柄。停機時停止並等待正常 Worker 和 333ms 修復器退出；賬戶系統等待產品任務退出後取消事實消費者，讓它排空已入隊事實。顯式「全部平倉並重置」讀取所有已配置賬戶產品的完整掛單、倉位和餘額，使用一次性 reduce-only 用例；只有全量成功並且寫入者退出後才清除本地交易狀態重啓，配置保留、策略停用。HTTP 將確認請求交給一次性維護用例，進度經回執 Port 持久化，成功後經獨立通知 Port 請求停機重啓。

風險和止損配置通過控制面進入共享卡片狀態；Adapter 只提供統一風險事實，不決定訂單。

原單查詢年齡與重查間隔取自 Domain 的 `ProductExecutionPolicy`。Gate CrossEx 使用 600ms，其餘產品爲 4.8 秒。

## 卡片控制的分層

Domain 的 CardOptions/CardCheckpoint/CardProfit 保存配置和控制值；ControlStatePort 由 SQLite 實現定時參數消費、緩存和手工收益。Engine 保留獨立策略累計開倉均價、positionRate、單腿再平衡規劃和提醒公式。Apps 的 HTTP 適配只調用這些用例；命令在 Worker 的內存狀態中消費，持久化與通知由後臺任務負責。停用卡片繼續運行風險判斷，顯式再平衡也在普通狀態門禁之前執行。

Binance Spot、Bybit Spot 與 Bybit Futures 共用無狀態協議配置的 WS RPC 傳輸實現，但每個產品實例擁有自己的連接、認證、隊列、重連和生命週期；不會共享交易運行狀態。發送後斷線返回不確定結果，不在傳輸層自動重放。Hyperliquid Adapter 每次提交讀取實時 mids，再應用 10% IOC 保護價；不把策略時刻 BBO 作爲重調的永久基準。

LIQ/ADL 的源 Fill、卡片分配與補償命令分別由 Domain 事實、Engine 內存規劃和 Engine 的獨立修復掃描器承載。真實分配寫入不可變賬本並進入 Episode 審計；補償不從 Tick 發起。卡片後臺持久化與查詢掃描並行，二者在同一所有者取消後 join，慢 SQLite 不延遲查單。

全局風險使用獨立 ControlState 配置，Engine 在內存緩存跨卡成本並統一計算有效閾值。Engine 的 `CardFundingRuntime` 擁有整點快照、重試與估算收益投影，經 `FundingQuotePort` 取得歷史 rate/mark。Apps 的 Port 實現複用既有 Pipeline 工廠執行一次性查詢，MarketDataAdapter 負責歷史響應解析。資金費快照和估算收益屬於可清理投影，真實資金費賬本不使用這些估值。Application 在清庫前 join 估算任務。

## Venue 模塊與產品工廠

應用的靜態 Venue 註冊表向 Aster 試點提供兩級構造入口。Venue 模塊聲明憑據欄位，並返回帳戶身份、產品能力和錢包模式。產品模塊使用運行期的 `(Venue, MarketType)`，提供公開行情、私有帳戶及執行工廠，各能力可以獨立選用。工廠只依賴 Domain 與 Ports 契約。

應用繼續持有配置、帳戶存儲、發現超時和重試、`PipelineSpec`、任務池與取消流程。Gate CrossEx 對外與存儲路由沿用現有運行期身份轉換。執行端口在構造時裝入現有應用包裝器，Tick 直接使用已註冊的執行端口。
