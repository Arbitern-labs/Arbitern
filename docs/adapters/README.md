# Adapter 數據契約與計算索引

## 共享資料驗證

對交易或賬務有影響的欄位須按產品協議解析。有效 BBO 的價格為正，買價不高於賣價，數量不得為負。成交、標記及指數價格均須為正。資金費率的絕對值上限為每期 5%，下次結算時間的允許範圍為目前時間前一天至後九天，行情時間最多可比本機時間快一天。所有實時行情管線在行情寫入前執行正規化欄位校驗。有效規格會清除同一交易所、產品及品種的規格異常。

原單查詢、撤單和掛單列表若無法解析必要欄位，可從 `OrderRecoveryPort` 回傳 `OrderExecutionError::DataParse`。賬戶後臺發佈並以異常後成功對賬的 REST 快照清除開倉門控。

## Binance 與 OKX 協議欄位

交易規格的最小價格變動、數量步長及原生合約乘數須為正。以基礎幣下單的 Binance USDⓈ-M 產品由原生數量直接表示基礎幣，OKX Swap 以 `ctVal` 換算合約張數。OKX 公開品種端點沒有最小名義金額欄位。Binance 現貨 `bookTicker` 並未提供原生時間，沿用接收時間。OKX `balance_and_position.balData` 只提供 `cashBal`，可用餘額由 `account` 頻道與 REST 快照維護。

清理只通過 `fetch_instrument_metadata` 查詢交易規則，不依賴 REST LastPrice，也不因此啓動行情管線。全量賬戶查詢確認沒有資產/訂單時，只保留餘額覆蓋所需的產品標記，不準備交易規則；實際減倉繼續要求 WS 有效盤口。Gate `/futures/usdt/orders?status=open` 使用 `limit=100`，`/futures/usdt/price_orders` 使用 `limit=100`。

## 價差圖副圖歷史：溢價指數與已結算資金費率（2026-10-19）

`MarketDataAdapter::fetch_rate_history(subscription, RateHistoryKind, from_ns, to_ns)` 只做一次性公開 REST 讀取，不啓動訂閱、不寫 Store；默認返回 `RateHistoryUnsupported`，沒有原生公開接口的市場不得用標記價/指數價推算冒充。溢價點爲交易所溢價 K 線的 1 分鐘收盤（時間取開盤時間），已結算費率爲每個結算週期一個點（不是實時預測費率）。下表接口與參數於 2026-10-19 從可直連交易所的主機實網覈對，各響應形狀已作爲解析迴歸夾具。

| Venue / 產品 | 溢價指數歷史 | 已結算資金費率歷史 |
|---|---|---|
| Binance USDⓈ-M | `/fapi/v1/premiumIndexKlines` 1m，`startTime/endTime`，每頁 1000，複用分鐘 K 線分頁器 | `/fapi/v1/fundingRate`，`startTime/endTime/limit=1000` |
| Aster Futures | `/fapi/v3/premiumIndexKlines` 1m，`limit=1440`（24h 一頁） | `/fapi/v3/fundingRate`，`startTime/endTime/limit=1000` |
| Bybit Linear | `/v5/market/premium-index-price-kline` interval=1，每頁 1000、倒序翻頁（行只有 OHLC） | `/v5/market/funding/history`，`startTime/endTime/limit=200` |
| Bitget USDT-FUTURES | `/api/v3/market/history-candles?type=premium` 1m（`type` 區分大小寫，`PREMIUM` 會靜默返回成交 K 線） | `/api/v2/mix/market/history-fund-rate`，僅 `pageNo/pageSize=100` 分頁，最多 5 頁直到早於窗口 |
| Gate USDT Futures | `/futures/usdt/premium_index` 1m，必須同時傳 `from/to/limit=1000`（缺 `limit` 只回 100 行，單傳 `from` 會被忽略） | `/futures/usdt/funding_rate`，`from/to/limit=1000` |
| OKX Swap | `/api/v5/public/premium-history`：約每分鐘一筆快照（非 K 線），每頁 100，按 `after` 翻頁，24h 約 15 頁 | `/api/v5/public/funding-rate-history`，`after/before/limit=100` |
| Hyperliquid Futures | Info `fundingHistory` 的 `premium`：小時級 | 同一響應的 `fundingRate`：小時級 |
| Kraken Futures | 不支持（charts 只有 mark/spot/trade） | `/derivatives/api/v4/historicalfundingrates` 的 `relativeFundingRate`（小時級小數費率；接口無時間過濾，返回約一年） |
| Gate CrossEx | 應用層映射到原生 Gate/Binance/OKX 合約後讀取，無映射時不支持 | 同左 |
| 現貨、槓桿、股票 | 不支持 | 不支持 |

口徑差異：Binance、Bybit、Bitget、Gate、Kraken 的實時溢價由 `(mark − index) / index` 推算，歷史是交易所公佈的溢價指數，兩者可能略有差異；OKX、Hyperliquid 實時與歷史都用交易所原生 `premium`。Kraken 實時費率當前取 ticker `fundingRate`（交易所定義爲絕對值），與歷史的 `relativeFundingRate` 單位不同，見[項目狀態](../project-status.md)待確認項。

## 手工全賬戶清理端口（2026-09-22）

清理初始化及賬戶／訂單錯誤在跨端口轉換時保留 HTTP 狀態與錯誤類別。Bitget Spot/Futures 的 `account_mode` 網絡請求不得包裝爲認證錯誤；所有產品複用 Engine 的清理查詢退避，不能據此重發未知提交。公開規則查詢保留底層錯誤來源，以區分 HTTP 限流／網絡異常與不可執行產品。

當前 20 個賬戶產品提供全產品未完成訂單枚舉；衍生品另提供不受策略目錄過濾的非零倉位 instrument 發現。分頁必須完整，外部訂單按原生 ID 查詢和撤銷；無法證明完整覆蓋時返回錯誤，不能用空列表代替。公開目錄用於規則和執行能力覈對，原生賬戶中的目錄外倉位/訂單會阻止清理。具體已支持條件單複用原生恢復接口，其餘被檢測到後明確阻止重置。該攔截在「全部平倉並重置」中按整個賬戶產品生效；單卡清倉收尾覈驗通過 `list_instrument_open_orders` 只攔截本卡片當前腿交易對上的不支持訂單（Binance U 本位算法單缺少 `symbol` 時仍攔截），其他交易對上的條件單/算法單既不阻斷也不作爲普通訂單返回。此能力只由顯式維護流程調用，不新增週期正常下單。

OKX Swap 共享賬戶 REST/WS 把倉位、訂單和成交的原生合約張數乘 `ctVal` 轉基礎幣數量；應用裝配向賬戶 Adapter 注入與執行側相同的 `OkxSwapContractSpec`。受管合約缺乘數報錯；私有流各頻道先按受管範圍過濾再換算，賬戶裏未受管、無目錄乘數的合約直接跳過，不能讓整條流斷開。Spot 數量不轉換。Bybit Linear 的全賬戶訂單和倉位按 USDT/USDC 兩個 `settleCoin` 範圍分頁查詢；Spot 訂單不加 symbol 或 orderFilter，以覆蓋外部掛單及不同訂單種類。 Kraken 目錄、公開規則與賬戶 REST/WS 餘額共用原生資產別名歸一（`XXBT/XBT→BTC`、`XXDG/XDG→DOGE`、`ZUSD→USD`、`ZEUR→EUR`），保留 XAUT/ZETA 等現代資產原名和原生 instrument，避免賬戶現金校驗與清理幣種錯配。舊資產別名已按 2026-09-22 [Kraken Assets](https://api.kraken.com/0/public/Assets) 公開響應覈對，法幣餘額保留爲現金。Hyperliquid 的 `#` outcome 訂單按現貨識別，未進入當前目錄時明確阻止清理；不能靜默過濾。OKX 賬戶現金總額 `cashBal` 爲必需數量，缺失或無效時拒絕快照/事件。

2026-09-13 連接檢查補齊公共/私有 WS 和 Binance Cross Margin 利率輪詢的取消邊界；不修改行情字段、數量單位或下單語義。逐 Venue 範圍及驗證限制見[連接檢查報告](../audits/2026-09-13-adapter-connections.md)。

本目錄記錄生產 Adapter 實際調用的接口、歸一化公式、時間語義與來源。協議或計算代碼修改時，必須同步修改對應文檔；只有用戶明確要求架構圖專項同步時，才修改 `system-architecture.architecture.json` 和生成後的 HTML。

下單協議細節：[Hyperliquid 執行](./hyperliquid.md)、[Kraken 執行](./kraken.md)。

私有 REST 下單和賬戶 WS 不進入行情 `MarketFrame` / `ReferenceData` 數據契約；它們分別使用 `OrderExecutionPort` 與 `AccountEventStreamPort`，賬戶事件經 `AccountSupervisor → AccountMirror → AccountUpdate` 收斂。交易所 crate 第一層按功能組織：公共行情位於 `market_data/<market>/`，賬戶同步位於 `account/<market>/`，下單、恢復和歷史位於 `execution/<market>/`；產品 `mod.rs` 只導出具名職責文件。功能內 `shared/` 只複用同 Venue 的無狀態協議、傳輸輔助或參數化會話算法，crate 根 `shared/` 只保留憑據與跨功能無狀態能力；每個產品獨立創建並獨佔 Client、緩存、訂閱、隊列和關閉狀態。八個 Venue 的賬戶端點、事件和續期邊界見[賬戶事實與倉位收斂契約](../account-convergence.md)，下單簽名與安全邊界見[訂單執行 Adapter 契約](../order-execution.md)。20 個 arbitern 產品的 snapshot/stream、prepare/place/query/cancel/history 均已按精確賬戶產品裝配進生產入口。

賬戶倉位的統一邊界是 `PositionSide/OneWay + 非負 quantity`。Aster、Binance、Bitget、Bybit、Gate、Hyperliquid、Kraken 與 OKX 的衍生品 REST/私有流無論原生使用負 size、`Sell`、`short` 還是獨立 position side，都必須在構造 `AccountPosition` 前取絕對值；不得讓交易所 signed size 穿過 Adapter。`TradeFill.signed_quantity` 仍是帶方向的成交變化事件，Gate 下單 wire size 等協議字段也可以按交易所要求帶符號，兩者都不能與倉位 magnitude 混用。單向淨倉事實繼續輸出 `PositionSide::OneWay`；支持雙向的合約產品在執行邊界拒絕單向模式，Hyperliquid/Kraken 沿用單向參數；Hedging 的 Long/Short 腿角色決定其增倉和減倉應映射爲 Buy 還是 Sell。

完整私有快照的“缺失方向爲零”由共享 AccountMirror 統一實現，規則見[精確覆蓋與版本准入](../account-convergence.md#accountsnapshot-的精確覆蓋)。Adapter 不能先把同幣種的多空行裁成一條，也不能把已匹配倉位行中的非法數量當作零；REST 失敗保留舊事實並報告同步錯誤，私有流缺失數量同樣走現有錯誤路徑。所有數量仍以 Decimal 非負 magnitude 輸出，一向淨倉另存原生 `net_side`；未增加每幣對任務或請求。

2026-09-11 同類合約賬戶檢查與修正（不擴大風險指標首批接入範圍）：

| Venue / 產品 | 原生方向與數量 | 本次處理 |
|---|---|---|
| Binance USDⓈ-M / PM UM | `positionSide`、`positionAmt` | 原有必需數量校驗和 hedge-mode 缺側補零保留；補充只有 Long 返回時保留 Long、確認 Short=0 的迴歸。 |
| Bybit Futures | `positionIdx`、`side`、`size` | REST 的已匹配 `size` 改爲必需解析；WS 原本嚴格；首次缺側交給 Mirror。 |
| Bitget Classic / UTA Futures | Classic `posMode + holdSide`；UTA `holdMode + posSide`；REST/Classic WS `total`、UTA WS `size` | REST/WS 總倉位數量嚴格解析，不回退到 `available` 可平倉量；Classic 明確 one-way 模式改爲 OneWay + 原生淨方向；REST/WS 複用產品協議 helper，不靠 A/B 角色猜方向。 |
| OKX Swap | `posSide`、`pos` | REST 與 WS 的已匹配 `pos` 均改爲必需解析；不再缺值補零。 |
| Hyperliquid Futures | `szi` | REST 已匹配行嚴格解析；正負號只用於 OneWay 的淨方向，數量取絕對值；WS 原本嚴格。 |
| Gate Futures / CrossEx Futures | Gate `mode + size × multiplier`；CrossEx `position_side + position_qty` | 完整保留同幣種所有返回方向；REST/WS 共享方向解碼，CrossEx 所有方向均讀取原生 `position_qty`，已匹配倉位數量不得缺失補零。Gate 私有 WS 的單向/雙向倉位、訂單 `size/left` 與 `futures.usertrades` 成交都按同一 catalog multiplier 換成基礎幣；成交與 REST `my_trades` 共用一個歸一函數，避免同一成交 ID 兩版數量或手續費口徑不同導致賬本衝突（2026-10-30 線上 PTB_USDT 乘數 100 時曾少記 100 倍）。 |
| Aster Futures | `positionSide`、`positionAmt` | 數量原本嚴格；刪除空 instrument scope 時導入全部倉位的旁路，避免越出聲明覆蓋；賬戶餘額同步保留。 |
| Kraken Futures | REST `side + size`；WS signed `balance` | REST 已匹配 `size` 改爲必需解析；WS 原本嚴格。 |

已確認缺側零記錄使用成功完整快照的來源和觀測時間，不借用另一方向的風險值。行情、餘額、訂單與成交不屬於本次數量錯誤回退檢查範圍。具體“無持倉 / 未同步 / 未採集”展示見[風險契約](./account-risk.md#強平距離與展示)。

方向與總量字段依據：[Bitget Classic 持倉推送](https://www.bitget.com/zh-TW/api-doc/classic/contract/websocket/private/Positions-Channel)、[Bitget UTA 持倉推送](https://www.bitget.com/zh-TW/api-doc/uta/websocket/private/Positions-Channel)、[Gate Futures](https://www.gate.com/docs/developers/apiv4/en/futures/)、[Gate CrossEx](https://www.gate.com/docs/developers/crossex/)。

`TradeFill.fee` 採用 arbitern 的統一有符號現金流語義：實際收費爲負數，返傭爲正數。Binance、Bybit、Aster、Gate、Hyperliquid 與 Kraken 的原生正數收費字段在 Adapter 邊界取反；OKX 與 Bitget 已返回有符號費用時保留原符號。實時私有流與歷史補拉必須產生相同符號，禁止使用 `abs()` 吞掉 maker rebate。

全部 arbitern 八個邏輯 Venue 保存前都有獨立賬戶發現路徑；各 Venue 按自身端點和成功條件發現身份、賬戶模式和產品集合，逐產品快照在落盤後由運行時執行。Binance 先讀取身份與賬戶模式，Portfolio Margin 直接發現三產品，Classic 纔讀取 restrictions；Bybit 只判斷 `readOnly` 與三個產品數組是否非空；OKX 從 `api/v5/account/config` 精確要求 trade；Bitget Classic 使用 `coow/stow`，UTA 只使用 `uta_trade`；Gate 只組合賬戶模式和四類產品賬戶端點，不讀取 `account/main_keys`；Hyperliquid 驗證 API Wallet 與主/子賬戶關係，並檢查所有 Perp DEX，同時保留誤填 signer 時按留空處理的防呆；Aster 以 Futures balance 成功發現 Futures/Spot；Kraken 以 Spot Balance 與 Futures accounts 成功發現兩產品。成功發現的 `available_markets`、賬戶模式和驗證時間統一寫入賬戶持久庫；Hyperliquid 新增時只登記這些能力，保持 `enabled_markets` 爲空，用戶明確啓用產品後才創建賬戶運行時，其他 Venue 仍以發現產品作爲初始啓用集合。普通啓動和設置更新讀取該快照，新增賬戶、舊記錄遷移或用戶顯式刷新才重新訪問發現端點。顯式刷新失敗保留上一次有效快照；成功時移除已撤銷產品，但不會自動啓用新發現產品。同一響應中可觀察到的資金寫權限只作爲非阻斷提示；不會爲了該提示額外調用 其他 metadata 接口。App 使用 schema v3 分離交易所 UID 與用戶 alias，Gate CrossEx 產品歸屬 Gate 邏輯賬戶。任何響應只解析固定身份/能力字段和錯誤碼/消息，不記錄 header、query signature 或完整私有響應。

Binance Portfolio Margin 賬戶的 USDⓈ-M 產品快照沿用 arbitern：使用 `papi/v1/um/positionRisk` 做倉位全量對賬，並讀取 `papi/v1/um/positionSide/dual` 區分 One-way/Hedge Mode；雙向模式空倉必須保留獨立 Long/Short 零倉位，執行 Adapter 也會在初始化、註冊執行端口前緩存並校驗該模式，拒絕單向模式及 `positionSide=BOTH` 訂單。完整範圍與切換步驟見[雙向持倉要求](../order-execution.md#雙向持倉要求2026-09-15)。統一賬戶錢包不投影成 `MarketType::UsdmFutures` 餘額；`papi/v1/account.uniMMR` 作爲賬戶級 `AccountEquityToMaintenance` 保留原生方向，PM 私有流的 `riskLevelChange.u` 使用相同映射，`accountEquity` 仍由獨立錢包權益查詢提供，現貨餘額仍由 Spot Adapter 的 `/api/v3/account` 提供。普通 USDⓈ-M 不使用 `totalMaintMargin` 推算賬戶風險。私有流使用 `papi/v1/listenKey` 與 `wss://fstream.binance.com/pm/ws/`，UM `ACCOUNT_UPDATE` 只消費倉位、訂單和成交事實，不把統一錢包餘額當作合約產品餘額。Cross Margin PAPI Adapter 只保留舊狀態兼容，不由新的 arbitern 產品發現自動啓用。同一統一賬戶流可包含 UM/CM 兩類事件，各產品 Adapter 在邊界只接收自己的產品事件。發現階段把 Classic/Portfolio 模式寫入賬戶持久庫，後續啓動據此穩定選擇 SAPI/FAPI 或 PAPI，不在每次運行時裝配中重新探測模式。Portfolio Margin 的 U 本位能力由統一賬戶模式與 Spot/Margin 交易開關共同確認，不錯誤依賴 Classic Futures 開關。

Binance Spot 私有流與 arbitern 當前實現一致，連接 `wss://ws-api.binance.com:443/ws-api/v3` 後發送簽名的 `userDataStream.subscribe.signature`，不再創建舊版 Spot ListenKey。簽名訂閱失敗、服務端關閉或協議錯誤都會返回 `AccountSupervisor`，由其記錄產品級故障並退避重連；Cross Margin、普通 USDⓈ-M 和 Portfolio Margin 使用各自的 ListenKey 路徑。Binance Stock 是獨立 Equity/Funding Wallet 產品，不復用 Futures ListenKey。

Bitget 公開槓桿檔位查詢按[官方公開請求](https://www.bitget.com/zh-TW/api-doc/classic/contract/position/Get-Query-Position-Lever)發送查詢參數，不把項目展示名寫入 `X-CHANNEL-API-CODE`。

Bitget 產品快照必須沿用發現到的賬戶模式：Classic 使用 v2 Spot/Mix 端點，UTA 使用 `api/v3/account/assets` 與 `api/v3/position/current-position`；UTA 當前倉位和成交歷史的 `data.list` 按 arbitern `T5` 契約把交易所返回的 `null` 歸一爲空數組，表示當前窗口沒有倉位/成交而不是傳輸失敗，賬戶快照、Futures 執行初始化與 Spot/Futures 歷史補拉必須保持同一歸一化。私有流同樣按模式隔離：Classic 連接 `/v2/ws/private` 並訂閱 `channel`，UTA 連接 `/v3/ws/private` 並訂閱 `instType=UTA` 的 `account/order/fill/position` topic；UTA 事件按 `category` 和受管 instrument 過濾，手續費從交易所“正數收費、負數返傭”轉換爲統一現金流符號，歷史 `tradeScope` 與私有 fill 使用相同 Maker/Taker 映射，保證相同 native fill ID 可冪等補拉。Spot 餘額和 account 私有流屬於產品級賬戶事實，即使尚無受管幣對也必須啓動；只有 instrument-scoped 的 Spot 倉位、訂單和成交等待監控範圍。產品 Adapter 在首次快照時緩存模式，週期對賬不會每 30 秒重複執行模式探測。Kraken Futures 簽名把 query、nonce 與不含 `/derivatives` 前綴的 endpoint path 一起摘要，Spot 與 Futures Key/Secret 不得混用。

Bitget 賬戶快照、保存前診斷、執行歷史和 Spot/Futures 訂單共用 `shared::private` 的私有 REST 協議邊界：10 秒客戶端超時、毫秒時間戳、HMAC-SHA256 Base64、`ACCESS-*` 認證頭、query/body 原文、JSON 信封和 `code=00000` 分類只在該邊界維護。Classic/UTA 路由、產品字段和訂單狀態歸一化仍由所屬模塊負責；調用方按賬戶、普通執行、提交或恢復上下文映射錯誤，Spot 提交與恢復的網絡或 JSON 不確定性繼續保留爲 `Indeterminate`。私有 WebSocket 登錄使用不同 canonical payload，繼續在賬戶流模塊獨立簽名。

Bybit linear 賬戶初始快照按結算幣種批量讀取：分別調用一次 `v5/position/list?category=linear&settleCoin=USDT` 與 `settleCoin=USDC`，再把返回行映射到受管 instrument；不得按每個幣對發送一條倉位請求。當前不請求 `category=inverse`。Spot/Cross Margin 產品餘額直接聲明自身 `covered_balance_markets`，無需依賴公共幣對元數據；position 的 full-set 清零範圍仍只來自 catalog-backed `covered_positions`。

Bybit 私有流的訂單、成交和線性倉位使用分類主題：Spot 使用 `order.spot`/`execution.spot`，Linear 使用 `position.linear`/`order.linear`/`execution.linear`；解析層還校驗消息 `category`，不能用相同 symbol 代替產品隔離。Spot 在零受管 instrument 時仍允許連接 `wallet` 以同步統一賬戶餘額；後續受管範圍變化由應用層重建產品 Supervisor，Adapter 不緩存或猜測新增 symbol。

Bybit `/v5/execution/list` 歷史成交必須與私有 `execution.*` 使用相同的 `isMaker → LiquidityRole` 映射。Episode 終局重建會用原生 `execId` 與實時事實去重；歷史端不得把明確 maker/taker 降級爲 `Unknown`，否則同一成交會被不可變賬本判爲 payload 衝突。

Bybit 賬戶快照、保存前診斷、執行歷史以及 Spot/Cross Margin/Linear Futures 訂單共用同一個私有 V5 REST 協議邊界：10 秒客戶端超時、毫秒時間戳、5 秒 receive window、HMAC-SHA256、`X-BAPI-*` 認證頭、JSON 信封和 `retCode` 分類只能在 `shared::private` 維護。各產品模塊只保留 path/query/body、產品字段解析及其自身錯誤語義；提交與恢復的網絡或 JSON 不確定性仍必須映射爲 `Indeterminate`，不得在共享化時降級成可盲重試的普通失敗。

Bybit Market 下單沿用統一數量的基礎幣語義：Spot 請求發送 `orderType=Market`、`marketUnit=baseCoin` 和 `qty`，省略 `price` 與 `timeInForce`，且不發送 `isLeverage`；Linear Futures 同樣發送 `orderType=Market` 並省略 Limit 專用字段，保留原有 `positionIdx`、`reduceOnly` 和合約數量。Spot/Cross Margin 的 Cross Margin 產品不在本次 Market 裝配範圍內，原有 Limit wire 保持不變。字段依據 [Bybit Place Order](https://bybit-exchange.github.io/docs/v5/order/create-order)。

OKX Market 請求由 Spot/Swap 產品共享編碼：發送 `ordType=market` 並省略 `px`；Spot 現金買單以基礎幣數量發送並增加 `tgtCcy=base_ccy`，保持 `tdMode=cash`，不啓用借幣；Swap 仍先按 `ctVal` 把基礎幣數量轉換爲合約張數，並保留 `posSide`。Cross Margin 不新增 Market wire。字段依據 [OKX Trade API](https://www.okx.com/docs-v5/en/#rest-api-trade-place-order)。

Gate 標準產品與 CrossEx 的賬戶快照、保存前診斷、執行歷史和訂單共用 `shared::private` 的私有 REST 認證傳輸：10 秒客戶端、秒級時間、SHA-512 body hash、HMAC-SHA512、`KEY/Timestamp/SIGN`、query/body 原文和可選 `X-Gate-Size-Decimal` 只在該邊界組裝。Gate 各產品返回 schema 不同，因此成功字段、拒絕 label/message、prepare/place/recovery 語義仍由所屬產品模塊解析；私有 WebSocket 的登錄/訂閱簽名屬於另一協議，不復用 REST canonical payload。

Gate CrossEx Spot 的賬戶鏡像資產使用 `<EXCHANGE>:<ASSET>` 命名空間，而 CrossEx `InstrumentMetadata` 繼續保留 plain `base_asset`/`quote_asset`。訂單準備端的純同步資產映射只接受形如 `<EXCHANGE>_SPOT_<BASE>_<QUOTE>` 的有效 instrument，且 `asset` 必須是該 instrument 的 base 或 quote；例如 `BINANCE_SPOT_BTC_USDT` 的 `USDT` 映射爲 `BINANCE:USDT`，同名 `OKX` 資產映射爲 `OKX:USDT`。非法 instrument、FUTURE 業務或不匹配資產返回 `None`，不訪問網絡、不讀取餘額、不猜測原始幣種，也不跨交易所回退；默認端口映射保持 plain asset 身份。

新增的 REST/Info 行情入口統一記錄在 [多 Venue 公共行情輪詢契約](./public-market-pollers.md)；原有 OKX Swap 與 Binance Spot/Cross Margin/USDⓈ-M 的細分契約繼續由本頁後續章節記錄。

每腿手動槓桿的交易所字段、數值單位、只讀刷新和 setter 語義統一記錄在[訂單執行契約](../order-execution.md#手動槓桿準備與只讀範圍)。`LeverageLimits` 是無時間序列含義的配置規則：按請求刷新並由每個產品實例緩存，不進入 MarketFrame、MarketStore 或 Tick 驅動策略計算。

## 下單 Broker 歸因碼

碼值分別維護在各交易所 Adapter 的 `src/shared/broker.rs`，各執行 Adapter 只引用自身文件，不在別處重複碼值。

| Venue | 承載位置 | 說明 |
|---|---|---|
| Binance 現貨 / U 本位合約 | 原生 `newClientOrderId` 前綴 `x-<broker id>` | 本地 `ClientOrderId` 不變；下單與按 `origClientOrderId` 查單時加前綴，私有流 `c` 與掛單 `clientOrderId` 讀回時剝離。Binance Stock 不加前綴 |
| Bitget | 私有 REST 頭 `X-CHANNEL-API-CODE` | |

OKX、Bybit、Gate（含 CrossEx）目前不攜帶歸因碼。返傭歸因是否生效需在交易所後臺確認，代碼側未實網驗證。

## 兩類內部數據路徑

每個 Adapter 都先在自己的協議邊界完成歸一化，再把實時幀發佈到專屬隊列、把低頻參考快照直接寫入共享 MarketStore：

| 支線 | 類型 | 用途 | Store 鍵 |
|---|---|---|---|
| 實時行情 | `MarketFrame[192B]` | BBO、最新價、標記價、OI、費率等最新狀態；一幀最多四個相關值 | `PairId → TickType 固定槽` |
| 參考數據 | `ReferenceData` | 交易對元數據、最多 100 根閉合 K 線、最多 20 條歷史費率 | instrument / `(pair, interval)` / `(pair, rate_type)` |

實時幀使用 `PairId(u64)`，它是 `<venue>:<market_type>:<instrument>` 三段文本的穩定 FNV-1a 標識；配置啓動校驗拒絕不同市場的 ID 碰撞。`MarketFrame` 以 64 字節對齊，固定爲 192 字節，包含 schema version、可選交易所 sequence、Unix `time_ns`、`timeliness_ns` 和最多四個 `TickValue`。每個值以 `TickType + i128 mantissa + u8 scale` 保存精確十進制定點數，熱路徑內沒有字符串、`Vec`、JSON 或逐消息堆分配。

所有交易所及產品的 REST/WS 實時行情均以本機到達時間作爲採集新鮮度依據。Adapter 有源時間時保存 `time_ns = source_time`、`timeliness_ns = received_at_ns - source_time`，無源時間時保存 `time_ns = received_at_ns`、`timeliness_ns = 0`；共享 Store 由兩者之和還原到達時間。源時間、行情序號及資金結算時點、K 線時間仍保留各自事實含義，不代替實時行情的接收時間。

BBO 只來自公共 WS，REST 不寫盤口字段，也不預熱或兜底；WS 斷流後繼續執行原有 2 秒 TTL。BBO 的 `bid-price`、`bid-size`、`ask-price`、`ask-size` 在同一個幀中投遞，並在 TickStore 的同一次寫鎖中使用同一個 `frame_version` 更新，避免只看到半邊盤口。其他 REST 響應也儘可能把同一上游快照中的相關數值放進同一幀。完整字節佈局和演進邊界見 [定長實時行情幀](../market-frame.md)。幀是當前進程的 Rust 內存 ABI，不允許把結構體原始內存直接持久化或跨機器傳輸；需要落盤/跨進程時應另行定義帶字節序和兼容規則的編碼。

實時幀進入每個 Adapter 獨佔、容量 8192 的有界 `mpsc<MarketFrame>`：同級 WS/REST Producer 是多生產者，唯一 Consumer 取得 Receiver。隊列滿時生產者背壓等待，不覆蓋舊幀；關閉時 Consumer 拒絕新幀並排空已提交幀。所有實時 Consumer 調用同一個 MarketIngestor；它先寫 TickStore，再向該 PairId 的 Watch 發佈最新版本。低頻 `ReferenceData` 有變長曆史數組，由 REST Producer 經 `MarketStoreWriter` 直接寫入同一個 MarketStore；它不進入實時定長隊列，WS Producer 不寫 MarketStore。MarketStore 在寫入邊界統一倒序並執行 100/20 上限，細節見 [共享 Store 數據契約](../store-contracts.md)。後續每生產者 SPSC 計劃見 [實時行情隊列演進計劃](../realtime-queue-plan.md)。

## 選品用 24h 統計（2026-10-18）

添加價差彈窗的 24h 成交量、成交額與平臺持倉由 `PairCatalogPort::fetch_market_stats` 按目錄 scope 讀取，輸出 `MarketStats`（數量按標的幣、金額按計價幣）。各 Venue 複用自身 REST ticker 解析器把行算成 `BaseVolume`/`QuoteVolume`/`BaseOpenInterest`/`QuoteOpenInterest`，再由 `MarketStats::from_frames` 取值，單位公式與實時行情同源；只給出一側時按最新價補出金額。應用層 `MarketStatsService` 按 instrument 緩存 60 秒、同一 scope 串行讀取、單次 10 秒超時，失敗時只返回已有緩存。它只用於展示，不寫 TickStore/MarketStore，也不進入任何下單或風控路徑。

| Venue | Spot | 合約 | 持倉 |
|---|---|---|---|
| Binance | `/api/v3/ticker/24hr?symbols=`（只查請求品種，每批 100） | `/fapi/v1/ticker/24hr` 全量 | `/fapi/v1/openInterest` 只對請求品種逐個查詢，併發 8，按 24h `lastPrice` 估值 |
| OKX | `/market/tickers?instType=SPOT` | `/market/tickers?instType=SWAP`（成交額按 `volCcy24h × last` 估算） | `/public/open-interest?instType=SWAP` 批量 |
| Bybit | `/v5/market/tickers?category=spot` | `category=linear` | 同一 ticker 的 `openInterest`/`openInterestValue` |
| Bitget | `/api/v2/spot/market/tickers` | `/api/v3/market/tickers?category=USDT-FUTURES` | ticker `openInterest × markPrice` |
| Gate | `/spot/tickers` | `/futures/usdt/tickers` + `/futures/usdt/contracts` | `total_size × quanto_multiplier`，按標記價估值 |
| Kraken | 複用行情源別名緩存，`/0/public/Ticker?pair=` 只查請求品種 | `/derivatives/api/v3/tickers` 全量 | ticker `openInterest × markPrice` |
| Hyperliquid | `spotMetaAndAssetCtxs` | 按 DEX 的 `metaAndAssetCtxs` | `openInterest × markPx` |
| Aster | `/api/v3/ticker/24hr` | `/fapi/v3/ticker/24hr` | `/fapi/v3/openInterest` 只對請求品種逐個查詢；**端點路徑與字段未實網驗證** |
| Gate CrossEx、Binance/Gate Stock | 不提供 | 不提供 | 不提供（顯示 “—”） |

開發機無法訪問交易所公網，以上批量端點只用倉庫內既有樣例結構做了單測，未在本地實網驗證。

## 統一交易對元數據

`InstrumentMetadata` 的完整目標契約是由各 Adapter 的按需 instruments/exchangeInfo 參考路徑解析，並在發佈前按當前訂閱集合過濾。字段包括：原生 instrument、base/quote/settle asset、`instrument_kind`（Spot/Margin/Perpetual/Delivery）、合約乘數及其計價資產、價格與數量步長、最小數量、最大市價數量、最小名義價值、狀態、風險上限來源，以及 `time`、`timeliness`、`source`。外層 `kind=instrument` 表示 ReferenceData 變體，兩者不會使用同名 JSON 字段。

15 條共享公共輪詢管線也已強制實現遠程 catalog 獲取，不再保留本地 `basic_metadata` 佔位回退。各 Source 從官方 instruments/symbols 接口精確匹配原生 instrument，拒絕不存在的產品，並解析可用的 tick/lot/min/max/notional、合約乘數、資產和狀態。端點沒有提供的規則仍保持 `None`，不得推斷爲零或無限制；逐 Venue 來源見 [多 Venue 公共行情輪詢契約](./public-market-pollers.md#官方元數據-catalog)。

### 規範化交易狀態（2026-10-14）

`status` 保留交易所原始狀態字符串，`trading_status` 是各 Adapter 映射出的統一值：`trading` 或 `halted`（下架、結算、暫停等不再接受交易）。停牌、結算或退市產品不再報錯，而是照常發佈帶 `halted` 的元數據，讓下單攔截、卡片和通知都能說明原因。

| Venue / 產品 | `trading` 條件 | 其餘狀態示例（`halted`） |
|---|---|---|
| Binance Spot/Cross Margin/USDⓈ-M、Aster | `status=TRADING` | SETTLING、PENDING_TRADING、BREAK、CLOSE |
| OKX Swap/Spot/Cross Margin | `state=live` | suspend、preopen、test |
| Bybit | `status=Trading` | PreLaunch、Delivering、Closed |
| Bitget | `status=online` | maintain、limit_open、offline |
| Gate Futures | `status=trading` 且非 `in_delisting` | in_delisting、delisting |
| Gate Spot | tradable、buyable、sellable | untradable |
| Gate CrossEx | `state=live` 且 `delist_time=0` | delisting |
| Kraken Spot / Futures | online、reduce_only / `tradeable=true` | cancel_only、post_only、limit_only、delisted / untradeable |
| Hyperliquid Futures | `isDelisted` 非 true | delisted |
| Hyperliquid Spot、Binance Stock | 始終 `trading`（Spot 無下架標記；Stock 的 OFFMARKET 是休市） | — |

Gate Stock 的 `closed` 是休市還是退市尚未覈實，仍按原邏輯拒絕發佈元數據（待確認）。

共享輪詢器、Binance Spot/USDⓈ-M 與 OKX Swap 專用輪詢器把元數據目錄改爲每 30 分鐘刷新，並用共享 `HaltedInstruments` 記錄 `halted` 品種：跳過其 ticker、OI、資金費、K 線等逐品種請求（Binance Spot 從批量請求中剔除），只在進入或恢復交易時各記一條日誌。完全從交易所目錄消失的產品仍按“不存在”報錯，不在此範圍內。

## OKX Spot 與 Cross Margin 公共行情

OKX Spot 與 Cross Margin 都讀取 `GET /api/v5/market/ticker?instId=...`，每秒產生 last 及 base/quote 24h volume，不映射 REST bid/ask，並訂閱官方 [`bbo-tbt`](https://www.okx.com/docs-v5/en/#order-book-trading-market-data-ws-bbo-tbt-channel) 公共 WS 取得低延遲 BBO；訂閱變化時通過 `GET /api/v5/public/instruments?instType=SPOT&instId=...` 校驗產品並解析 tick/lot/min/max 規則。OKX 沒有單獨的 Cross Margin 公共盤口，因此兩條產品線的上游價格可能相同，但 Adapter 實例、`MarketType`、`PairId`、subscription watch、Frame Queue、Consumer 與 MarketStore 元數據身份均獨立。當前公共 Adapter 不讀取 OKX 借貸利率、可借額度或賬戶負債。

公共行情只服務 desired/watchlist：訂閱變化時讀取交易所 metadata 端點，並在 Adapter 邊界按當前訂閱集合過濾後寫入 MarketStore；失敗退避重試。完整 BBO 僅由各產品無需認證的公共 WS 提供，REST 不再採集盤口；volume/OI/funding 元數據與歷史參考數據通常爲 30 秒，所有請求都限制在明確訂閱的 instrument。共享 REST 輪詢按最多 16 個 instrument 併發，各 instrument/端點或原生批次獨立計時、發佈、退避，不再等待全輪完成；WS BBO、REST 輔助和參考數據獨立運行。接收時間在各響應 body 讀完後記錄，訂閱變化和退出可取消請求。賬戶與 Episode 不擁有公共行情，也不存在全目錄行情慢車道；完整 PairCatalog 仍每 5 分鐘獨立刷新，但不產生 Tick。

## 公共 BBO WebSocket 路由

十條公共路由均由 WS 獨佔 BBO 輸出，並把雙邊價格和數量作爲同一原子 `MarketFrame`；REST 僅提供非 BBO 輔助字段，不作盤口回退或 TTL 覆蓋。頻道、快照/時間字段和單位如下；上游標稱推送頻率不是所有頻道的毫秒級保證。

| 產品 | 公共 WS | BBO 映射與時間/單位 | REST 輔助或特殊邊界 |
|---|---|---|---|
| OKX Spot / Cross Margin | [`bbo-tbt`](https://www.okx.com/docs-v5/en/#order-book-trading-market-data-ws-bbo-tbt-channel)，`wss://ws.okx.com:8443/ws/v5/public` | `bids[0]`/`asks[0]`，`ts` 毫秒、`seqId`；Cross Margin 保持獨立身份 | `market/ticker` 每秒及 Spot metadata；Cross Margin 不讀取借貸字段 |
| Bybit Futures linear | [`orderbook.1.<symbol>`](https://bybit-exchange.github.io/docs/v5/websocket/public/orderbook)，`wss://stream.bybit.com/v5/public/linear` | `data.b[0]`/`data.a[0]` snapshot，`cts` 優先於 `ts`，毫秒；`data.u` sequence | `market/tickers?category=linear`；Level 1 不接受 delta |
| Bybit Spot | 同 `orderbook.1.<symbol>`，`wss://stream.bybit.com/v5/public/spot` | 同上，`data.b[0]`/`data.a[0]` snapshot、`cts`/`ts` 毫秒、`data.u` | `market/tickers?category=spot` |
| Bitget Futures / Spot | [`books1`](https://www.bitget.com/docs/uta/websocket/public/Order-Book-Channel)，`wss://ws.bitget.com/v3/ws/public` | `data[0].b[0]`/`data[0].a[0]` snapshot，`data[0].ts` 毫秒，可選 `data[0].seq` | UTA/Spot tickers 與 funding REST 按原節拍 |
| Gate Futures | [`futures.book_ticker`](https://www.gate.com/docs/developers/futures/ws/en/)，`wss://fx-ws.gateio.ws/v4/ws/usdt` | `b/B/a/A`、`t` 毫秒、`u`；B/A 合約張數乘 `quanto_multiplier` 轉 base | `tickers`/`contracts` 保留；只訂閱 USDT settlement |
| Gate Spot | [`spot.book_ticker`](https://www.gate.com/docs/developers/apiv4/ws/en/)，`wss://api.gateio.ws/ws/v4/` | `b/B/a/A`、`t` 毫秒、`u` | `tickers`/`order_book?limit=1` 保留 |
| Kraken Spot | [`ticker` v2](https://docs.kraken.com/exchange/api-reference/spot-websocket-v2/ticker)，`event_trigger=bbo` | WS v2 symbol 使用 AssetPairs `wsname` 歸一化（XBT/USD→BTC/USD、XDG/USD→DOGE/USD）；`bid`/`bid_qty`/`ask`/`ask_qty`；RFC3339 轉 Unix 納秒；JSON 先 `arbitrary_precision` 再 Decimal | 內部 instrument/PairId 保留 XBTUSD/XDGUSD；tokenized 後綴 x/X 大小寫不改 |
| Kraken Futures | [`ticker` v1](https://docs.kraken.com/exchange/api-reference/futures-websocket/ticker)，`wss://futures.kraken.com/ws/v1` | 完整 ticker `bid`/`bid_size`/`ask`/`ask_size`；`time` 毫秒；PF_ size 按 REST 邊界爲 base | REST tickers 保留；公共更新約每 1 秒節流 |

上述 WS 與 REST 共讀同一個 watch、共用容量 8192 的有界隊列，`arrival` 覆蓋順序維持現狀。共享 `adapter_polling::public_ws` 的連接/發送/訂閱準備均可取消，訂閱準備上限 10 秒，心跳 10 秒、空閒 45 秒、重連退避 1–30 秒；僅首個有效 frame 入隊後報告 `Subscribed`，重連採用最新 desired。實現不承諾所有頻道固定毫秒推送或永不過期。

另有 9 個物理 `PairCatalogPort` 專門服務控制面幣對發現：Binance、OKX、Bybit、Bitget、Gate、Gate CrossEx、Hyperliquid、Aster、Kraken 各自解析公開產品集合，輸出 `PairCatalogEntry` 的原生 instrument、name、base、quote 與 MarketType。Gate CrossEx 只在公共協議層保持獨立來源，賬戶層歸屬 Gate。每個 Port 聲明可獨立提交的子市場範圍，共 19 個；應用以 750ms 錯峯並把全局併發限制爲 2，標準 GET 範圍先刷且超時 60 秒，響應體最大的 Binance 範圍排在最後且超時 180 秒；Hyperliquid Info 沿用共享 15 秒邊界，其 `perpDexs` 與 `allPerpMetas` 必須按官方原始數組下標完整對齊，錯位時整範圍失敗並保留舊緩存，`xyz:` 等 HIP-3 股票永續以內部 `MarketType::Futures`、用戶可見“永續合約”進入目錄。Hyperliquid 目錄只輸出當前可交易定義：永續 `count` 是原生與 HIP-3 active 數之和，`isDelisted=true` 只計入日誌的歷史下線數量；現貨 token 定義數與幣對數分別統計。Gate 標準和 Binance 目錄使用 HTTP/1.1 獨立連接，Binance Spot 只請求 Trading 產品，USDⓈ-M 接收所有 `*PERPETUAL` 合約類型以覆蓋 `TRADIFI_PERPETUAL`；Gate Stock 不按當前盤前/盤中/盤後狀態刪減目錄；Aster Spot 不以下單 filter 完整性作爲目錄成員門禁。應用啓動先恢復 SQLite 上次成功緩存，首刷成功後每 5 分鐘刷新；每個範圍只 upsert 實際返回條目，本次缺失項不刪除、不停用且不參與交易判斷，失敗保留緩存並按 1–30 秒指數退避，日誌打印交易所、子市場和公開端點。`scripts/audit-pair-catalog.py` 獨立把官方支持集合與 SQLite 做只讀差分。Aster 的 Futures/Spot v3 `exchangeInfo` 是兩個獨立範圍，並由兩條 `depth20@100ms` 公共 WS 與每秒 `bookTicker` REST 管線爲明確訂閱提供 BBO。目錄條目只供搜索和規則發現，不會自動成爲 MarketFrame owner。

`RiskLimitSource::ExchangeFiltersFallback` 表示使用公開 instruments/exchangeInfo 的下單過濾器作爲可用的保守回退信息。它不是賬戶級強平階梯，也不能替代槓桿 bracket。

## 參考數據時間規則

獨立 `fetch_minute_candles` 查詢不經過此處的 Store 快照裁剪：按用戶時間範圍分頁讀取閉合成交 K 線，再直接交給控制 API，既不寫入 MarketStore，也不寫成 BBO 價差樣本。產品來源和限制見[按需分鐘歷史](./public-market-pollers.md#按需分鐘成交歷史)。

| 數據 | `time` | `timeliness` | 邊界規則 |
|---|---|---|---|
| InstrumentMetadata | 交易所 server time；端點缺失或返回 0 時用本機接收時間 | `received - time`，使用接收時間時爲 0 | 毫秒在 Adapter 邊界乘 `1_000_000` |
| KlineSeries | 最後一根已閉合 K 線的 close time | `received - time` | 當前未閉合 K 線被丟棄；快照最多 100 根 1m K 線 |
| HistoricalRateSeries | 最新一個歷史點的時間 | `received - time` | Store 按時間從新到舊排序；快照最多 20 點 |

## 文檔索引

- [賬戶與持倉風險：統一信封、MMR、強平距離和 ADL](account-risk.md)
- [OKX Swap](okx-swap.md)
- [Binance Spot](binance-spot.md)
- [Binance Cross Margin](binance-cross-margin.md)
- [Binance USDⓈ-M Futures](binance-usdm-futures.md)
- [Binance Equity Stock](binance-stock.md)
- [Gate](gate.md)
- [Bitget](bitget.md)
- [Aster](aster.md)

資金費跨源身份：Bybit transaction-log `tradeId` = private execution `execId`；Hyperliquid REST/WS 均採用完整 `coin-time`（毫秒）。Binance/OKX/Bitget/Gate/CrossEx 的賬戶 WS 不輸出無可對齊身份的資金費，交由各自 REST history 入賬；餘額和倉位更新保持獨立。詳見[賬戶契約](../account-convergence.md)。

## 註冊 Venue 與產品模塊

八所與 Gate CrossEx 均走靜態註冊表。新增交易所時實現 `VenueModule` 和各產品的 `ProductModule`，聲明憑據欄位及產品工廠能力，再把 Venue 模塊加入應用的 `venue_registry`。公開行情產品需要匹配的 `PIPELINES` 規格。對外可註冊的帳戶路由需要對應的私有帳戶及執行工廠，並繼續由 `SUPPORTED_ACCOUNT_ROUTES` 聲明。每個產品工廠建立自己的實例，應用持有運行期依賴和監督任務。Venue 工廠提供交易對目錄、帳戶發現和錢包權益，並映射交易所特定的發現錯誤。帳戶存儲依照工廠聲明的憑據欄位傳值，原有 HTTP 和持久化欄位格式保持穩定。

協議測試可用 `arb-adapter-testkit` 共享領域請求構造和協議斷言。脫敏載荷留在其所屬 Adapter。
