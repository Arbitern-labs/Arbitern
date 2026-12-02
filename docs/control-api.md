# 控制檯 API 接入契約

Core v1 的事件流、卡片狀態和卡片命令見 [Core API v1](./core-api-v1.md)。

## Core v0 只讀 REST

所有端點使用 `/api/core/v0` 前綴及 `Authorization: Bearer <token>`。缺少有效令牌回傳 401，缺少端點所需 scope 回傳 403。

| GET 路徑 | Scope | 資料 |
|---|---|---|
| `/catalog?venue=&market_type=&q=&cursor=&limit=` | `read:catalog` | 公開品種、資產、組鍵、`symbol` 和交易狀態 |
| `/catalog/groups?q=&cursor=&limit=` | `read:catalog` | 按 `(underlying, name)` 分組的目錄成員 |
| `/markets/specs?symbol=…` | `read:catalog` | 價格及數量步進、最小委託和現有公開產品規格 |
| `/markets/funding?symbol=…` | `read:markets` | 最新費率、週期、下次結算和費率觀測時間 |
| `/markets/snapshot?symbol=…` | `read:markets` | 最新完整 BBO、來源時間和序號、接收時間及新鮮度 |

目錄回傳 `{version,total,items,cursor}`，預設每頁 50 筆並限制在 1–200 筆。下一頁沿用原查詢條件及回傳的 `cursor`，值為 `null` 時已達末頁。分組的 `total` 和頁大小按成員列計算，同組可跨頁。尚無產品元資料時，目錄的 `trading_status` 為 `null`。

批次端點接受 1–64 個重複的 `symbol=venue:market_type:instrument` 參數，保留請求順序。原生品種可以包含冒號，品種身份須與目錄中的 `symbol` 完全一致。格式錯誤回傳 400，任何品種不在公開目錄時整批回傳 404。成功回傳 `{items:[{symbol,status,data}]}`。交易數值用十進制字串，時間單位為納秒。

- 規格與資金費已有資料時為 `available`，冷啓動或缺少資料時為 `unavailable`。已知無資金費的現貨及槓桿現貨回傳 `not_applicable`。費率已到達而週期或下次結算未到達時，相應欄位為 `null`。
- BBO 按接收時間和現有 2 秒窗口判定 `fresh` 或 `stale`，兩者均攜帶同幀的四個價格及數量欄位和來源時間。來源序號缺失時為 `null`。無有效完整 BBO 時為 `unavailable`；所有不可用狀態的 `data` 均為 `null`。

查詢直接使用 Core 的公開目錄、參考資料和行情內存快照，訂閱集合在請求前後保持一致。未訂閱品種可出現在目錄中，其行情及規格是否可讀取決於 Store 目前是否已有資料。

## 控制台配對報價

`GET /api/v1/markets/pair-quotes?symbol=…&symbol=…` 沿用控制台的讀取鑑權。請求須包含兩個不同的公開目錄 `symbol`，格式或數量錯誤回傳 400，未知品種回傳 404。回傳 `{bbo,funding}`，兩個陣列各有兩列，順序與請求一致，列格式與 Core v0 的 snapshot 和 funding 相同。查詢只讀內存快照，訂閱由現有擁有者維護。

截面監控在選中或切換配對時讀取其兩腿，並隨既有 30 秒刷新重新取樣。只採用取樣時標記為 `fresh` 的 BBO，任一腿缺少新鮮 BBO 或請求失敗時回退到手續費估算。總覽、配對榜、頂欄摘要、自動選對與超閾值篩選均採用歷史門檻，實時盤口只補入所選配對的當前成本與門檻。分鐘線、回歸比例和加入自選仍由原有流程處理。

## Core v0 行情 WebSocket

`GET /api/core/v0/markets/stream` 以 `Authorization: Bearer <token>` 升級，要求 `read:markets`。同一令牌最多兩條連線，超出回傳 HTTP 429。兩條連線合計最多 64 個品種名額。同一品種在不同連線分別計入名額，在同一連線內去重。

| 客戶端 JSON | 行爲 |
|---|---|
| `{"type":"subscribe","symbols":["okx:swap:BTC-USDT-SWAP"]}` | 按公開目錄整批校驗並原子替換連線的 BBO 品種。首次成功建立租約。空集合立即釋放品種，連線可以繼續使用。 |
| `{"type":"renew","lease_id":1}` | 驗證當前租約和令牌資格，續期 30 秒，回傳 `{"type":"renewed","lease_id":1}`。建議每 10 秒續期。 |
| `{"type":"resync"}` | 在當前租約重取完整快照。 |

首次訂閱、替換與重同步回傳 `{type:"snapshot",lease_id,epoch,seq:0,items}`。每次快照增加 `epoch`，每批增量回傳 `{type:"delta",epoch,seq,items}` 並將同一 epoch 的 `seq` 加一。新快照取代當前視圖。遇到跳號時發送 `resync`，重連後重新發送 `subscribe` 並以新連線上的快照建立視圖。每 200 ms 合併各品種最新的完整 BBO，只有內容或可用狀態變化才進入增量。每列的 `symbol`、`status` 和 `data` 沿用 REST 快照格式。

WebSocket 升級與續租時按身份 ID 查詢當前令牌並檢查 `read:markets` 權限。

請求錯誤回傳 `{type:"error",code}`。`symbol_quota`、`unknown_symbol` 或 `subscription_unavailable` 保留上一份租約品種。未首次訂閱的連線最多保留 30 秒。首訂後按最後一次續租計算 TTL，替換和重同步沿用當前期限。每連線最多排隊兩個輸出幀，另有最多一個寫入中的幀。佇列滿、寫入超過 2 秒、斷線、TTL 到期、令牌撤銷或服務停機均關閉流並釋放租約。暫時無法移除物理訂閱時，背景重試，連線名額立即歸還。

## 全賬戶開發清理

- `GET /api/v1/trading-reset`：返回 `phase`（`idle/running/failed/restarting/completed`）、`message` 和逐產品 `results[{account,market,message,succeeded}]`。不返回賬戶憑據。
- `POST /api/v1/trading-reset`：操作者確認後提交空對象，異步停用策略、撤單和平倉；重複運行請求返回當前進度。沿用控制面認證和寫入 CSRF。成功後應用完成後臺任務 join、清庫和重啓；失敗保留交易狀態及原單。
- `POST /api/v1/factory-reset`：初始化（設置 → 導出與關於）。提交空對象；停用下單者並把回執持久寫爲 `phase=factory` 後請求重啓；下一次進程啓動時、打開任何本地狀態前刪除控制數據目錄中除 `master.key`、`auth.key` 外的全部內容（賬戶憑據、認證與令牌、界面偏好、賬本、價差歷史和緩存）。因此無論 exec 重啓、停機出錯退出後被容器拉起還是被強制殺掉，都會完成清空；之後`GET /api/v1/trading-reset` 恢復爲 `idle`。不撤單、不平倉；已有清理正在運行時拒絕。前端隨後清空本瀏覽器 `localStorage`/`sessionStorage` 並重載。
- 清理期間拒絕其他業務寫入；失敗後允許修正賬戶配置但不能啓動 Hedging。清理包含停用的已配置賬戶與可用產品，保留現金及賬戶／策略定義，最小單位以下零頭在結果中明確列出。

交易卡片風險投影（2026-09-11，PWA 工作區）：Hedging 返回的 `long/short.risk` 含 `positionState`、`positionMetrics`、`accountMetrics`、`liquidationDistance`。每項保留原生 kind、Decimal 字符串、幣種、來源、模式、觀測時間與 `fresh/stale/unavailable` 狀態；未採集項不返回，過期項 value=null。查詢僅組合 AccountMirror、TickStore 與 MarketStore 內存，不請求交易所。詳見[風險信封與計算口徑](./adapters/account-risk.md)。舊 position.liqPrice 與 Formula 兼容字段不刪除。

倉位投影只讀取鏡像的精確方向或 OneWay 權威記錄，不再憑賬戶 revision 構造未知方向的零倉位。完整快照確認的缺失方向由 Mirror 統一補零：`risk.positionState=flat` 顯示“無持倉”；尚無權威記錄爲 `unavailable`，顯示“未同步”。有持倉但缺少具體風險字段才顯示“未採集”；賬戶級指標不隨單倉 flat 隱藏。

## 目標與當前邊界

[控制檯](/web/control-ui) 已按“交易 / 監控 / 利潤 / 交易所 / 事件 / 設置 / 日誌”七個全寬 Tab 實現，設置使用頁面內分組與詳情，後臺基礎控件使用 Ant Design 緊湊主題，倉位/訂單與成交事實/Episode/診斷長表使用 AG Grid，服務端歷史的兩腿價格及策略方向價差使用 shadcn Chart / Recharts 週期末值折線，普通事實統計使用 ECharts；底層繼續保持 arbitern 的 Opportunity/Hedging 業務語義。`arb-engine` 固定在端口 `8787` 提供同源靜態 PWA、health/bootstrap/WebSocket、動態機會與賬戶/資源 API；Vite 開發/預覽 PWA 固定監聽 `127.0.0.1:5173` 並代理到 `127.0.0.1:8787`，端口占用時不自動換號。控制服務位於 Cloudflare Access 後方：Access 是默認身份邊界，應用 HTTP 層不再保存本地用戶名、密碼或初始化 Token；TOTP 可以跳過，只有綁定後纔要求短期 Session 和寫請求 CSRF。這些狀態不進入交易 Engine 或逐 Tick 熱路徑。默認僅允許 loopback，Docker 在顯式開啓認證功能時允許容器監聽非 loopback 地址。`ARBITERN_PUBLIC_URL` 只用於通知深鏈，不能擴大控制面的監聽範圍。

當前寫操作包括保存並啓動純監控 PairStrategyWorker、新增/更新/刪除 arbitern Formula Strategy/Metric/Threshold/Hedging 資源和邏輯賬戶、管理通知與訪問令牌資源。運行期監控定義和 tombstone 寫入控制狀態並在重啓時恢復；監控只計算毛價差，不生成目標。舊 `kind=strategy`、entry/exit threshold、target quantity 與 slippage 字段僅作爲兼容輸入讀取並立即 tombstone，不進入生產交易路徑。HedgingRuntime 只由兩腿行情 `Watch` 喚醒，讀取進程內快照並取得精確組合鎖；每條已批准的腿獨立經過本產品的 pre-trade/prepare，允許一條腿沒有可執行計劃，不再使用雙腿 `Ready` 總門禁。獨立 `RepairCoordinator` 每 333ms 掃描未決訂單和顯式只減倉工作：只按原 client ID 查詢原單，或執行明確的 reduce-only 命令，不爲普通/FR/SR 倉位差創建自動補倉。一個邏輯賬戶綁定一個 Venue、一份憑據和多個啓用產品市場；新增賬戶先按各 Venue 的規則發現交易所身份、賬戶模式與產品能力；成功時探測錢包權益、加密保存並啓動各產品 Supervisor，失敗時仍加密保存爲未驗證記錄並返回脫敏診斷。產品只讀快照屬於保存後的運行時健康，不再是賬戶落盤硬門禁。API 不返回已保存的交易所 API Secret、通知密鑰或令牌摘要。

## 數據路徑

```text
PairStrategyState ─┐
AdapterStatus ─────┼─→ ControlProjection ─→ GET /api/v1/bootstrap ─→ React PWA
                                      └→ WS  /api/v1/stream ───→ 增量更新

PWA（生產）→ Cloudflare Access → 同源 `/api/v1/*` → 可選 TOTP（綁定後啓用 Session/CSRF）→ 控制面
控制服務 ─────────────→ 默認 loopback；Docker 顯式啓用認證功能後可監聽容器地址

React 賬戶表單 ─→ POST /accounts ─→ Venue 賬戶發現 Adapter
                                    ├→ 失敗 → AES-256-GCM 憑據庫（unverified）→ 失敗診斷 / 重試 / 刪除
                                    └→ 成功 → 錢包權益（每錢包 5s）→ AES-256-GCM 憑據庫 → AccountRuntimeManager
                                                                                └→ AccountSupervisor → AccountMirror → LedgerService → SQLite
React 賬戶詳情 ─→ POST /accounts/equity ─→ 已保存且 Ready 的賬戶運行時 ─→ 全錢包嚴格權益查詢

React 監控表單 ─→ POST /opportunities ─┬→ ControlStatePort → SQLite
                                       └→ SubscriptionRegistry + MarketChangeHub + TickStore
                                                               └→ runtime PairStrategyWorker ─→ ControlProjection

React arbitern 資源表單 ─→ Strategy/Metric/Threshold/Hedging API ─→ ControlStatePort → SQLite
                                                                  └→ HedgingRuntime → Account-bound execution

React 交易記錄 ─→ GET /records ─→ LedgerService → PersistencePort → SQLite

實時 Fill ──────────┬→ ExchangeEventHub ─→ WS /api/v1/exchange/fills
                    └→ LedgerService durable append ─→ EpisodeProjector → EpisodeStatePort → SQLite
策略/盤口/下單錯誤 ─→ ExchangeEventHub cooldown ─→ WS /api/v1/exchange/alerts
實時 Funding ────────→ LedgerService durable append ─→ EpisodeProjector → EpisodeStatePort → SQLite
AccountMirror + ControlState + Tick/Market Store ─→ 2s EpisodeSettler
React Episode ─→ GET /episodes[/:id][/fills|/fundings] ─→ EpisodeStatePort

Threshold Monitor（5s）─→ Threshold.notify ─→ NotificationService/cooldown ─→ Lark/Bark/Telegram
React 設置 ─→ notifications/tokens API ─→ Engine services ─→ operator state ports ─→ SQLite

process tracing ─→ OperatorLogRuntime（5s/≤200 batch）─→ OperatorLogStatePort ─→ SQLite
React/API 運行日誌 ─→ GET /log-levels + /logs + /logs/export ─→ filter + cursor / NDJSON stream
```

`ControlProjection` 是面向監控界面的只讀投影，瀏覽器不持有 `TickStore`/`MarketStore` 鎖、Tokio `watch` 或 SQLite 表。它把高頻 A/B BBO、毛價差和新鮮度狀態降採樣成可展示 DTO，併爲流式狀態分配單調遞增的 `revision`；Hedging 目標由 `ControlStatePort` 查詢，交易記錄由控制 API 通過 `LedgerService` 單獨讀取。顯式的 Store 調試端點只隨 loopback 控制面開放：它在請求時複製公共內存快照並映射穩定 DTO，不返回句柄、憑據、賬戶私有載荷或寫能力。

## 幣名映射

- `GET /api/v1/coin-name-mappings` 返回映射數組，每項含 `id`、`venue`、`kind`、`original_name`、`unified_name`。
- `POST /api/v1/coin-name-mappings` 接收上述字段但不接受 `id`，成功返回 `201` 和服務端生成 ID 的映射。
- `DELETE /api/v1/coin-name-mappings/{id}` 刪除一項，成功返回 `204`；不存在返回 `404`。

`kind` 僅支持 `spot` / `contract`。創建時按所選 Venue/類型覈對完整原生 instrument，忽略輸入大小寫並恢復目錄原樣；缺失或歧義返回 `400`。統一名去首尾空白並轉大寫，限 1–64 個 ASCII 字母、數字、`_`、`:`、`.`，不能包含兩腿分隔符。同 Venue/類型的原始名與統一名各自大小寫不敏感唯一，衝突返回 `409`。例如請求 `{"venue":"hyperliquid","kind":"contract","original_name":"xyz:SKHX","unified_name":"SKHYNIX"}`。

配置經 `ControlStatePort` 保存到 SQLite，默認空；沿用控制 API 訪問與 CSRF 邊界，不含賬戶或祕密。前端選幣讀取映射，將統一名還原爲原生品種；實際 Hedging API 仍只接受既有精確產品身份。增刪映射不修改已保存策略、不新增行情訂閱，也不改變價格/數量或執行熱路徑。

## Store 調試快照

`GET /api/v1/debug/stores`

面向人工排障的完整頁面是 `GET /debug/adapters`。它按 `Venue + MarketType`（即生產
Adapter 路由）分組：通過現有分頁 `/catalog` API 讀取每條路由的首批 PairCatalogStore
目錄條目，並通過 Store 調試快照展示最新實時幀與 REST/參考數據。空查詢只加載每路由首批預覽；
輸入 instrument/name 後會對每條路由執行服務端模糊搜索，不再只過濾前 80 條。頁面支持篩選、暫停和刷新，
同時提供目錄及行情 JSON 入口。沒有行情 owner 的按需管線仍會列出已經由目錄 Adapter 抓到的
幣對，但實時/REST 行情明確顯示爲空；頁面不會自行啓動行情 Adapter 或擴大訂閱。

- 返回當前 TickStore 的市場數、最新值數、每個 PairId 的 frame version、TickType/Decimal、source sequence、事件時間、timeliness 和接收時間，以及 MarketStore 的 Instrument/Kline/HistoricalRate 完整隻讀 JSON。
- PairId、frame version、source sequence 和所有納秒字段使用十進制字符串，避免 JavaScript 對 `u64/i64` 的舍入破壞診斷事實；Decimal 同樣保持字符串。
- TickStore 的人類可讀 pair 由當前 PairCatalog 快照映射；目錄尚未包含該 PairId 時 `pair=null`，數值 PairId 仍保留。
- PWA 只在 Store 調試面板或 Adapter 調試頁打開且未暫停時每秒請求一次；關閉面板或離開頁面會中止請求並停止定時器。端點本身不創建後臺任務，也不改變 Store、訂閱或策略狀態。
- 該端點僅隨固定 loopback 控制面開放；隱藏入口只降低界面噪聲，不作爲安全邊界。

## 訪問邊界

- 控制服務默認使用 `127.0.0.1:8787`；非 loopback 地址只有在 `ARBITERN_AUTH_REQUIRED=true` 時允許，Docker Compose 已爲容器配置該模式。
- PWA 提供可跳過的首次 TOTP 建議、設置頁綁定/移除入口與啓用後的動態碼驗證頁面；會話使用 HttpOnly Cookie，寫請求使用獨立 CSRF token。未綁定時不創建應用會話；控制目錄只保存已綁定後的 session/CSRF 摘要與加密 TOTP Secret，不保存本地用戶名、密碼或初始化 Token。
- `arbitern_` 訪問令牌保留爲可簽發、列表、改名和撤銷的自動化憑據資源；明文只在簽發響應中顯示一次，SQLite 只保存 SHA-256 摘要。它不恢復 PWA 的配對或瀏覽器會話門禁。
- 應用不自行校驗 `Cf-Access-Jwt-Assertion`；生產 origin 必須只允許 Cloudflare Tunnel 到達，並啓用 Tunnel 的 Access Token 校驗。不能直接公開 origin HTTP 端口，否則會繞過 Cloudflare 身份准入。

## 第一批必須接入的接口

### 1. 兼容快照

`GET /api/v1/bootstrap`

一次返回首屏所需的最小一致視圖：

```json
{
  "revision": 42,
  "generated_at": "2026-08-18T14:00:00.000Z",
  "opportunities": [],
  "hedges": [],
  "records": [],
  "settings": {
    "indicators": 0,
    "thresholds": 0,
    "strategies": 1,
    "statistics": 0,
    "accounts": 0,
    "notifications": 0,
    "tokens": 0
  }
}
```

該端點保留給只讀客戶端和仍由 Service Worker 緩存的舊版 PWA；當前 PWA 的首屏權威狀態由下一節 WebSocket 的 `snapshot` 事件提供。

前端類型權威入口是 [contracts.ts](/web/control-ui/src/api/contracts.ts)。Rust API 應定義自己的 DTO 並做顯式映射，不把內部 struct 的 Serde 表達直接當成長期網絡協議。

### 2. 增量流

`GET /api/v1/stream` 升級爲 WebSocket。服務端在同一連接上先發送一條權威 `snapshot`，再發送 revision 遞增的增量事件；PWA 不再執行存在競態窗口的“HTTP bootstrap → 攜帶舊 revision 建立 WebSocket”握手。

爲兼容已加載的舊版 PWA，服務端暫時仍接受 `?after=<revision>`：該模式維持舊的精確 revision 校驗，不發送 `snapshot`；新版 PWA 不再攜帶該參數。

事件是帶 `type`、`revision` 和 `data` 的判別聯合：

- `opportunity_upserted` / `opportunity_removed`
- `hedge_upserted`
- `settings_changed`
- `snapshot`（連接建立後的完整 `ControlBootstrap`）
- `snapshot_required`

服務端先訂閱投影廣播，再在同一投影鎖下讀取快照：快照讀取前已經發生的事件包含在快照中，鎖釋放後發生的事件進入該連接的發送隊列；客戶端按 revision 忽略快照已經覆蓋的重複事件，因此初始狀態與後續增量之間沒有丟失窗口。每個監控的投影任務發佈一次後等待 250ms，期間到達的策略狀態由 `watch` 合併爲最新一條，因此單個監控每秒最多約 4 條 `opportunity_upserted`；節流只在控制面投影任務內，交易 Worker 讀取自己的 `watch` 不受影響。PWA 收到的增量事件也按到達順序排隊、每 250ms 一次性歸併提交，revision 語義與逐條應用相同，`snapshot` 到達或重連時丟棄未提交的舊事件。監控快照按穩定 ID 排序，後續 `opportunity_upserted` 只原位替換同 ID 卡片，新建監控追加到末尾，實時 Tick 不再改變列表位置。PWA 詳情直接顯示投影中的當前兩腿報價，歷史圖只讀取服務端 Spread History，不再維護瀏覽器連接內的短期價格序列。服務端仍只保證連接存活期間的有序增量，不把 WebSocket 當可靠日誌；廣播接收器落後時發送 `snapshot_required` 並關閉連接，前端保留最後一次有效視圖、標記控制服務離線，2 秒後重連並接收新的同連接快照。交易記錄同時包含在初始 `snapshot`；工作臺不展示記錄列表，因此不再每 2 秒輪詢 `/records`，“導出與關於”導出快照時現讀最近記錄。PWA 的展示輪詢（策略牆、賬戶、指標、延遲、底部面板、利潤、設置等）在頁籤隱藏時全部暫停，重新可見時立即各讀一次；控制流 WebSocket 保持連接，隱藏期間改爲每 2 秒提交一次排隊事件。機會榜只在機會頁每秒刷新，其他頁面每分鐘刷新一次供頂欄計數；底部面板打開時各類先讀一次，之後只週期刷新當前標籤與訂單。

### 2.1 arbitern Exchange 實時流

- `GET /api/v1/exchange/fills` 升級爲 WebSocket，並把每筆賬戶私有實時 Fill 直接輸出爲 `{fill,leg,pairName?}`。`fill` 使用 `{id,order,pair,quantity,price,fee,feeAsset,reason,timestamp}`，`leg` 使用 `{market,pair,account}`，時間爲整數毫秒。發佈發生在永久賬本與 Episode 歸屬之前，因此沒有活躍 Hedging、重複 Fill 或後續投影失敗都不會抹掉該實時事件。
- `GET /api/v1/exchange/alerts` 升級爲 WebSocket，輸出 `{leg,stage,reason,timestamp,pairName?}`；`stage` 只允許 `strategy|book|prepare|place`。服務端按 arbitern 對同一 `(leg,stage)` 執行 5 秒冷卻。
- 兩個 Hub 都是進程內無界實時發佈/訂閱，不保存歷史、沒有 `after` 遊標，也不承諾斷線回放。持久歷史仍通過 `/records`、`/episodes/{id}/fills` 和 `/fundings` 查詢。

### 3. 運行健康

`GET /api/v1/health`

返回 HTTP 服務、策略 Worker、賬戶同步和賬戶級執行產品的當前狀態。HTTP 進程存活不等於“允許交易”：`account_sync_ready` 僅在至少有一個啓用產品的賬戶且全部賬戶運行時均有運行中產品時爲真；零 `enabled_markets` 的能力發現記錄不創建運行時，也不參與同步健康聚合。`execution_products_ready` 是完成初始快照後已註冊的精確 `AccountScope + MarketType` 執行產品數；兩者同時成立時 `trading_ready` 纔爲真。`account_runtimes` 分別統計 total/running/waiting/stopped；沒有活躍賬戶運行時、賬戶未同步或尚無執行產品時，`blockers` 分別返回 `no_accounts`、`account_sync_not_ready`、`execution_products_not_ready`。雙腿目標會逐 Tick 讀取實際倉位，並通過這些賬戶級產品執行 arbitern 風格的 Prepare → Place → Query 收斂。

`GET /api/v1/execution-api-latency`

返回八個物理交易所最近一次真實下單調用耗時；Gate 包含 CrossEx 產品，按已註冊賬戶/產品樣本的單調完成時間選最新。`source=order_request`，頂層 `generated_at` 只是本次讀取時間；每項返回 `venue/label/market_type/status/rtt_ms/measured_at`，其中 `measured_at` 纔是樣本時間。尚未下單的交易所返回 `no_sample` 和空耗時/樣本時間/產品，不用公共時間接口代替。`acknowledged` 表示原始 Adapter 接受結果；`rejected/indeterminate/failed` 保留本次失敗調用耗時，不能據此判斷成交。本地參數/認證/市場不支持錯誤不生成網絡樣本。

統一在 `AccountExecutionPorts::from_adapter_with_history` 裝配原始 `submit_order` 的計時包裝。計時包含 Adapter 組包、簽名、內部處理和請求/響應讀取，部分產品可能包含內部規則讀取；不含外層槓桿 prepare、後臺 query/cancel/requery、限次救援或私有流成交等待，因此是實際調用耗時，並非純 HTTP 網絡 RTT。正常雙腿與獨立補倉複用同一個包裝。計時後僅嘗試更新產品內存槽，競爭時丟棄診斷，不等待、不格式化日誌、不訪問隊列/SQLite、不改變原執行結果。產品停止/重建或進程重啓後樣本清空。

同一路由的 `histograms` 提供進程累計分段、執行快照的新鮮度及樣本分母。分佈返回樣本數、上下溢和納秒分位數；本地校驗錯誤單獨入桶。讀取口徑見 [延遲基線](latency-baseline.md#p1e-a-量測口徑)。

PWA 每 5 秒只讀本機樣本，標題僅爲“延遲”，列表只顯示有樣本交易所的名稱和毫秒數；不做加權平均，無樣本交易所隱藏。樣本時間、產品和請求結果保留在懸浮提示中；舊後端的 `https_request` 數據顯示等待後端更新。此版本移除公共探測任務，不會爲測速創建訂單。公共接口只能估算連接表現，不能據此精確推導下單鑑權、業務校驗或撮合耗時。

### 4. 邏輯賬戶生命週期

2026-10-12 用戶確認綁定行爲調整：密鑰格式、簽名、權限或網絡驗證失敗均不拒絕保存。必填字段、通用長度、別名唯一性及支持的產品路由仍校驗。失敗記錄爲 `verification_status=unverified`，`exchange_account_id` 與 `verified_at` 爲空，產品集合爲空，不啓動同步或執行；`discovery_error` 返回當前進程的脫敏失敗原因。重啓後未停用的未驗證記錄會嘗試一次發現並更新診斷，顯式“重試驗證”可再次檢查。驗證成功後綁定真實 UID、重新加密 AAD，並採用首次創建的產品啓用規則；真實身份衝突則保留失敗記錄供刪除。列表/創建/刷新/刪除的兼容資源 ID 在沒有真實 UID 時使用本地 `id`，成功後使用交易所 UID；診斷 API 始終使用本地 `id`。

賬戶響應中的 `verification_status=verified` 與 `verified_at` 是“最近一次完成交易所身份與產品能力發現”的歷史事實；當前連接狀態必須讀取 `runtime.phase` 及其 `markets[].status_message`。`phase=running` 只表示同步任務仍在運行；`markets[].degraded=true` 表示該產品最近一次 REST 快照失敗、賬戶鏡像停在 `last_snapshot_at`，`status_message` 附帶脫敏原因。界面據此顯示“同步異常”而非“已同步”，並在策略卡片 `execution_diagnostic` 中優先返回 `code=account-sync-degraded`（僅次於 `instrument-halted`），避免把過期鏡像導致的“可平倉位不足”等派生提示當作根因。交易所撤銷 Key 後，保存記錄仍存在，產品初始化或初始快照會保持 `starting` 並按 1–30 秒退避重試，直到恢復或賬戶被停用。Binance 基礎診斷把 `-2008 Invalid Api-Key ID` 獨立映射爲 Key ID 無效/環境不匹配；`-2015` 仍只能表明 Key、出口 IP 或接口權限中的至少一項被交易所拒絕，不能由客戶端僞造更細結論。

- `GET /api/v1/account-routes` 返回 arbitern 八個邏輯 Venue 的 20 條產品路由及其憑據類型；Gate CrossEx Futures/Spot 歸屬 Gate 賬戶，Aster 暴露 Futures/Spot，所有 Venue 均不返回幣本位產品。
- `GET /api/v1/egress-ip` 返回本服務訪問交易所的公網出口 IP（`{"ip": "…"|null}`）。進程啓動時即在後臺經公共回顯服務探測並緩存，失敗每 30 秒重試，探測成功前返回 `null`；添加賬戶頁據此提示用戶把該 IP 加入交易所 API Key 白名單；頁面取到非空 IP 後在本標籤頁內緩存，再次打開添加賬戶頁不再請求。
- `GET /api/v1/accounts` 對齊 arbitern 列表 wire，返回 `{items:[...]}`；每個 Venue/賬戶只返回一行公開賬戶字段。運行診斷使用獨立的 `GET /api/v1/account-diagnostics`，其中按市場返回階段、成功時間、計數和脫敏 `status_message`。schema v3 已按 arbitern 把交易所 UID 與用戶別名分離持久化，併爲 v1/v2/早期 v3 提供確定性遷移。
- `POST /api/v1/accounts` 請求包含 Venue、全局唯一賬戶別名和產品憑據；OKX/Bitget 需要 Passphrase，Hyperliquid 使用 API Wallet 私鑰並僅在需要時填寫可選子賬戶地址，主賬戶 owner 由服務端通過 `userRole` 自動解析，Aster 只接收 EVM 私鑰並派生賬戶地址，Kraken 使用獨立的 Spot/Futures 兩組 API Key/Secret。發現返回的交易所 UID 寫入 `exchange_account_id`，用戶別名只用於展示。除 Hyperliquid 外，空 `enabled_markets` 會以發現產品作爲初始啓用集合；Hyperliquid 創建只把發現結果寫入 `available_markets`，初始不啓用產品，必須在賬戶設置中明確啓用後才啓動同步。發現成功後，服務端按各 Venue 的錢包拓撲併發查詢權益；每個錢包獨立 5 秒超時，單錢包失敗在創建響應中返回 `equity:null`，不阻止保存。成功響應爲 `{id,created,wallets:[{name,markets,equity}]}`。保存前若已存在相同 `(Venue, exchange_account_id)`，返回包含既有 alias 的衝突；重複 alias 單獨拒絕。只有兩個併發創建在 insert 時競爭同一主鍵，後到請求才返回既有賬戶及 `created:false`。已啓用產品的運行時隨後獨立取得快照、連接私有流/輪詢並報告狀態。
- `POST /api/v1/accounts/equity` 接受 `{id,venue}`，只允許已保存、未停用、發現無失敗且運行時 Ready 的賬戶。它併發查詢該 Venue 的全部 arbitern 錢包，任一錢包失敗則整個請求失敗；成功返回 `{items:[{name,markets,equity}]}`，其中 `equity` 是 JSON number，不執行 5 秒降級，也不把失敗改成 `null`。
- `PUT /api/v1/accounts/{id}` 只更新當前系統支持的 `enabled_markets` 與 `disabled`，更新成功後原子替換該邏輯賬戶的產品運行時集合。它不重新解釋交易所權限，也不以一次產品快照成敗阻止用戶停用或收縮賬戶；實際可用性繼續由各產品運行時報告。
- `POST /api/v1/accounts/{id}/credential?venue=...` 更換 API 密鑰，請求體 `{credential}` 與新建賬戶相同。服務端先用新憑據重新發現身份與產品，確認仍是同一個交易所賬戶 ID 後才替換密文、更新密鑰提示與產品能力並按刷新流程重建運行時；新憑據驗證失敗返回發現錯誤，屬於另一個賬戶返回 `account_identity_changed`，兩種情況原憑據與運行時都不變。未驗證賬戶換新憑據後按首次驗證規則啓用產品。
- `POST /api/v1/accounts/{id}/refresh?venue=...` 使用已加密保存的憑據重新拉取交易所身份、賬戶模式和產品能力。請求失敗時保留上次成功的 `available_markets` 與現有健康運行時；成功時把 `available_markets`、`wallet_profile`、資金權限狀態和更新時間原子寫入賬戶持久庫，移除已被撤銷權限的啓用產品並重建運行時，但不會自動啓用新發現產品。已驗證賬戶正常啓動和普通 PUT 只讀取這份持久能力；未驗證賬戶啓動或顯式刷新會嘗試發現，驗證成功前 PUT 返回 `account_identity_pending`。賬戶詳情頁提供“重新拉取賬戶信息”操作。
- `DELETE /api/v1/accounts/{id}` 停止該邏輯賬戶的全部產品 Supervisor，並刪除加密賬戶記錄；不存在返回 404。
- Binance 先簽名讀取 `/api/v3/account` 取得賬戶身份，再讀取 `/sapi/v1/account/info`。Portfolio Margin 統一賬戶按 arbitern 不再請求 `apiRestrictions`，直接發現 USDⓈ-M、Spot、Stock；Classic 才請求 restrictions，由 `enableFutures` 發現 USDⓈ-M、`enableSpotAndMarginTrading` 發現 Spot，並始終發現 Stock。不要求 arbitern schema 外的 `enableReading/enableWithdrawals`，`enableMargin` 不映射獨立產品。Binance `-2015` 本身仍無法區分錯誤 Key/Secret、IP 不在白名單或接口權限不足。
- Bybit 調用 `v5/user/query-api`：`readOnly=0` 且 ContractTrade/Derivatives 任一數組非空時發現 linear Futures，Spot 數組非空時發現 Spot；不再要求數組中出現指定字符串。arbitern schema 外的可選 `Wallet.Withdraw` 只記錄爲非阻斷提示。不額外發現 Cross Margin，`inverse`/Coin-M 不進入候選、快照或私有流。錯誤碼 10002 單獨解釋爲本機時間戳超出接收窗口。
- OKX 按 `account/config` 的 `uid`、`perm`、`acctLv` 判斷：按逗號拆分權限且不裁剪空白，精確要求 `trade`，其中 `acctLv=1` 只發現 Spot，2/3/4 再發現 Swap。Bitget Classic 由 `coow`/`stow` 分別發現 Futures/Spot，UTA 只由 `uta_trade` 同時發現兩者；`cpow`、`permType` 與 `uta_mgt` 僅診斷。Gate 不再請求 `account/main_keys`，只按各賬戶端點成功、Stock `user_exists` 與 CrossEx account mode 發現產品（Futures 賬戶未激活返回 `USER_NOT_FOUND` 時仍發現 Futures，餘額按 0），不因寫權限或白名單誤拒絕。Hyperliquid 驗證 signer/owner/sub-account，並在未填賬戶地址時檢查 Spot 和所有 Perp DEX；誤填 API Wallet signer 仍按留空防呆。Aster 只以 Futures `balance` 成功發現 Futures/Spot。Kraken 只以 Spot `Balance` 與 Futures `accounts` 成功發現 Futures/Spot。賬戶發現失敗阻止運行時啓動，不阻止憑據保存；響應中額外可讀的資金權限只作提示，不參與產品發現。
- 服務端對 Venue 級賬戶發現設置 15 秒總超時；僅當 Adapter 返回瞬時網絡 `Transport` 錯誤時，在同一總超時內等待 250/750 毫秒後最多重試兩次。交易所明確拒絕、簽名/輸入錯誤不會重試，最終網絡錯誤只返回脫敏分類（超時、連接重置、響應截斷、DNS/Fake-IP 或 TLS），不會暴露簽名 URL。保存後的 `AccountSupervisor` 再按產品取得初始快照；失敗保留賬戶並寫入產品運行狀態，隨後按 1–30 秒退避重試。
- 賬戶請求若攜帶舊 `coinm_futures` 值，服務端返回 `coinm_temporarily_unsupported`。啓動升級會從混合賬戶中移除該舊產品；只剩幣本位的邏輯賬戶會被移除，避免繼續顯示虛假的同步狀態。
- 保存的祕密均使用 AES-256-GCM 和 schema v3 邏輯賬戶身份 AAD 加密；Unix 目錄權限爲 `0700`，主密鑰與賬戶文件爲 `0600`。同一記錄持久化 `available_markets`、`wallet_profile`、`funds_permission_enabled` 與 `verified_at`，前端賬戶 API 只投影這些穩定字段，不從運行時內存推導權限。v1/v2 記錄原子升級，短暫寫出的缺少 `identity_verified` 的 v3 記錄按 `false` 兼容讀取並規範化補寫；舊 Gate CrossEx 同憑據記錄併入 Gate，遷移記錄和未驗證新記錄會在啓動時執行一次 discovery，成功取得真實 UID 後重新加密；驗證通過的賬戶才註冊運行時。運行時按 `enabled_markets` fan-out。Spot/Stock 與 Hyperliquid Spot/Futures 的賬戶餘額/風險同步不依賴受管幣對元數據；其他衍生品仍等待本產品至少一個受管 Instrument 後執行初始快照、REST 對賬和私有流重連。賬戶狀態 API 只返回已啓用產品的非零餘額，並攜帶 `market_type`；賬戶詳情頁即使沒有 running 市場也加載賬戶狀態，餘額與倉位分開顯示，賬戶同步狀態不再稱爲市場同步狀態。

### 5. 動態機會與監控策略

- `GET /api/v1/markets?search=...&limit=...` 對齊 arbitern `market.pairs`，返回 `{items:[{market,pair}],total}`，默認 20 條、上限 100 條。PWA 的錄入選擇器使用獨立的 `GET /api/v1/catalog?search=...&cursor=...&limit=...&venue=...&market_type=...&kind=...` 目錄分頁；不傳路由時在全目錄搜索。搜索忽略大小寫以及 `/`、`-`、`_`、空格，按規範化後的精確、前綴、包含順序排序，所以 `t/usdt` 可直接命中 `TUSDT`。`kind` 由 Domain 根據採集時已記錄的 `market_type` 統一映射：Spot/CrossExSpot 爲 `spot`，Swap/USDM/Futures/CrossExFutures 爲 `contract`，CrossMargin 爲 `margin`，其餘爲 `other`；目錄響應以新增扁平 `kind` 字段返回，原生身份及分組字段不變。篩選發生在排序、total 和 cursor 分頁前，非法 kind 返回 400；舊 SQLite JSON 無需增加字段或遷移，也能從原生市場類型恢復分類。PWA SF/FF/FS/SS 僅查詢普通現貨/合約，不把借幣或股票產品混入。添加與編輯策略先輸入單幣或 A-B 幣種組合，再按類型和交易所自動匹配產品及默認錢包，不提供賬戶下拉；具體匹配、默認順序與編輯保留規則見[策略卡片](./strategy-card-capabilities.md#簡化策略配置2026-09-17)。沒有可用錢包的公開幣種仍可展示，但不能提交策略。`GET /api/v1/catalog/stats?venue=...&market_type=...&instruments=A,B` 返回請求品種的 24h 成交量、成交額與平臺持倉（`MarketStats` 數組，Decimal 爲字符串，最多 100 個品種），後端按品種緩存 60 秒、只讀不訂閱行情；不支持或讀取失敗的品種不出現在結果中，來源見 [Adapter 數據契約](./adapters/README.md#選品用-24h-統計2026-10-18)。`GET /api/v1/market-routes` 返回目錄去重路由，`GET /api/v1/opportunities` 返回啓動註冊集合。
- 八個交易所 crate 實現 9 個物理 `PairCatalogPort`：arbitern 八個邏輯 Venue，另加 Gate CrossEx 獨立公共協議源。程序啓動先從 SQLite 恢復上次成功目錄，靜態配置只補齊不存在的種子；隨後首刷並每 5 分鐘更新，成功響應只 upsert 實際返回條目，本次缺失項不刪除、不停用且不參與交易判斷。失敗時保留緩存，並按 1–30 秒指數退避重試。Aster Futures/Spot 分別讀取 v3 `exchangeInfo`，公共 WS 使用 `depth20@100ms` 原子更新 BBO。
- `POST /api/v1/opportunities` 接受目錄中的兩個不同 BBO 市場，以及可選非負 `key_spread_threshold_bps` 和可選正數 `regression_ratio`（不同標的組合的比值迴歸基準，只用於展示，不參與交易；`PUT /api/v1/opportunities/{id}` 同樣接受，未提供時清空）。前端對按比值顯示且尚無迴歸基準的自選組合，在第一份實時行情到達時用兩腿比值寫入一次；之後卡片、詳情與圖表顯示相對它的偏離 %，新建規則默認以它爲迴歸比例。服務端在啓動 Worker 前由 `SubscriptionRegistry` 把選中幣對加入對應產品管線的完整 desired 集合，並同步 reconcile TickStore、MarketStore 與 MarketChangeHub allow-list；Hub 保留既有 receiver，只爲新增 PairId 創建 Watch，並只爲明確歷史 owner 的腿按需建立逐幀流。因此搜索結果不是無法訂閱的展示佔位。
- `PUT /api/v1/opportunities/{id}` 使用同一請求結構編輯運行期監控。服務端保留原 ID 與 `created_at_ns`，先校驗並激活新兩腿，再原子替換 SQLite 定義和切換 Worker/Projection；新 Worker 啓動失敗會恢復舊定義和舊任務，因此不會用“先刪後建”丟失該 ID 下的價差歷史。由 `strategy.json` 啓動的固定監控不轉換爲運行期定義，修改它仍需更新配置並重啓。
- `GET /api/v1/opportunity-feed` 是 PWA 機會頁的上游推送讀取端點：`arb-engine` 只讀拉取由 Apps 注入 `arb-control-api` 的機會源 `/api/opportunities`（價差榜與資金費差榜各前 100 行，帶 `maxAgeMs=30000` 只取兩腿盤口 30 秒內更新的組合，低於成交額門檻而停採的市場不推送），按 `marketId` 去重拆成單腿，並按上游每腿的資產身份 `identity` 分組（缺失時回退 `asset`；同名不同資產如 `CAT` 迷因幣與 Caterpillar 股票分成兩組，`base` 都顯示爲 `CAT`，不會互相組合），只保留本系統支持的永續產品（如 MEXC 被丟棄），每條永續腿的資金費優先取上游 `pairFunding[行id].long/short` 中狀態爲 `current` 或 `disconnected`（斷開時保留的最後觀測）的數據（價差榜行內 `funding` 只在兩腿都有效時才非空），否則回退行內比較字段，等待結算的過期費率顯示爲無資金費；資金費榜失敗時只少了該榜的行；上游不可用時 502。返回 `{ source, coins: [{ base, observed_at, legs: [...] }] }`，每條腿爲 `RegisteredMarketView` 身份字段加 `bid`、`ask`、`price_unit`、`volume_24h_quote`、`funding_rate`、`funding_interval_hours`（類型見 `web/control-ui/src/api/contracts.ts` 的 `OpportunityFeed`）。PWA 每秒輪詢；仍保留對舊服務 404 的兼容處理，顯示“機會源未接入”並改爲每分鐘重試。該數據只用於挑選，加入自選仍走 `POST /api/v1/opportunities`，不進入交易熱路徑。
- 機會源上游的 `bid/ask` 已按 `priceMultiplier` 換算爲單個標的，`comparisonBid/comparisonAsk` 再統一爲 USDT。本端點直接用後者作爲展示 `bid/ask`，`price_unit` 固定爲 1，不再乘除倍率；缺少比較價的腿不回退到原生報價。原生 `venue/market_type/instrument/quote_asset` 保留，數量倍率單獨放在 `group.divider`，用於加入前提示。表格的“中位價差”繼續按兩腿比較價的中間價計算對稱百分比，與上游 `spreadBps` 的買賣盤口可成交價差口徑不同。
- `POST /api/v1/opportunity-query` 是保留的純讀兼容能力。目錄只提供候選分組元數據，服務端只對 TickStore 中當前明確訂閱且仍新鮮的組合求值；查詢本身不啓動行情，也不把完整目錄提升成監控範圍。當前 PWA 不調用該端點，也不把派生候選混入監控欄；監控欄只顯示用戶手動創建或配置恢復的 Worker 投影。
- `DELETE /api/v1/opportunities/{id}` 僅刪除監控，不接受舊兼容策略 ID，也不產生訂單。刪除會先在 SQLite 寫入 tombstone，再取消該定義的 Worker/Projection task 併發送 `opportunity_removed`；如果 `strategy.json` 配置了啓動固定監控，它同樣會被持久停用，進程重啓後不會復活。後臺按完整 owner 集合協調 `SubscriptionRegistry`；最後一個 configured、watched 或租約 owner 消失後，對應 BBO 會退訂，空閒物理管線會停止並等待 Producer/Consumer 排空。
- 新建請求只接受 `kind: opportunity`；服務端自動生成 `monitor-N`，界面不要求用戶命名。舊 `kind: strategy`、`target_position`、entry/exit threshold 和逐腿 slippage 只爲兼容讀取舊存儲 DTO 保留，啓動時會持久 tombstone，不能恢復或創建第三套交易策略。
- 純監控不生成訂單。普通 Hedging 使用 `spread-threshold-position`，攜帶不可變身份對應的 A/B 交易腿、逐腿 `max_position_notional`、開平閾值、交易模式、逐腿參考金額塊和可選 `position_ladder`；API 保留兼容名稱字段，PWA 按實際幣對自動命名；名稱不改變賬本歸屬。金額必須爲正，兩腿使用相同計價幣，或同爲 USD 穩定幣（USDT/USDC/USD/FDUSD/USD1）：開平信號按實時匯率換算，金額與賬本仍按各腿原幣名義值（見[策略消費合同](./strategy-consumption.md)）；數量按 SF/FF/FS/SS 各自規則和共同步長計算，不再對總預算各分 50%。每個新動作重新滿足當前盤口信號；最大倉位只限制開倉，不鎖存整輪平倉目標。價差在 UI 默認按百分比填寫，API 使用 bps（1%=100bps）；開倉使用 A 賣一/B 買一，平倉使用 A 買一/B 賣一。閾值允許正、零、負值，平倉低於開倉；具體數量、AB、風險和 pending 語義見[策略消費合同](./strategy-consumption.md)。
- 動態監控不寫回 `strategy.json`，而是通過 `ControlStatePort` 持久化；進程重啓時只恢復未刪除監控 Worker。恢復以定義中保存的 `venue + market_type + instrument` identity 爲準；PairCatalog 緩存爲空或漏項時使用最小 identity 繼續恢復 BBO watch，Worker 等待實時行情，不把目錄缺失升級成啓動錯誤。`strategy.json = null` 時沒有啓動固定監控或對應 Projection task；已刪除 ID 保留 tombstone，阻止舊定義復活並避免 ID 被重用。
- `GET /api/v1/spread-history?source=opportunity|hedging&id=...&period=1m|5m|15m|30m|1h|4h|12h|1d` 返回最多 30 天的雙方向 OHLC bps 桶、`price_points` 兩腿週期代表 BBO 與關鍵點；可選 `from/to` 使用整數毫秒且窗口不得超過 30 天，`24h` 是 `1d` 的兼容別名。新樣本真實寫入 1 分鐘基礎桶並精確更新桶收盤 BBO；升級時已有桶使用該桶已保存且時間更晚的高/低點真實 BBO 作爲兼容代表價格。升級前已有的 5 分鐘桶仍只參加 5 分鐘及以上查詢，絕不僞裝成 1 分鐘數據。關鍵點攜帶兩腿 bid/ask 價量、各自 source/received 時間和接收時間差。查詢當前仍存在的監控或 Hedging 時，服務端以其當前 A/B 身份篩選歷史：同一穩定 ID 下無關的舊交易組合不會混入，恰好反向的舊組合會交換兩腿 BBO 並翻轉方向後返回，因此換腿前後的曲線始終按當前 A/B 標籤解釋。服務端繼續返回兩個固定方向，不把“當前較優方向”拼成一條歷史曲線；PWA 每次只選擇一個明確方向，使用三層 shadcn Chart / Recharts 窗格依次顯示 A 腿可執行價格、B 腿可執行價格和該方向價差折線；價差取每桶 close_bps / 100，缺失週期不補零或跨空段連線，Hedging 固定展示其買入 A/賣出 B 的開倉方向，純監控允許切換方向。
- 畫線輕量查詢（2026-10-13）：同一接口加 `view=line` 時只返回 `buckets`（`price_points`、`key_points` 爲空數組），不解碼任何 BBO 快照；1h 及整小時倍數週期（4h、12h、1d）從小時彙總表讀取，其餘週期讀 1 分鐘桶。`view` 省略或爲 `full` 時行爲不變；其他值返回 400。新工作臺價差圖每個週期只請求最近 160 根（起點對齊週期邊界，窗口不超過 30 天保留期）並使用 `view=line`；起點對齊時結果與完整查詢的桶一致。
- `DELETE /api/v1/spread-history` 是設置頁的顯式全量清理入口，只刪除聚合與關鍵點；監控、Hedging、owner 映射和其他賬本事實不受影響。刪除單個監控/Hedging 不刪除其歷史。

歷史 BBO 原樣保存交易所事件時間與本機接收時間。兩者來自獨立時鐘，允許事件時間略晚於接收時間（負 `timeliness`）；歷史校驗只要求兩個時間分別非負，不以跨時鐘先後關係拒絕整批樣本。監控視圖仍保留接收 TTL；正常策略使用 source-time 自適應新鮮度。

PWA 運行中歷史圖顯式傳 `from/to`，默認最近 6 小時；用戶可選 24 小時、7 天或 30 天，大窗口自動提高聚合週期，預計超過 1500 個週期的細粒度按鈕禁用並提示縮小範圍。查詢範圍與聚合週期是兩個獨立控件，服務端的默認 30 天及原始歷史保留語義不變。每個標籤頁只緩存最近使用的至多 6 個窗口，且桶、價格點和圖表越線標記合計不超過 24000 條；key 包含 source、ID、A/B 產品身份、週期和時間範圍。完整窗口讀取後 5 分鐘過期，增量更新不延長該有效期；過期重新讀取當前窗口。有效期內按 60 秒節拍從上次結束時間所在週期的前一週期起補讀，按時間戳及方向替換重疊數據（不累加 sample_count），保留缺口、裁去窗口外數據。瀏覽器緩存僅保留圖表使用的越線標記，服務端完整關鍵點不受影響。詳情關閉/換組合/切週期時取消請求和計時器，清理歷史成功後同步失效瀏覽器緩存；圖例是歷史週期末值，不冒充實時價。停用策略仍遵循下文獨立分鐘歷史生命週期。

目錄頁返回 `version`、當前篩選條件下的完整 `total`、`items` 和下一頁 `cursor`。每個 item 包含 `venue`、`market_type`、交易所原生 `instrument`、可讀 `name`、`base_asset` 與 `quote_asset`；`limit` 被限制爲 1–100。`total` 用於顯示本地目錄覆蓋規模，是否漏採必須再運行官方集合差分審計。

Hedging 列表/詳情的只讀記錄增加可選 `execution_diagnostic: {code, message} | null`，來自當前 Worker 最近一次 Tick 的類型化結果；查詢時才生成安全中文文案，不從日誌推斷執行狀態。`opening-balance-unavailable` 表示現金產品缺少餘額數據，`opening-balance-below-minimum` 表示現金真實可用額不足，`order-quantity-rounded-to-zero` 包含本批可用金額、共同步長及開倉時滿足兩腿 minQuantity/minNotional 的最低預算，而非僅一個步長的金額。`opening-amount-below-minimum` 表示計劃數量非零但原有數量/金額過濾器未通過，並給出每腿最低預算。`opening-block-above-capacity` 僅在普通策略兩腿空倉時出現，表示最小開倉塊（含兩腿最小數量、minNotional 與共同步長）超過規模上限扣 0.618 預留後的容量，給出最小塊數量、約合金額、規模上限與可容納金額。恢復/無需下單時爲空；已有平衡持倉且剩餘開倉額度不足一批時同樣返回空診斷，不要求用戶調整額度。停用或重建 Worker 不保留舊診斷。該字段不是新的執行開關、持久化狀態或下單觸發源。

### 策略每腿槓桿

`GET /api/v1/markets/leverage-limits?market=bybit-futures&pair=BTCUSDT&account=example-account` 返回交易所規則的十進制字符串 `{min:"1",max:"25",step:"0.01"}`；示例數值不代表任何產品的固定範圍。三個身份字段必填，賬戶使用交易所賬戶 ID。接口只允許已啓用該產品的賬戶和目錄內幣對，複用賬戶綁定的 `OrderPreparationPort::leverage_limits`；尚無執行路由時臨時只讀裝配同一產品，不註冊路由、不訂閱 BBO、不設置槓桿或下單。整個讀取上限 15 秒；不支持的賬戶模式或上游失敗返回明確錯誤，不回退硬編碼倍數。交易所請求失敗（鑑權、網絡、協議或交易所拒絕）時返回 503 `leverage_limits_unavailable`，文案附帶脫敏後的具體原因（含交易所錯誤碼）並記錄一條 warn 日誌；超時單獨提示。

策略新建/編輯請求支持可選 `long_leverage`、`short_leverage` 正整數倍數，詳情在 `execution` 中返回對應值；顯式提交小數返回 `leverage_invalid`。新建合約腿默認 1×；舊持久記錄缺字段時爲 `null`，升級不改交易所現狀。更新省略字段保留原設置（包括已有小數），不靜默取整；互換 A/B 時省略的值隨原交易面互換，顯式值按互換後的 A/B 解釋。顯式新建選擇及編輯變化在保存前重新校驗交易所範圍；開倉 prepare 使用用戶選擇，不自動選最高槓桿或降檔重試。普通現貨及其他非合約市場必須省略倍數字段，顯式提交包括 1× 在內的任何倍數均返回 `leverage_unsupported`；其範圍查詢同樣在訪問交易所前拒絕，不裝配執行路由。

前端每次打開配置並選定幣對和賬戶後，僅合約腿各讀取一次範圍。產品選擇步長統一爲 1，下拉選項及常用快捷按鈕只提供符合交易所 min/max/step 的整數倍；查詢接口仍返回真實交易所規則，不把上游小數步長僞裝成 1。搜索只能篩選現有選項，不能創建自定義倍數。默認 1×，加載失敗、原選擇爲小數或越界時不能提交，必須由用戶重新選擇，不自動取整；關閉、換腿或換賬戶取消舊請求。普通現貨不顯示倍數控件、不查詢範圍，也不向創建/修改請求附帶倍數。行情、金額和倍數選擇均不重查槓桿範圍；槓桿改變也不重新請求最小開倉金額，不改變金額或數量。普通價差的 `max_position_notional` 是每腿持倉限額，數量由當前策略和產品規則逐腿規劃；FR/SR 按較大腿原幣種名義值計。約 `每腿持倉價值 / 該腿槓桿` 僅描述初始保證金估算，不是可用餘額或總賬戶佔用。存量未設置的合約詳情明確展示“沿用交易所”，不冒充已應用 1×。

### Hedging 交易模式與滑點

`single_round` 已廢棄，不再是創建、更新或詳情 `execution` 的控制項；舊輸入或舊持久化 JSON 中的字段兼容讀取後忽略，不觸發停用、目標鎖存或 Episode 分隔。

單回合（2026-10-13 用戶確認新增）使用新字段 `stop_after_round`（布爾，默認 `false`）：創建請求可傳，更新請求省略時保留，詳情 `execution.stop_after_round` 返回。打開後，Episode Settler 確認卡片兩腿持平 5 秒並進入結算時，後臺按人工全平完成的同一方式停用卡片（持久狀態與運行時狀態）。它不是下單放行條件，不進入 Tick→place 路徑，也不讀取舊 `single_round`，因此舊數據不會被意外恢復成單回合。當前執行控制通過 `disable_open`、`disable_close`、`full_to_disable_open`、`stop_loss`、SF/SS 可用的 `ab_first`，以及 `mmr_forbid_open`、`mmr_force_reduce`、`liq_forbid_open`、`liq_force_reduce` 四個百分比閾值表達。止損和風險強減可以觸發平倉並禁開；滿倉禁開只作用於普通 SF/FF/FS/SS，SR/FR 不使用該門禁。

Hedging 的 `execution_mode` 取 `standard`、`boost` 或 `slow`，PWA 表單分別顯示爲“標準”“搶單”“慢速”；創建請求省略時按 `standard` 處理。詳情返回 `execution.mode`，舊 execution JSON 缺少該字段時同樣恢復爲 `standard`。編輯請求省略 `execution_mode` 或傳 `null` 時保留當前模式，傳入上述三值才替換；互換 A/B 保留模式。正常 Tick 訂單使用產品原生 `Market` 語義，由 Adapter 負責產品 wire 映射；`slippage_ticks` 只用於顯式 reduce-only 的 IOC 路徑，默認 5 tick，不作爲正常訂單的限價偏移。

### 策略草稿的最小開倉預估

`GET /api/v1/markets/minimum-order-amount?market=...&pair=...` 接受市場標識和幣名，成功直接返回該市場最小下單金額的 JSON 十進制字符串，如 `"19.5243"`。前端封裝爲 `getMinimumOrderAmount(market, pair)`，不傳賬戶、策略或填寫金額。

策略表單使用 `GET /api/v1/markets/minimum-pair-order-amount?long_market=...&long_pair=...&short_market=...&short_pair=...`，封裝爲 `getMinimumPairOrderAmount(long, short)`；普通價差返回逐腿預覽限額的 JSON 十進制字符串，如 `"10.668"`，不是兩腿合計。兩腿必須來自相同計價幣，或同爲 USD 穩定幣（金額按各腿原幣名義值，不做 FX 換算）；攜帶正數 `futures_ratio` 時按 FR/SR 較大腿原幣種名義金額預估。四個身份字段必填，不接受用戶提供價格或交易規則。

Handler 校驗 PairCatalog 身份後，複用 `MarketPipelineManager` 工廠與 `MarketDataAdapter::fetch_rest_snapshot` 查詢公開 REST 最新成交價和交易規則；每腿總超時 10 秒，應用關閉可取消。不啓動行情訂閱或管線、不讀寫 TickStore/MarketStore、不訪問私有賬戶、不保存草稿或下單。

- Engine `minimum_order_notional` 將 `max(minNotional / REST price, minQuantity, quantityStep)` 按本市場數量步長向上取整，再乘 REST 價格。返回值是單市場下單金額，不乘 2、不計算兩腿共同步長或盤口深度。
- 普通雙腿接口併發各取一次快照，Engine `minimum_pair_order_notional` 複用 `strategist_steps`，取得共同 lot 上可執行的最小數量，按 `quantity × (A 爲 Spot ? A 價格 : B 價格 × scale) + 0.618` 返回逐腿預覽限額；不乘 2、不把兩個單腿金額相加或取 max。帶 `futures_ratio` 時改用獨立比值數量規則，返回 FR/SR 較大腿名義金額。
- 無目錄返回 404；無可用 REST 成交價/規則返回 503，均使用統一 API 錯誤信封，不回退 BBO 或舊數據。Gate CrossEx、Gate Stock、Binance Stock 當前沒有可複用的獨立公共 REST 成交價實現，返回不可用，不借用私有憑據或其他市場報價。

新建/編輯共用 `OpeningAmountFields`：每次打開已選好兩腿的表單，或選擇/更換兩腿時調用一次雙腿接口，顯示逐腿或較大腿市場最小開倉預估；它與可編輯的逐腿 `min_order_notional/max_order_notional` 參考塊分開。修改金額、實時行情和靜置不重新查詢；換腿/關閉取消舊請求，遲到結果不覆蓋新組合。

創建與更新請求增加頂層 `min_order_notional/max_order_notional`，響應在 `execution` 中返回。創建缺省使用 12/30；編輯缺省保留當前值，舊存儲缺字段恢復默認。服務端 Decimal 校驗 `0 < min <= max`、最大倉位爲正；參考塊按每腿產品步長和最小要求量化，FR/SR 成本修正或平倉尾量可超出參考最大塊。金額用十進制字符串傳輸，實際執行不自動抬高最大倉位。FR 接受 `[0.1,10]` 的價值比例，SR 固定爲 `1`；編輯不得重置。舊範圍外原配置可保持參數停用和明確只減倉，正常運行須顯式修正比例。

這是打開表單時的 REST 快照限制；正常交易仍按實時 BBO/TTL、產品規則、餘額與剩餘倉位額度檢查和裁剪，不自動加預算。

### 分鐘成交歷史

`GET /api/v1/opportunity-metrics?metrics=<公式>&...` 對每個自選組合（只看行情）按 A=long、B=short 求公式指標，返回 `[{id, metrics}]`，`metrics` 順序與請求相同、最多 24 個。只讀內存投影與 TickStore 快照，沒有倉位、強平與參數（相關變量爲空）；工作臺每 5 秒用卡片同一組 `HEDGING_CARD_METRICS` 讀取，使只看卡片顯示與策略卡片相同的兩腿資金費。

`GET /api/v1/markets/halted` 返回當前訂閱中、交易所已停止交易的品種 `[{venue,market_type,instrument,status}]`，`status` 是交易所原始狀態（如 `SETTLING`）。數據只讀內存 MarketStore，不訪問交易所；工作臺每分鐘拉取，用於標記自選卡片。策略卡片在任一腿停止交易時，`execution_diagnostic` 優先返回 `code=instrument-halted`，消息含原始狀態，暫停或缺行情時也照常顯示；同時 Hedging Tick 不再按信號下單（顯式清倉不受影響）。

`GET /api/v1/markets/minute-candles?market=bybit-futures&pair=BTCUSDT&from=<毫秒>&to=<毫秒>[&interval=1m|5m]` 按市場與原生幣對查詢閉合的 1 分鐘成交 OHLC。`from/to` 必填，按開盤時間使用左閉右開窗口，`1m` 單次不超過 24 小時、`5m` 單次不超過 7 天；超大窗口應拆段請求。成功返回 `{market,pair,interval,from,to,last_minute,candles:[{timestamp,open,high,low,close,volume}]}`，時間是 Unix 毫秒，價格與成交額爲十進制字符串（`volume` 爲計價幣成交額，`5m` 爲所含 1m 之和，交易所未提供時爲 `0`），結果升序去重且排除當前未閉合分鐘；`last_minute` 是本次所含最新一根閉合 1m 的開盤時間（無數據時爲 `null`），供調用方判斷新鮮度。`interval` 省略時爲 `1m`；`5m` 時把窗口內閉合 1m 按 UTC 5 分鐘桶用十進制聚合（開盤取首根、收盤取末根、高低取極值，`timestamp` 爲桶起點），最後一桶可能只含已閉合的部分分鐘，其他值返回 `400 invalid_interval`。交易所沒有返回的分鐘保持缺失，不前值填充。後端按 UTC 6 小時分段在進程內緩存：已定稿（分段結束 2 分鐘後讀到）的分段長期命中；未定稿分段保存快照 25 秒，過期後只從快照最新一根往前 2 分鐘增量讀取併合並，定稿餘量過後的那次增量讀取作爲最終確認。同一品種的讀取經分條鎖串行，併發重疊請求在鎖內複查緩存，不會各自回源。1m 與 5m 是兩個獨立緩存實例：1m 緩存交易所原始分鐘線，最多 512 段（約 20 MB，主要服務價差圖缺口估算）；5m 實例把讀取起點對齊到 5 分鐘桶後讀 1m 聚合，只緩存聚合後的桶（每桶的 `close_time` 記爲所含最新一根 1m 的開盤時間，用作 `last_minute`），最多 10240 段（約 80 MB，約 88 個市場各回看 28 天），`5m` 返回起點落在 `from` 所在桶到 `to` 之間的整桶。超出上限時淘汰最久未用；缺失分段按分段邊界讀取，連續缺失的每 4 段合併爲一次交易所請求（7 天的 5m 查詢拆成多次），只緩存成功的讀取，重啓後清空。

`GET /api/v1/markets/rate-history?market=bybit-futures&pair=BTCUSDT&kind=premium|funding&from=<毫秒>&to=<毫秒>` 按需讀取一條腿的交易所公開溢價指數（`premium`）或已結算資金費率（`funding`）歷史，供價差圖副圖回填；窗口校驗與 1m 分鐘 K 線相同（左閉右開，單次不超過 24 小時），不創建訂閱、不寫庫。成功返回 `{market,pair,kind,from,to,points:[{timestamp,value}]}`，時間爲 Unix 毫秒，`value` 爲十進制小數字符串（0.0001 = 0.01%），升序去重且不含未來時間。溢價點爲交易所 1 分鐘溢價 K 線收盤（OKX 爲約每分鐘快照，Hyperliquid 爲小時級），費率點爲每次結算一個值，不是實時預測費率。該市場沒有原生公開接口時返回 `501 rate_history_unsupported`（不會用標記價/指數價推算），交易所請求失敗或超時返回 `503 rate_history_unavailable`。各所接口見 [Adapter 數據契約](adapters/README.md)。

查詢複用 `MarketPipelineManager → MarketDataAdapter::fetch_minute_candles`，每腿最多等待 30 秒，關閉應用會取消查詢；不啓動實時 Adapter、不註冊 owner、不發佈 BBO、不寫 TickStore/MarketStore 或價差歷史庫。外部分頁和時間單位轉換留在各交易所 Adapter。未知幣對返回 404，非法市場或時間參數返回 400；外部讀取失敗或該產品尚無公共分鐘歷史返回 503。Gate CrossEx、Gate Stock 與 Binance Stock 暫不支持此入口；Kraken Spot 最多返回交易所仍保留的最近 720 根，Hyperliquid 也受上游最近 5000 根保留限制，不能把空結果視爲該幣對從未成交。來源與範圍見[公共行情契約](./adapters/public-market-pollers.md#按需分鐘成交歷史)。

停用策略詳情打開時兩腿各查詢一次最近 24 小時，價格窗格顯示 REST 分鐘收盤價，底層價差仍只顯示同一窗口內真實採集過的 BBO 桶；沒有 BBO 樣本時不生成價差。圖例與時間範圍說明區分兩種來源。切換聚合週期僅在瀏覽器按該週期取最後一個分鐘收盤價，不重複訪問交易所；狀態/實時消息不刷新這個快照，關閉重開或更換組合後重新查詢，遲到響應不能覆蓋新組合。停用期間服務端 BBO 歷史也不做定時刷新；恢復運行或只減倉後恢復原有 BBO 歷史視圖和刷新。

## arbitern 界面能力映射

控制檯覆蓋市場機會、賬戶/持倉、Hedging、Episode、策略/指標/閾值、通知和日誌能力。PWA 對真實 API 提供可操作頁面；尚未接入的能力只展示明確的等待狀態，不顯示會誤導操作者的保存、刪除或交易按鈕。

## 工作區與後端來源的映射

| 界面 | 第一數據來源 | 需要的映射 | 當前可接程度 |
|---|---|---|---|
| 監控 | 多個 `watch<PairStrategyState>` | `Evaluated` 固定 A/B 身份並映射較優可執行方向：`+A−B` 使用 A ask 與 B bid，`−A+B` 使用 A bid 與 B ask；每腿只返回該方向的價格與可用數量 | 可選固定及運行期 Worker 已接入 |
| 策略 | HedgingRuntime、AccountMirror、收斂器和訂單狀態 | 按公式資源計算 strategist target，投影雙腿 Long/Short 方向、非負 target/actual 和可正可負 remaining delta | 賬戶綁定的 20 產品 prepare/place/confirm/recovery 已接 |
| 記錄 | SQLite `PersistencePort` + `EpisodeStatePort` | 最新事實；Episode 彙總與 scoped fills/fundings | Episode 與腿級事實篩選/複合遊標、60 秒 funding 回填和 10/30 秒終局歷史對賬已接；通用事實賬本仍只有最新 200 條 |
| 設置 | arbitern 資源、賬戶、通知、令牌和運行狀態 | 指標/閾值/策略 CRUD 與內置恢復、邏輯賬戶增改刪、通知增刪改/測試、令牌簽發/改名/撤銷、六級日誌篩選與分頁 | 可見項均接真實 API；不提供設備配對或會話管理，統計頁只陳述當前已加載事實，市場列表讀取當前 last-known-good 配置快照 |

機會 DTO 的 `a_leg`、`b_leg` 固定沿用市場註冊順序，`direction` 爲 `long_a_short_b` 或 `short_a_long_b`，並返回可空的 `key_spread_threshold_bps` 與 `regression_ratio` 供編輯表單還原。`status` 爲 `live`、`waiting_for_market_data` 或 `blocked`；後兩種狀態保留最後一次有效報價和監控卡片，只有顯式 DELETE 才發送 `opportunity_removed`。`+A−B` 方向返回 A 的 ask 價量與 B 的 bid 價量；`−A+B` 方向返回 A 的 bid 價量與 B 的 ask 價量，因此每腿只顯示本方向實際使用的一個價格與一個可用數量。`gross_spread_bps` 與該方向一致，使用和價差歷史、內置價差循環策略相同的對稱可執行價差公式，來自兩個方向中較優的扣費前結果；較優只表示數值較大，不等於已達到開倉閾值。手續費不從該值扣除；成交後以 `TradeFill`、`FeeFact` 和 `FundingPayment` 在“記錄/統計”中展示。

### 6. 最新交易記錄

`GET /api/v1/records` 返回 SQLite 事實賬本中最新 200 條記錄，按發生時間倒序。當前是隻讀首屏/輪詢接口，不支持遊標、類型篩選或歷史回填；無賬戶事實時返回空數組。

### 7. Hedging 與 Episode 查詢

PWA 卡片、詳情與輪次記錄的主標題取 `hedging.long/short` 對應目錄基礎幣，缺少目錄時回退到兩腿原生 `pair`；不展示頂層 `name`，也不提供自定義名稱輸入。策略幣種表單僅接受單幣或以 ` - ` 分隔的兩幣，拒絕 `/`；新建、編輯及複製均按最終原生兩腿自動生成兼容字段 `name`，不附加類型或“副本”。保存仍提交精確的原生兩腿；API 繼續兼容舊名稱字段，瀏覽頁面及單獨啓停不遷移存量配置。

- Hedging 列表及詳情返回 `episode_count`：按精確 Hedging ID 統計全部存留 Episode（Open/Settling/Closed 均計入），不受列表分頁、當前策略狀態或換腿後最近輪次匹配限制；無輪次爲 `0`。從 SQLite 現有索引執行 `COUNT(*)`，不掃描歷史分頁、不增加交易所請求，也不參與交易決策。
- PWA 卡片只讀補充：Hedging 項返回 `latest_episode: {id,status,open_spread_bps,close_spread_bps} | null`，僅使用與當前精確兩腿匹配的最新 Episode。價差按兩腿成交均價對稱歸一化爲 bps；短腿使用歷史 scale 歸一化數量，缺歷史 scale/成交數量或價格時爲 null。`long/short.position` 提供 `entryPrice`、`valuationPrice`、`valuationSource`（`bid` / `ask` / `last` / `mark` / `entry` / null；按平倉可成交價估值：多頭用新鮮買一、空頭用新鮮賣一，盤口缺失時依次退回新鮮 LastPrice、新鮮 MarkPrice（如 Hyperliquid 合約）和開倉均價）、`priceChangeRate`（比例）、`unrealizedPnl`（計價幣價差估算）；過期 LastPrice 只允許成本估值回退，不生成實時價格變化或浮盈。這些字段來自已有鏡像、TickStore 和本地賬本，不查詢交易所、不改變執行。列表 metrics 上限爲 24（工作臺需要兩腿雙側盤口），時間 Tick 原值爲納秒，卡片表達式顯式除以 `1000000` 輸出毫秒。風險接入與手動開倉邊界見[卡片能力](./strategy-card-capabilities.md)。
- 實際倉位只讀補充（2026-09-11）：每腿 `observedPositions: [{position,risk}]` 返回精確賬戶、產品和 instrument 的全部權威持倉記錄（含已確認零記錄）；`position.direction` 爲 `buy/sell/null`，數量仍非負。OneWay 方向來自 `net_side`，不是策略計劃方向。舊 `position/risk` 與 metrics 保持兼容，不將實際倉位展示選擇用於 Formula、配置校驗或下單。卡片與詳情的選擇、雙向提示及空數組語義見[查詢與單位](./strategy-card-capabilities.md#查詢與單位)。

- `GET /api/v1/hedgings?search=btc&strategy=spread-grid&statuses=running,reduce-only&limit=<非負整數>&cursor_created_at_ns=...&cursor_id=...` 返回 `{items,cursor}`。每項頂層 `name` 保留爲兼容名稱字段，PWA 按實際兩腿自動命名且不提供編輯入口；`hedging.id` 是服務端生成且不可變的內部標識。同幣對策略可以同名，身份與操作始終使用 ID。篩選由 SQLite Adapter 執行，搜索名稱與兩腿市場 identity；搜索值先 `trim + lowercase`，並把 `%`、`_`、`\` 當普通字符轉義；順序嚴格爲 `created_at_ns DESC,id ASC`。升級前曾把名稱用作 ID 的記錄會保留原 ID，並把它回填爲初始兼容名稱。
- `GET /api/v1/hedgings/{id}` 返回單個對沖或 `null`；`GET /api/v1/hedgings/{id}/episodes/latest` 返回該對沖按 `open_time_ns DESC,id ASC` 選出的最新 Episode 或 `null`。生產運行時仍通過 Port 的內部全量讀取恢復所有 Hedging，不把 HTTP 分頁誤用於裝配。
- `PUT /api/v1/hedgings/{id}` 可修改 `name`、`quantity`、`scale`、`status`、策略參數、`max_position_notional`、`execution_mode` 和 `slippage_ticks`；可選 `swap_legs=true` 會在同一次更新中互換 long/short 的賬戶、市場和 instrument 綁定，並把舊動態目標重置爲 0。`name` 缺省時保留當前展示名稱，路徑中的 `id` 永不被重命名。只有名稱變化時，服務端只更新名稱與搜索關鍵字，不清空目標檢查點或重啓 HedgingRuntime；同時修改交易配置時則原子保存全部字段後同步運行時。普通更新保留兩條腿；換腿更新會先停止並 join 舊 Worker，再確認兩腿賬戶狀態已就緒、權威倉位均爲 0 且沒有 pending Intent，檢查或寫入失敗會恢復舊 Worker。PWA 的“互換 A/B”只改變編輯草稿，取消不會寫入；“保存修改”才連同名稱、狀態、閾值、倉位限額、交易模式和滑點發出這一個更新請求。普通狀態和配置更新仍執行完整開倉參數校驗。

`POST /api/v1/hedgings/{id}/close` 不帶請求體，直接按已保存卡片配置持久化 `quantity=0` 與 `status=reduce-only`，其餘配置保持原樣，並同步 HedgingRuntime；成功返回 202。它不經過普通開倉參數校驗，因此即使存量卡片缺少 `max_position_notional` 也可受理。只有 UI 已知該卡片至少一腿有倉位時才啓用清倉操作；運行時後續按原有 reduce-only 路徑執行並確認賬戶事實。
- 同一 `PUT /api/v1/hedgings/{id}` 也接受最終的 `long`、`short` `{market,pair,account}`，用於編輯幣種、市場類型、賬戶或交易所；顯式兩腿必須同時提供，且不能與 `swap_legs=true` 混用，分別返回 `hedging_legs_incomplete` 或 `hedging_legs_ambiguous`。候選會複用原生 wire 轉換、已支持市場、目錄存在、相同 quote/settlement asset 和非重複交易面的檢查；精確交易面變化會把目標置零，保留穩定 `id`/`created_at`，停止並 join 舊 Worker 後檢查舊、新兩對的賬戶就緒、零倉位和無 pending Intent，失敗恢復舊 Worker。合約新腿默認槓桿 1×，現貨爲 `None`，未變化的精確腿保留原值，顯式 `long_leverage`/`short_leverage` 作用於最終兩腿。
- `POST /api/v1/hedgings/{id}/swap-legs` 保留爲兼容端點，直接執行相同的停機、空倉、賬戶就緒與 pending Intent 門禁，並在一個 SQLite 事務中改寫兩腿；當前 PWA 不調用它。

- `GET /api/v1/episodes?search=btc&statuses=open,closed&hedging=...&limit=<非負整數>&cursor_open_time_ns=...&cursor_id=...` 返回 `{items,cursor}`。順序嚴格爲 `open_time_ns DESC, id ASC`；兩個遊標字段必須同時提供。兼容參數 `status=open|settling|closed` 仍可表達單狀態，但不能與 `statuses` 同時提供。`limit=0` 返回空頁且不返回下一遊標。
- `GET /api/v1/episodes/{id}` 返回單個 Episode。
- `GET /api/v1/episodes/{id}/fills` 與 `/fundings` 返回 `{items,cursor}`，按 `timestamp_ns DESC, leg ASC, id ASC` 排序；下一頁用 `cursor_timestamp_ns`、`cursor_leg_venue`、`cursor_leg_market_type`、`cursor_leg_instrument`、`cursor_leg_account_id`、`cursor_id` 還原完整 Leg 遊標，不返回其他 Episode 的記錄。
- `GET /api/v1/adjustments?hedging=...` 與 `?episode=...` 必須二選一，按 `timestamp_ns DESC,id ASC` 返回 `{items,cursor}`；Episode 範圍按“上一輪 close 之後、當前輪 close 之前（含）”裁剪，Open 輪次以當前時間爲上界。遊標字段爲 `cursor_timestamp_ns` 與 `cursor_id`。

- Episode 列表、詳情及 Hedging 最新輪次共用投影，新增 `quoteAsset: string | null`：兩條精確腿的持久幣對目錄有相同、非空 `quote_asset` 時返回共同計價幣；不同 USD 穩定幣組合返回獨立的 `USD 穩定幣（名義）`，表示各腿原生金額直接相加而非換匯後的淨值，不併入單一幣種彙總。該字段獨立於 `longPair`/`shortPair` 的實時交易元數據，歷史品種停止訂閱仍可統計利潤；目錄確實缺失或其他跨幣種組合則返回 null，禁止從 symbol 後綴猜幣種。前端彙總與輪次詳情統一使用此字段；舊服務未提供字段時才兼容嵌套 Pair 的 quote。

第一筆原始訂單歸屬明確的 Fill 創建該卡片 Episode；無歸屬的外部成交僅歸檔，歷史回填複用同一訂單身份。後續 Fill/Funding 按穩定原生 ID 冪等摺疊。搜索、狀態/hedging 篩選和分頁均在服務端執行，PWA 不再把首屏數組當完整歷史。交易記錄頁可以切換事實與 Episode，並查看 long/short cashflow、fee、funding、basis、open/close/peak/scaled/count。2 秒 Settler 在目標歸零且兩腿實際殘量按產品 capability 連續 5 秒低於 lot/minNotional dust 後刪除空輪次或進入 Settling；Open Episode 每 60 秒按小時門控補拉 funding，Settling 等待 10 秒後通過兩腿精確賬戶產品的權威 history 全量重算 Closed，失敗 30 秒重試。未同步賬戶不會被誤判爲 flat。

- 工作臺訂單（2026-10-13）：`GET /api/v1/hedgings/{id}/orders?limit=1..=500`（默認 100）按卡片歸屬（訂單意圖的 `ownership.hedging`）讀取賬本里最近的訂單意圖，新的在前，每條附該訂單的最新交易所狀態（先按 client order id，再經同一產品下單 ACK 的原生訂單號關聯；Hyperliquid 回報只帶 cloid 哈希，靠後者關聯）：`{items:[{client_order_id,venue_order_id,side:"long"|"short",direction:"buy"|"sell",quantity,price,reduce_only,status,filled_quantity,average_price,code,message,created_at}]}`。`status` 爲 `pending`、`partially_filled`、`filled`、`cancelled`、`rejected`，沒有任何狀態回報且已超過 4.8 秒時爲 `unknown`；`message` 是交易所狀態原因。只讀展示，不參與執行或恢復決策。

### 8. arbitern 資源、通知與訪問令牌

- `/api/v1/strategies`、`/metrics`、`/thresholds` 提供列表、新增、更新、刪除；內置資源還提供 `POST /{id}/restore`。Strategy 列表接受 `source=any|builtin|custom`、字符串 `cursor` 和非負 `limit`，按 `id ASC` 返回 `{items:[{strategy,attached}],cursor}`；`attached` 是引用該策略的 Hedging 數量。閾值的 `notify` 由獨立 Threshold Monitor 每 5 秒對所有 Hedging 評估，不改變行情監控值或 Strategy 目標。
- Formula Strategy、Metric、Threshold 的新增/更新/刪除公開寫響應全部爲 void；底層生成的資源 ID 和 Strategy 參數清理布爾值不暴露給瀏覽器，PWA 成功後重新讀取列表。內置 Strategy 的名稱、說明、表達式、參數數量/標籤/維度由服務端和 UI 同時鎖定，僅參數 min/max/step/default 數值可調；啓動遷移會恢復結構並保留這些數值。
- `/api/v1/notifications` 提供列表、新增、僅更新 alias/disabled/cooldown、刪除；`POST /notifications/test` 可測試未保存配置或已保存 ID。列表和 bootstrap 不返回 webhook、設備密鑰、bot token 或 chat id。
- `/api/v1/tokens` 提供列表/簽發，`PUT` 改名、`DELETE` 撤銷；明文只在簽發響應出現一次。
- 界面語言：`GET /api/v1/ui-preferences` 公開返回 `{"language": "zh-TW" | "en" | null}`，`null` 表示全新部署尚未選擇，PWA 會先顯示語言選擇頁。`PUT /api/v1/ui-preferences` 接收 `{"language": ...}` 並寫入控制數據目錄的 `ui-preferences.json`；尚未選擇前允許在 TOTP 登錄前寫入，選定後修改需要正常會話與 CSRF。語言隻影響 PWA 文案，後端錯誤、日誌和交易所返回文本仍爲原文。
- 控制 API 的 `GET /api/v1/setup/status` 返回 `totp_enabled` 與部署開關；未綁定時業務 API 直接沿用 Cloudflare Access 身份。`POST /api/v1/setup` 生成 TOTP 綁定信息，`POST /api/v1/setup/confirm` 校驗首次動態碼並建立會話；綁定後 `POST /api/v1/auth/login` 只接收 `totp_code`，`GET /api/v1/auth/session` 與 `POST /api/v1/auth/logout` 管理短期瀏覽器會話。`DELETE /api/v1/auth/totp` 需要已驗證會話和 CSRF，移除 TOTP 後恢復爲僅使用 Zero Trust。首次引導可跳過，設置頁可後續綁定或移除。
- 當前通用事實賬本 `/records` 仍沒有條件分頁。`markets.json` 已按 1 秒 last-known-good 語義熱重載，控制 API 的註冊市場讀取同一份當前快照；`strategy.json` 仍只在啓動時讀取。統計頁只彙總明確已加載的數據。真實交易只由運行中的 Hedging 倉位收斂閉環觸發，不提供繞過策略/賬戶風險邊界的“立即開倉”或直接透傳交易所訂單 HTTP 端點。

### 9. 運行日誌

- `GET /api/v1/log-levels` 返回六個篩選級別：`fatal/error/warn/info/debug/trace`。
- `GET /api/v1/logs?levels=error&levels=warn&event=order.submit.failed&trace=t...&limit=200&cursor=...` 按 `timestamp DESC, id DESC` 返回 `{items,cursor}`。`event` 與 `trace` 都是可選精確篩選；`cursor` 是不透明遊標；`limit` 爲 `1..=200`；省略 `levels` 時選擇全部級別。
- `GET /api/v1/logs/export?levels=error&levels=warn&event=trade.pair.completed&trace=t...` 使用同一組級別/Event/Trace 精確篩選，以 `application/x-ndjson` 附件流式導出當前仍在 3 天保留窗口內的全部匹配記錄。每行是一條完整 `OperatorLogRecord` JSON，順序爲 `timestamp DESC, id DESC`；接口內部按 200 條遊標分頁並遵循下載背壓，不接受列表 API 的 `limit` 或 `cursor` 參數。
- 每條記錄固定輸出 `{id,timestamp,level,event,trace,message,data}`；`trace` 與 `data` 可爲 `null`。舊庫的 `cause` 在升級時遷入 `data.error`，舊記錄的 `event` 爲 `runtime.log`。
- tracing 默認只啓用 INFO 以上；可用 `RUST_LOG` 顯式調整。普通 tracing 事件和交易批次共用容量 4096 的有界批次隊列；後臺累計 200 條即落庫、不足一批最長等待 5 秒。消費者跟不上時丟棄新批次並在標準錯誤報告丟失記錄數。
- 正常雙腿和單腿補倉不會在 prepare/place 期間逐條寫日誌；執行 Future 返回後纔在內存組裝結果，並各用一次非阻塞 `try_send` 提交整批。後臺每小時刪除 3 天前記錄，退出時排空已入隊批次。
- 卡片執行錯誤：`GET /api/v1/logs?levels=warn&levels=info&event=hedging.diagnostic&trace=<hedging id>` 返回該卡片診斷出現/消失記錄（`data.state` 爲 `start`/`end`），該事件單獨保留 30 天。
- 日誌讀取只隨固定 loopback 控制面開放。PWA 展示 event、可點擊 trace 和 data，不再把瀏覽器 bootstrap 中的 `system` 記錄假裝成運行日誌。

## Wire 規則

- arbitern 資源、Episode、Fill/Funding 與公式求值的公開 Decimal 輸出有限 JSON number；Rust 內部及交易所協議邊界仍使用 Decimal，不以二進制浮點參與業務計算。PWA 自有監控投影以字符串輸出用於顯示的十進制值。
- arbitern 公開時間字段按固定 handler 的整數毫秒輸出；內部納秒值只在投影邊界換算，不把 ns 泄漏進 arbitern DTO。PWA 自有 bootstrap 的 `generated_at` 繼續使用 UTC RFC 3339。
- 枚舉使用穩定的 `snake_case`；未知枚舉由服務端升級協議版本處理，不能靜默映射成已有語義。
- arbitern 分頁對外只返回不透明 URL-safe Base64 cursor；內部 `(time,id)`、`(time,leg,id)` 等複合鍵不得拆分暴露。PairCatalog 使用自身不透明 cursor。
- 錯誤統一爲 `{"error":{"code":"...","message":"...","details":{}}}`，不得把交易所原始響應、簽名串或祕密寫入返回體。
- 瀏覽器與 API 同源部署；默認從 loopback 訪問，Docker 通過認證後可映射宿主機端口。訪問令牌明文不入庫，只在簽發時顯示一次。

PWA 的策略卡片和詳情通過“交易輪次”複用 `/episodes?hedging=…` 及既有明細 API；列表和詳情不新增寫接口。詳情突出淨收益、交易損益、手續費、資金費和兩腿開/平均價，未 Closed 標爲暫計，任一必要值缺失不補零。瀏覽更早歷史時暫停列表自動刷新，切換篩選或重新進入恢復。

## 實現順序

1. 已完成：純監控 `ControlProjection`、health/bootstrap/WebSocket、同源 PWA、arbitern Formula 資源/Hedging/Threshold Monitor、事實/Episode/Adjustment 查詢、通知/訪問令牌，以及邏輯賬戶增改刪和 20 個賬戶產品的發現、Supervisor/Mirror、prepare/place/query/cancel/history；配對碼與瀏覽器會話已從 PWA 和服務端刪除。
2. 已完成：結構化日誌六級篩選、複合遊標和 3 天保留；Episode 的實時投影、Open funding 回填、Settling 後兩腿權威歷史補拉、原子全量重算與 Closed 終態。
3. Hedging 綁定精確賬戶產品，由行情 Watch 執行當前信號批准的腿；兩腿 prepare/place 獨立。333ms 後臺只查詢原單或執行顯式只減倉，不按倉位差補普通批次。持倉視圖讀取 AccountMirror。
4. 已完成：市場配置 last-known-good 熱重載、控制 API 當前配置快照，以及 configured、watched 與租約 owner 全量協調與空閒管線停止。
5. 尚未實現：arbitern handler 沒有直接證據的全量導入/導出。
6. 尚未實現：組織級總敞口、跨策略限額和部署級熔斷/SLO；真實交易仍必須依賴有效憑據、權限、餘額、地區網絡與交易所當前可用性。

## 期匯策略 API（2026-09-14）

創建 Hedging 可增加 `futures_ratio: {entry_ratio, exit_ratio, position_value_ratio?, regression_ratio?}`，各值爲十進制字符串；持倉價值比例默認 `"1"`、迴歸值默認 null。此模式可省略普通 entry/exit bps，保存內置 `futures-ratio-position`，五個參數依次爲較大腿最大倉位金額、原始開倉比值、原始平倉比值、A/B 價值比例、可選迴歸值。兩腿須爲支持的合約產品；同計價幣或不同 USD 穩定幣組合可用；比值按實時匯率把 B 腿價格換算到 A 腿計價幣，金額仍按原幣名義值。不同標的、同交易所允許，完全相同交易面拒絕。開倉/平倉須爲正且開倉小於平倉，價值比例在 `[0.1,10]` 外時回退爲 1，迴歸值留空或正數。`max_position_notional` 是唯一由用戶提供的倉位預算，市場最小下單量由每腿市場規則和當前 BBO 自動計算。運行時按本批獨立數量規劃，不凍結開倉 scale；價值比例不是數量比例。

修改沿用 `PUT /hedgings/{id}` 的 strategy/params 和 `max_position_notional` 字段；期匯保留服務端當前 scale。改變價值比例、模式或腿綁定複用停止舊 Worker、覈對新舊腿權威歸零且無未決訂單的原子更新流程。詳情的實時 `futures_ratio` 爲 `{open_ratio,close_ratio,open_spread_bps,close_spread_bps}`，來自 2 秒 TTL 內的原始 BBO；缺行情爲 null，未配迴歸時 bps 爲 null。`latest_episode` 補充原始成交均價計算的 `open_ratio/close_ratio`，不以當前 scale 改寫歷史成交。

`v0.3.0+16` 的 FR 表單使用「迴歸值（歸零點）」「開倉匯率」「清倉匯率」。迴歸值留空時輸入和顯示 A/B 比值，開倉閾值小於清倉閾值；填寫後換算爲迴歸百分比，開倉百分比大於清倉百分比。表單、卡片和詳情采用相同口徑。獨立顯示倍率已移除；比值和迴歸值統一使用原始 A/B 單位，填寫/清空迴歸值不重寫原始開清閾值。FR 主表單隱藏持倉價值比例，新建默認 1，編輯及複製保留已有合法值；非 1 的既有比例在高級設置中只讀顯示。FR 表單使用單一開清閾值，不展示梯度選項。

最小金額查詢可攜帶 `futures_ratio=<A/B價值比例>`：返回 FR/SR 較大腿金額；不帶參數返回普通逐腿限額。表單打開、換腿、類型或價值比例變化時查詢，閾值、倉位限額和槓桿變化不重查。

### 倉位階梯字段

創建請求的頂層字段名爲 snake case：`position_ladder`。它接受內置價差或比值策略，結構爲 `open`/`close` 數組，每檔爲十進制字符串 `threshold` 與 `target_notional`；每側最多 500 檔，金額不得超過現有 `max_position_notional`。普通閾值按 bps 傳輸，比值閾值按原始 A/B 比值傳輸。開倉金額是策略的累計持倉上限（普通策略逐腿限額），清倉金額是兩腿成本持倉均值的保留額，不能當作本次下單額或兩腿合計金額。Hedging 讀 DTO 使用 `positionLadder`。

普通策略前端把每側梯度放在對應開倉/清倉價差下方。新建卡片兩側默認各兩級，按當前倉位限額生成開倉半額/全額與清倉半額/0；默認閾值從原開清值按其間距遞進。開倉顯示價差和上限遞增，清倉顯示價差和保留額遞減。添加、頂部插入和刪除按數組順序重新編號；`%`/bps 切換繼續保留規範閾值，手工編輯金額後不會被限額變化覆蓋。

`POST /hedgings` 省略該字段表示沒有階梯；`PUT /hedgings/{id}` 省略字段保留當前配置，顯式 `null` 清除，傳對象則整體替換。若已有階梯同時切換策略類型，必須顯式傳 `null` 或新對象；省略會拒絕請求，避免沿用不同單位的閾值。該配置複用既有控制狀態保存，不新增 SQLite 列；動態階梯目標不落庫，重啓從權威持倉恢復。

## 卡片倉位分賬（2026-09-21）

Hedging 兩腿 `position` 返回該卡片訂單歸屬的數量與成本均價；`observedPositions` 保留賬戶真實方向倉位用於風險參考，不再被前端選爲本卡片倉位替代值。可選 `allocation` 返回 `accountQuantity`、`allocatedQuantity`、`unallocatedQuantity`，未同步時爲空；現貨賣出腿沒有對應的賬戶空頭庫存，因此不提供該差額。卡片沒有自有多頭時顯示零，不把另一張卡片的空頭顯示爲自身倉位。賬戶風險和交易所槓桿仍共享。

活躍 Hedging 允許複用單條同側腿，完整有序兩腿與策略類型重複仍返回 Conflict；停用組合沿用既有保存規則。

### 卡片控制與 pending 狀態

風險閾值爲 0 時禁用；普通止損使用 bps，FR/SR 使用 A/B 比值；`runtime_state.stop_loss_closing` 表示止損已觸發、仍在只減倉平倉到持平，`runtime_state.stop_loss_at_ms` 爲最近一次有倉位時止損觸發的毫秒時間（價差圖標“止損”）；更新省略保留，止損或 AB 顯式 `null` 清除。AB 僅 SF/SS；滿倉禁開僅普通策略。SR 使用 A 現貨/B 合約和固定價值比例 1，FR 使用兩條合約腿。

333ms 掃描器按原身份查詢，發送年齡和重查間隔爲 4.8 秒，Gate CrossEx 爲 600ms。Tick 發現 pending 超過 8 秒時，普通最多總計 2 次調用、風險減倉最多 12 次，重調保留原數量並使用新 ID；兩個 pending 或次數耗盡停止卡片。舊 ID 仍可查詢；active/update 不清除 stopTrade，風險一次恢復可清除。啓動從賬本恢復未決原身份供確認，卡片 stop/AB/重調次數不持久化。

## 卡片操作接口（2026-09-23）

創建/更新卡片均接受 `card_options`，讀取時位於 `execution.card_options`。更新省略時保留，傳入時替換整組；前端編輯草稿保存整組。字段爲 `start_time_ms`（Unix 毫秒，默認 0）、`adjustment`（`at_ms/done/entry/exit/min_order_notional/max_order_notional`）、`transfer`（null/`short-a-to-b`/`long-b-to-a`，僅 FF）、`disable_hl_reverse_close`、`price_alert`、`price_alert_only_rise`、`greater_price_alert`、`less_price_alert`、`rate_multiply`（歷史 JSON 兼容字段，默認 1，不參與校驗、顯示、提醒或交易計算；新建、編輯及複製統一提交 1）。Decimal 字段傳十進制字符串；普通閾值使用 bps，比值策略使用原始 A/B 比值。迴歸值複用原有 futures_ratio.regression_ratio，不新增第二份配置。

| 方法與路徑（共同前綴 `/api/v1/hedgings/{id}`） | 請求 | 效果 |
|---|---|---|
| POST `/close` | 無 | 202，保存 `quantity=0`、`status=reduce-only` 並同步 HedgingRuntime；保留全部策略和執行配置，不要求開倉名義金額 |
| POST `/open` | 無 | 202，記錄一次一鍵開倉請求，由 3 秒內下一次兩腿行情批次消費：跳過開倉閾值、按下單範圍最小金額和當時 BBO 開一批，其餘開倉門控不變；未運行/禁開/stopTrade 返回 400 `open_unavailable` |
| POST `/rebalance` | `{ "mode": "fill" }` 或 `reduce` | 202，設置一次請求，由下一個有效行情計算消費，繞過 status/startTime；金額差不足 9.9 拒絕 |
| POST `/reset-position` | `long_quantity/long_price/short_quantity/short_price` | 204，修改卡片賬務，非負數量、非零數量要求正價格；不下單 |
| POST `/force-calc` | 空 | 204，嘗試結算並清空卡片賬務；最近開倉不足 2500ms 拒絕；不平倉 |
| GET `/profits` | 無 | 當前卡片收益數組 |
| POST `/profits` | `{ "amount": "-1.25", "remark": "修正" }` | 新增手工收益，返回數組；不改成交賬本 |
| DELETE `/profits/{profit_id}` | 無 | 204，僅刪除本卡片的該收益 |

卡片列表/詳情另返回 `runtime_state`：`worker_running/stopped/single_leg/disable_open/risk_reduction/risk_recovery_used`、`ab_pending`、`rebalance`、pending 的 client ID/次數/年齡，以及 `close_ladder`：有平倉階梯時爲最近一次信號 Tick 實際比較的平倉檔 `{index, threshold, unexecutable}`，`unexecutable` 列出持倉已到、但按原生定量（如單腿最小數量單位）無法下單而被跳過的保留檔下標；無平倉階梯、強減或一鍵開倉 Tick 時爲 null。該字段只讀展示，不參與下單。`disabled` 不表示風險強減 Worker 已退出；維護暫停才 join 所有下單者。卡片賬務和不可變審計是兩套明確標註的查詢，收益列表不會僞裝成真實資金費賬單。

最大參考塊缺省 100、合約槓桿缺省 1；普通止損可爲零或負數。FR 的請求價值比例不在 [0.1,10] 時規範化爲 1，存量讀取和編輯也使用同一回退。

## 全局卡片風險與收益摘要

- `GET /api/v1/card/settings` 返回 `{settings,configured,held_cost}`；金額爲 Decimal 字符串。`PUT` 保存 `max_hold`、`mmr_forbid_open`、`mmr_force_reduce`、`liq_forbid_open`、`liq_force_reduce` 和 `adl_liq_clean`。上限非負、風險閾值沿用 0–100 校驗；默認 MAX_HOLD=0、ADL/LIQ 清理啓用。全局配置存在時四項閾值覆蓋所有卡片。
- `GET /api/v1/hedgings/{id}/profit-summary` 返回四個累計成交均價、兩腿累計開倉訂單量（含 pending）和 `realized_profit`，未知均價/利潤爲 null。已有 profits 響應增加數值 `type` 與可空 `start_ts_ms`（已成交開倉訂單的最早原始時間）：0–5 爲策略結算、102/103/104 爲整點估算、200 爲手工利潤。
- 普通 stopLoss 限制在 ±10% 範圍內；借幣及未支持市場繼續拒絕。

### FR 輸入與顯示單位（2026-10-10）

FR 未填迴歸值時，單一閾值、階梯和卡片均顯示原始 A/B 比值；開倉比值遞減、清倉比值遞增。填寫回歸值後，統一使用 `200 × (R-r)/(R+r)` 百分比，開倉百分比遞增、清倉百分比遞減。界面和後臺的 R 均使用原始比值單位。SR 既有百分比模式不變。

舊顯示倍率即使仍保存在兼容字段中也不再生效：原始比值 `46.2` 統一顯示 `46.2`，歷史原始閾值 `0.0448` 如實顯示 `0.0448`。移除倍率不遷移閾值，也不會將其改成 `44.8`；相同幣對仍可保存不同交易條件，排障應覈對原始閾值和迴歸值。

階梯保留獨立的原始閾值字符串。打開編輯、改變回歸值、取消及未改閾值保存均不重新解釋歷史數值；僅用戶編輯某檔閾值才執行反向換算。不遷移歷史階梯，不改變引擎嚴格不等式、下單或清倉行爲。舊版無迴歸值但按百分比輸入的閾值會按真實比值回填；修正其業務條件須單獨確認，不能自動將 0.796945 等歷史原值改爲 0.0226。
