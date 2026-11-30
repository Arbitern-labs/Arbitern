# arbitern 0.0.80 業務語義基線與移植矩陣

最後覈對：2026-08-23。

本文把 arbitern 0.0.80 的可驗證業務行爲固定爲 arbitern 控制與交易閉環的參考基線。arbitern 定義“系統做什麼”，本項目現有六邊形架構定義“代碼放在哪裏”；不得爲了照搬 arbitern 的模塊佈局破壞 Domain → Ports → Engine/Adapters → Apps 的依賴方向。

## 證據邊界

- 鏡像：`arbitern-bot-archive:0.0.80-9e3eaad6106ba72f`，revision `a2262b707633ab815dd16d41596579cb2d087252`。
- 可讀構建產物：`SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js`，SHA-256 `1ceb83b1e00d798110b54f16625fcb44110413831353b00b5ff27b4a219d0cdb`。
- 這是 Bun bundle，不是原始 TypeScript。SQLite schema、RPC schema/handler、表達式引擎和運行循環可以逐行恢復；組件源碼文件名和前端像素級實現不能據此宣稱已恢復。
- 本項目特有約束優先：逐 tick 喚醒、兩腿各自 TTL-only 行情門禁、手續費成交後展示。PWA 新建 Hedging 使用兩腿合計的最小/最大下單金額與最大倉位金額，按更貴 BBO 計算共同數量；滑點高級項未啓用時每腿使用 5 tick。執行鏈不再支持舊數量型 Hedging；缺少金額設置的存量記錄不下單。啓動監控 DTO 繼續兼容，但監控不會生成交易目標。
  > 現行實現已改爲單腿限額：`max_position_notional` 限制每條腿各自的名義價值（FR/SR 按較大腿），本文“兩腿合計”的最大倉位金額僅是 arbitern 對齊時期的歷史記錄，以[控制 API](./control-api.md)與[策略卡片能力](./strategy-card-capabilities.md)爲準。

## 概念邊界

| 概念 | arbitern 0.0.80 語義 | 本項目六邊形歸屬 |
|---|---|---|
| Opportunity | 從啓用賬戶市場、pair 元數據和最新行情派生的查詢結果；不保存機會名稱 | Engine read model，App 只投影/篩選 |
| Metric | 返回 number/null 的命名錶達式資源 | Domain AST + ControlStatePort |
| Threshold | 返回 boolean 的命名錶達式資源，可帶一個參數和通知值 | Domain AST + ControlStatePort；通知調度在 Engine |
| Strategy | 返回兩腿合計 quote 目標名義價值的命名數值表達式，帶參數槽聲明 | Domain AST + ControlStatePort |
| Hedging | 賬戶綁定的 long/short 兩腿、scale、long-leg quantity、狀態、strategy 和 params | Domain aggregate + ControlStatePort |
| Adjustment | strategist 每次真正改寫 Hedging quantity 的不可變審計記錄 | Domain fact + ControlStatePort append/query |
| Episode | 一次從實際成交開始、到兩腿歸零並終局對賬的交易輪次 | Engine aggregate + Persistence/query Port |

## Hedging 契約

公開字段爲：

```text
id, long, short, scale, quantity, status, strategy, params, createdAt
```

- `long` / `short` 都是 `{market, pair, account}`。
- `quantity` 是 long leg 的目標合約數量；short leg 目標是 `-quantity * scale`。
- `scale > 0`。short-side 價格類變量在公式求值前乘 scale，數量類變量除 scale，金額/比例/時間不縮放。
- 狀態只有 `disabled`、`reduce-only`、`running`。
- `running` 與 `reduce-only` 共用活躍腿唯一約束；任一輸入 leg 已屬於其他活躍 Hedging 時拒絕。
- short market 必須支持開空；兩腿不得是同一 market + pair。
- insert 接收 long/short/scale/quantity/status/strategy/params；update 只接收 id/scale/status/strategy/params，不允許換腿或直接改 quantity。
- update 會清空內部 `notional`，令 strategist 下一次按策略變化重新量化。
- SQLite 內部另存 `keyword` 和 nullable written `notional`，兩者不是公開可編輯字段。

PWA 的新建表單直接錄入做多與做空幣對，不再使用中性的 A/B 加方向二次映射。錄入先全局搜索幣種並顯示 Venue/產品，再自動綁定唯一合格賬戶或讓用戶選擇多個賬戶。新建時固定 `scale=1`，依次錄入策略名、兩腿幣對、兩腿合計的最小/最大下單金額與最大倉位金額，以及可選高級滑點；兩腿用更貴的動作 BBO 計算同一絕對數量，未啓用自定義滑點時使用 5 tick。策略新建、列表、詳情和編輯都留在中間策略欄。該流程只使用內置 `spread-threshold-position`，舊數量 DTO 不再參與更新或執行。

## 表達式語義

### 文本語法

- 數值、`null`、變量、括號。
- 算術：`+ - * /`；null 合併：`??`。
- 比較：`> >= < <= == !=`；邏輯：`&& || !`。
- 三元：`condition ? when_true : when_false`；單目負號：`-x`。
- 函數：`abs`、`min`、`max`、`snap`、`sign`、`sqrt`、`pow`、`exp`、`log`。
- 優先級從低到高：`?:` → `??` → `||` → `&&` → 比較 → `+ -` → `* /` → `! -` → 原子/函數。

### 值和錯誤

- 普通算術任一側爲 null 時結果爲 null；`??` 只在左側爲 null 時求右側。
- `==`/`!=` 可以比較 null；大小比較任一側爲 null 時恆爲 false。
- 除零、非正 snap 網格和非有限 sqrt/pow/exp/log 是受控求值錯誤。
- strategist 遇到缺變量、受控錯誤、null 或負結果時保持當前 quantity；結果爲 0 時立即把非零 quantity 改爲 0。
- 變量覆蓋和參數槽使用同一 AST；Strategy 參數引用必須與槽位一一對應，Hedging 運行前不得含 null。

## 內置策略

### `none` / 手動調倉

- 表達式：`#0`。
- `#0` 是兩腿合計 quote 目標名義價值。
- 參數默認 0 USD、步長 20。

### `spread-grid` / 價差網格

- 參數：起始價差 1%、每格名義 20 USD、價差步長 0.5%、最大名義 100 USD。
- 開倉價差：`2 * (short.bid - long.ask) / (long.ask + short.bid)`。
- 平倉價差：`2 * (short.ask - long.bid) / (long.bid + short.ask)`。
- 當前倉位名義由 `long.notional - short.notional` 表示。
- 開倉跨過一條網格線增加一格；平倉退回下一條線才減少一格。滯回固定爲一個網格步長，燒進表達式，不是全局 entry/exit 配置。
- 0.0.80 明確清空舊 open/close rule-set，不做語義遷移；因此本項目不能把原有 entry/exit 閾值稱爲兼容實現。

## Strategist

- arbitern 每 1000ms 掃描 `running` Hedging；本項目保留逐 tick 喚醒，但對同一行情版本組合去重，並繼續使用每腿 2 秒 TTL。
- 僅使用 LastPrice 做名義換算：`price_sum = long.last + short.last * scale`。
- 兩腿共同 lot step 由 long lot、short lot 和 scale 的十進制最大公約數關係確定。
- 最小可執行數量：`ceil(max(longMin/longPrice, shortMin/(shortPrice*scale), lotStep), lotStep)`。
- 價格漂移門檻：`max(minExecutable, 10/price_sum, 1% * currentQuantity)`。
- 目標數量：`notional / price_sum` 按共同 lot step 量化。
- written notional 爲空或變化時使用“策略變化步長”，相同 notional 下只因價格漂移產生的新量使用 drift 步長。
- 真正改寫後追加 Adjustment；`strategy=<id>` 表示策略輸出變化，`strategy=null` 表示價格漂移再平衡。

## Executor 與 Episode

- arbitern 每 500ms 計算 `longDelta = quantity - actualLong`、`shortDelta = -quantity*scale - actualShort`。
- `reduce-only` 丟棄會擴大任一腿風險敞口的計劃。
- 本項目正常交易要求兩腿同時 Ready；會擴大風險敞口的腿執行 prepare，任一腿 stale/Noop/Blocked 或 prepare 失敗時兩腿都不 place。通過後兩腿併發提交，不宣稱跨市場原子性；單腿結果由獨立補倉路徑處理。
- 開倉始終執行 lot/minNotional 門檻；減倉是否豁免 minNotional 讀取 arbitern 產品級 capability。20 個產品中 Binance Futures、Aster Futures 和 Kraken Futures 的 `reduceExemptMinNotional=true`，其餘產品的減倉仍受 minNotional 約束。
- PWA 金額驅動 Hedging 默認 5 tick 價格容忍，只有用戶啓用高級滑點後才保存自定義 tick；兩腿合計的最小/最大下單金額與最大倉位金額保存在執行設置中，舊單次數量記錄繼續兼容。這些設置不進入 Opportunity；舊監控 DTO 中的可選 slippage 不進入 Hedging 執行鏈。
- 第一筆唯一匹配活躍 Hedging 腿的實際 Fill 創建 Open Episode；arbitern 0.0.80 沒有匹配或匹配多個時只歸檔，多匹配同時告警且不執行該成交的自動 ADL 目標調整。本項目已按這一唯一匹配規則修正，不額外新增歧義成交的自動 ADL 流程；詳見[選擇性修正](./audits/2026-09-06-arbitern-selective-fixes.md)。Fill/Funding 按 leg+id 冪等落庫並逐條摺疊輪次。
- fee 在所有 Adapter 中統一爲收費負、返傭正；quote fee 獨立累計，base-asset fee 才以 quote 換算值修正 cashflow。單腿已實現值爲 `cashFlow + basisNotional`，淨收益再加兩腿 fee 與 funding；PWA 已顯示這兩個投影。
- Settler 每 2 秒檢查 quantity=0 的 Hedging，優先讀取內存中的動態 Formula 目標；兩腿實際殘量按各自產品 capability 判定 dust 並連續滿足 5 秒後，無事實的空 Episode 刪除，有事實的 Episode 進入 Settling。Settling 滿 10 秒後補拉並全量重算爲 Closed，失敗 30 秒後重試；另有每 60 秒執行的 Open Episode funding 回填。
- Liquidation/ADL 會按成交量減少 Hedging quantity、清空 written notional，並把 running 改爲 reduce-only。

## 後臺 Worker 與實時 Exchange 事件

- arbitern 共同 supervisor 在 Worker 未處理異常後按 1、2、4 秒遞增至 30 秒重啓，成功運行後重置。Settler、Funder、Strategist、Executor 與 Threshold 都服從該生命週期；單輪明確建模爲結果值的 book/prepare/place 失敗仍在 Worker 內處理。
- watched scope 每 1 秒由 active Hedging 和 PairDefinition/純監控兩腿全量重算；完整替換意味着最後一個 owner 刪除後必須退訂，不能只增不減。經產品決策，本項目不再移植 arbitern 的 product scope 或全市場行情慢檔，賬戶與 Episode 不擁有公共行情。
- 每筆私有實時 Fill 在 Episode 歸屬和持久化結果之前進入全局無界 Fill Hub。實時重複 Fill 仍發佈 Hub，但 Guardian 將其作爲單條 duplicate 錯誤隔離；沒有活躍 Hedging 或關閉水位後的遲到 Fill 仍歸檔，後者不創建新 Episode。
- strategy、book、prepare、place 四階段錯誤進入全局 Alert Hub；同一 `(leg,stage)` 5 秒內只發布一次。對外 Fill/Alert DTO 分別由 `/api/v1/exchange/fills`、`/api/v1/exchange/alerts` WebSocket 提供，不承諾歷史回放。
- Settler 缺賬戶產品、pair/quote rate、scale 或 residual final price 時不僞造終局：Episode 保持 Settling，單輪 Blocked 後按 30 秒再試。Funder 的單腿失敗只記錄並丟棄該腿本輪結果，其他腿繼續；當前時鐘小時仍寫入 gate，通常到下一小時纔再次補拉。

## 當前差異與移植狀態

| 領域 | 當前狀態 | 與 arbitern 0.0.80 的明確差異/剩餘項 |
|---|---|---|
| Domain | 已有 Formula AST、Metric/Threshold/Strategy、Hedging/Adjustment、Episode、強制減倉值對象，以及 arbitern 20 產品靜態交易 capability 單一事實源 | 舊 PairDefinition/PairTarget 類型只爲讀取舊狀態並 tombstone 保留；啓動與運行期監控均不生成 PairTarget，不能稱爲 arbitern Strategy |
| Strategist | arbitern 公式、共同 lot、最小量、名義量化、drift threshold、Adjustment 核心已有確定性實現；HedgingRuntime 已在生產入口逐 tick 驅動所有 Hedging | 生產入口仍保留舊 PairStrategyWorker 兼容路徑；arbitern 的 1000ms 掃描被本項目已確認的逐 tick + 版本去重 + TTL 替代 |
| Ports | `ControlStatePort` 覆蓋資源/Hedging/Adjustment/執行設置/強制減倉、Strategy source/attached 分頁及 Hedging 服務端篩選分頁，`EpisodeStatePort` 覆蓋輪次寫入、latest、服務端篩選和複合遊標查詢 | 兼容 pair definition/target 方法尚未移除 |
| SQLite | schema v10：增加只 upsert、不因單次缺失刪除的幣對目錄緩存，併爲 Hedging 分離不可變 ID 與可編輯 `display_name`；獨立資源、hedgings、adjustments、強制減倉冪等鍵、episodes/fills/fundings、notifications、access_tokens、logs、兼容表與監控刪除 tombstone 並存 | 展示名稱是本項目控制檯擴展；舊記錄保留原 ID 並以該值回填名稱。tombstone 是本項目固定監控兼容面，不冒充 arbitern Opportunity 資源；令牌只存摘要，通知 config 爲明文 JSON；配對/會話新建 schema 已刪除，舊庫遺留表不做破壞性清理；Episode 終局 history 採用精確賬戶產品解析與穩定原生 ID 冪等補寫，當前設計無需獨立 checkpoint 表 |
| 邏輯賬戶 | 一個 Venue 賬戶以 schema v3 分離交易所 `exchange_account_id` 與全局唯一 alias，並保存一份憑據、`enabled_markets`、`disabled`；八個 Venue 保留 arbitern `create()` 的身份、賬戶模式和產品映射，但保存門禁更嚴格：讀取官方 Key 元數據並要求運行時實際使用的完整交易權限。可觀測到的提現/資金寫權限作爲非阻斷狀態持久化並由前端提示；Gate 仍拒絕無法由當前運行時完整約束的交易對白名單。逐產品快照移到保存後的運行時，支持 PUT/DELETE 和 v1/v2 原子遷移。Gate 五產品同屬一個邏輯賬戶；Aster 使用單一 EVM 私鑰派生 UID並分別驗證 Futures/Spot | 這是有意的權限檢測增強：不再復刻 arbitern 對 Gate/Kraken/Aster 等只讀探針的樂觀誤報；資金權限由用戶自行決定，不改變產品交易能力；Gate unified wallet 按產品暴露相同權威 equity；Binance/Gate Stock 已裝配 arbitern 的 30 秒倉位對賬與 3 秒終態成交輪詢。 |
| Episode | 每筆實時 Fill 先發布 ExchangeEventHub，再 durable fact 後投影；實時 duplicate/無匹配/多匹配/關閉水位遲到語義、腿級冪等 fold、產品 capability dust、Open→Settling、空輪次刪除、Liquidation/ADL reduce-only、Episode/腿級事實/Adjustment 三類複合遊標及 Episode 調倉時間窗已實現；Open funding 每 60 秒調度並按小時去重，Settling 等待 10 秒後用兩腿權威 history 原子重建 Closed，失敗 30 秒退避 | 真實交易所聯網歷史拉取仍取決於用戶憑據與交易所可用性；離線協議和失敗恢復路徑均有確定性測試。 |
| App API / PWA | 持倉來自 AccountMirror；Hedging/Episode/腿級事實/Adjustment 均按 arbitern 複合遊標查詢；Hedging read model 包含獨立展示名稱、穩定 ID、實時 metrics、倉位和賬戶風險，編輯器可重命名但不改引用；邏輯賬戶、Formula 資源、通知、Token 和六級日誌分頁均可管理；兼容監控可確認刪除並持久停用 | 可編輯展示名稱是本項目 UI 擴展。配對碼、瀏覽器會話與 Auth Gate 已按產品要求刪除；監控刪除屬於本項目固定配置兼容行爲，不聲稱爲 arbitern Opportunity CRUD；獨立統計和全量導入/導出沒有 arbitern operator handler 直接證據，因此不憑空增加 |
| Threshold 通知 | 對所有 Hedging 評估帶 `param`/`notify` 的公式，生成 arbitern 四行消息；獨立 5 秒 Monitor、Lark/Bark/Telegram 併發投遞和 cooldown 已裝配 | 真實服務商憑據未聯調 |
| Token / Session | `arbitern_` 一次顯示令牌、SHA-256 摘要、last-used 節流仍保留 | 配對碼、Cookie 會話、設備列表與認證門禁已完整刪除；控制面固定 loopback 本機直入，這是用戶批准的項目差異 |
| Executor | 已實現逐 Hedging 金額驅動的共同單批數量與逐腿滑點 tick（未自定義時 5 tick）、產品 capability minNotional/reduce-only、嚴格雙腿 prepare/place、共享腿組合鎖和 150ms 單腿補倉；20 產品精確賬戶路由和 `OrderRecoveryPort` 已裝配；賬戶狀態過期只阻止擴倉，已發出訂單按 identity-bound pending 進入限次事實恢復 | 不採用 arbitern 500ms 正常收斂或三種同步確認包裝：正常交易僅由平衡 Tick 觸發，不平衡與訂單恢復複用 150ms 掃描；請求未發出才撤銷 Intent，單腿未知在 Future 返回並重新持鎖後按上限重發；缺少完整金額設置的記錄不執行；不提供繞過 Hedging 的通用 HTTP 下單或資金劃轉 |
| Worker 與行情 ownership | arbitern 共同 supervisor、1 秒 watched scope、完整 owner 移除、Fill/Alert Hub 均已裝配並有確定性測試 | 經產品決策取消 5 秒 product scope 和全市場行情；PairDefinition/純監控屬於本項目兼容 owner；靜態 `markets.json` 不參與運行期刪除，配置文件熱重載仍未實現 |

## 0.0.80 直接證據索引

- Episode 狀態枚舉與 schema：bundle `46760`、`27119` 附近；fill/funding fold 與生命週期運行循環：`86880–87210`、`89020–89380` 附近。
- 內置 `spread-grid` schema/migration：`95254–95339`；它把一格滯回寫入策略表達式，而不是全局 entry/exit 閾值。
- Notification schema/SQLite/runtime：`48123–48188`、`95610`、`78940–79620` 附近；渠道是 Lark、Bark、Telegram，帶 cooldown，發送失敗只記錄告警。
- Token/session schema/runtime：`52750–52766`、`78642–78686` 附近；數據庫只保存 `tokenHash`，明文只在簽發時返回，`lastUsedAt` 更新有節流。
- Logs schema/runtime/handler：`52950`、`79080–79300`、`88553` 附近；六級篩選，按 `timestamp/id` 倒序遊標分頁，每 5 秒、每批最多 200 條寫入，每小時清理並保留 30 天。
- Episode/fill/funding 查詢 schema 與 handler：`56890–57020`、`78770–78845`、`87800–88400` 附近；Episode 按 `openTime DESC,id ASC`，腿級事實按 `timestamp DESC,leg ASC,id ASC`，均使用 `limit+1` 和複合遊標。
- Hedging 查詢 schema 與 handler：`56890–56920`、`79120–79145`、`88220` 附近；search/strategy/statuses 在存儲查詢內過濾，搜索 LIKE 模式轉義，按 `createdAt DESC,id ASC` 使用複合遊標。通用 `Uc` 分頁只校驗非負數，因此 `limit=0` 返回空頁而非參數錯誤。
- Strategy 查詢 schema 與 handler：`56700`、`56890`、`88378–88410` 附近；按 id 升序、字符串游標分頁，`source` 爲 any/builtin/custom，並以 Hedging 分組計數返回 `attached`。
- Binance Stock：賬戶市場初始化 `65680–65800` 把 Stock 放入現貨錢包且不讀取 `enableFutures`；公開 Equity 目錄/WS `71580–72480` 使用 BAPI tokenised-assets、exchange-info 與 `nbstream`；賬戶 `80690–80980` 先檢查 `equity/order/open-orders`，再從 Funding Wallet 的 `EQ_` 資產生成倉位並輪詢訂單/成交。

以上行號只作爲當前 SHA-256 已固定 pretty bundle 的定位錨點；bundle 更新後必須重新覈驗，不能跨版本沿用。

## 完成判定

只有以下條件全部成立纔可以聲明“已完成 arbitern 0.0.80 對應能力”：

1. 行爲有 arbitern 0.0.80 bundle/schema/handler/runtime 的直接證據，或明確標爲本項目特有差異。
2. Domain、Port、Engine、Adapter、App 的所有權符合現有六邊形架構。
3. 關鍵公式、狀態遷移、唯一性、參數關聯和恢復語義有確定性離線測試。
4. 真實賬戶/API 未執行的部分明確標記爲未聯調，不用模擬測試冒充線上驗證。
5. 項目狀態、控制 API、架構 JSON/HTML 與代碼一致，並通過完整門禁。
