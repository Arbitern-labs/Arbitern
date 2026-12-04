# 外部服務與協議集成

## 行情與賬戶資料異常

所有實時行情管線共用寫入前校驗及 `market.data_anomaly` Core 事件。有效交易規格按交易所、產品及品種清除對應的停牌異常。事件帶有交易所、產品、可識別的品種、欄位、原因與處置。原因為 `missing`、`unparseable` 或 `implausible`，處置為 `dropped`、`halted` 或 `degraded`。同一異常每十分鐘最多發送一次，恢復事件帶 `cleared: true`。通知插件可按已授權品種接收事件。受權限保護的 `GET /api/v1/debug/stores` 在 `data_anomalies` 列出各交易所和產品的進程內計數。

下單回覆缺少可判定結果的欄位時，使用原訂單定位資訊確認結果。原單恢復讀取的類型化解析錯誤由賬戶後臺發佈為 `degraded`，並在異常後的有效後臺快照對賬後清除。可辨識的交易所拒單仍按照原有拒單分類。Binance Stock 使用訂單詳情端點按交易所訂單 ID 或原客戶端訂單 ID 查詢；撤單仍按交易所訂單 ID。

賬戶綁定與空幣對快照（2026-10-12）：用戶確認密鑰驗證失敗也保存憑據供排障，身份/模式/產品發現規則保留，失敗記錄不啓動同步或執行。OKX Spot/Cross Margin 與 Kraken Spot 的 REST 快照現在從產品上下文補全空受管幣對請求的餘額覆蓋範圍，避免被賬戶鏡像以“snapshot must declare position or balance coverage”拒絕；餘額和賬戶風險無需受管幣對，倉位仍按 instrument scope。同根因檢查覆蓋其餘 Venue 的現金產品 REST 快照與相關 WS：其他現金產品已有明確產品上下文，OKX/Kraken WS 也已有產品上下文；衍生品仍保持既有元數據前置條件。未進行各交易所真實賬戶全覆蓋驗收。

清理訂單身份與參數拒絕（2026-09-22，未部署）：正常／補倉／清理複用 18 位字母數字 ID。OKX Spot、Cross Margin、Swap/Futures 包裝共用 ID 校驗和響應分類；`clOrdId` 在發出前檢查 1–32 位 ASCII 字母數字，原生 `ordId` 恢復不受空客戶端 ID 影響。單單失敗信封 `code=1` 保留 `data[0].sCode/sMsg`，`51000` 參數拒絕歸一爲 `InvalidOrder`；`50004` 和未分類錯誤繼續保留原單。同類檢查同步修正 Bybit、Bitget 共享 REST 與 Kraken Spot 賬戶／訂單／歷史路徑的明確參數、認證錯誤分類，避免 HTTP 200 業務拒絕被誤當成臨時故障。依據與橫向 ID 檢查見[訂單執行契約](./order-execution.md#統一訂單語義)。

清理網絡重試（2026-09-22）：逐項檢查 20 個賬戶產品的初始化鏈路，現有初始化均爲查詢，不發單或修改模式。應用工廠不再把訂單初始化的網絡／HTTP 限流錯誤統統轉成參數錯誤；Bitget Spot/Futures 的賬戶模式查詢也保留網絡、拒絕和認證分類，避免臨時故障被誤判爲憑據錯誤。清理讀取在 Engine 統一退避，Adapter 不復制整套清理流程；HTTP 408／429／5xx、傳輸異常及 HTTP 成功信封內的業務拒絕有限重試，明確認證／參數錯誤仍失敗。Bybit 的 `10006` 即屬於業務限流，見[限流說明](https://bybit-exchange.github.io/docs/v5/rate-limit)。重試分類不在 Ports 中複製交易所業務碼，只有查詢可走此回退；提交失敗仍按原 ID 確認。具體等待及原單確認見[執行合同](./strategy-consumption.md#顯式開發清理2026-09-22)。

清理查詢修復（2026-09-22）：公開 Adapter 增加獨立規則查詢，所有清理產品複用規則源，不再要求 REST 成交價；Binance Stock 繼續由 WS 提供價格。Gate 期貨未完成普通訂單分頁上限爲 100，條件單 `GET /futures/usdt/price_orders` 上限爲 100；分頁參數不能混用，依據 [Gate Futures API](https://www.gate.com/docs/developers/apiv4/en/futures/)。

全賬戶清理協議（2026-09-22）：複用當前 20 個賬戶產品的認證與恢復客戶端，增加完整未完成訂單枚舉和衍生品非零倉位發現。Bybit Linear 必須按 USDT/USDC 指定 `settleCoin` 並遍歷 cursor，Spot 不加 symbol/orderFilter；依據 [Bybit 未完成訂單](https://bybit-exchange.github.io/docs/v5/order/open-order)和[倉位](https://bybit-exchange.github.io/docs/v5/position)。OKX Swap 賬戶 REST/WS 倉位、訂單與成交統一將原生張數乘 `ctVal` 轉爲基礎幣數量，缺規則時報錯；依據 [OKX 賬戶倉位](https://www.okx.com/docs-v5/en/#trading-account-rest-api-get-positions)。外部原生訂單 ID 優先於客戶端 ID；未支持的條件單一旦檢出即阻止重置，不把普通 open-orders 爲空誤認爲全賬戶沒有掛單。

OKX 私有 REST 時間戳（2026-09-21）：賬戶發現、賬戶同步、歷史查詢與各產品訂單路徑共用 `shared::auth::rest_timestamp`，簽名原文和 `OK-ACCESS-TIMESTAMP` 使用同一個 UTC 字符串，固定三位毫秒（如 `2026-09-21T10:00:00.123Z`）。不再直接使用可能輸出納秒精度的默認 RFC3339；`50112` 在控制面明確顯示爲時間戳格式錯誤。私有 WS 登錄仍按官方協議使用 Unix 秒，不能複用 REST 格式。此修改不改變產品權限、持倉模式或訂單確認語義。協議依據：[OKX REST 認證](https://www.okx.com/docs-v5/en/#overview-rest-authentication)。

合約執行模式（2026-09-15）：Binance、Aster、Bybit、Bitget、Gate/CrossEx、OKX 支持的合約產品要求雙向持倉；程序讀取並校驗，不自動切換。Hyperliquid/Kraken 保留單向，現貨不受影響。受管合約模式在產品初始化階段讀取；賬戶級失敗不發佈產品就緒或執行端口。Bybit 按具體 symbol 元數據區分 Delivery/Perpetual：交割使用原生單向 positionIdx=0，永續的單向模式只阻止自身下單，完整賬戶 REST/WS 同步及原單恢復繼續運行；請求或協議失敗仍中止初始化。Bitget Classic 按受管產品類別驗證，範圍變動重新初始化。模式讀取時機、下單字段和停用再啓用步驟以[訂單執行契約](./order-execution.md#雙向持倉要求2026-09-15)爲準。賬戶 REST/WS 繼續如實報告原生方向，歷史單向事實仍可查詢。


連接生命週期修正（2026-09-13）：公共獨立 WS 與八個 Venue 私有 WS 補齊分支內取消、有界控制寫入及靜默檢測；Aster 控制幀和 Bybit 訂閱拒絕處理同步修復。共享實現仍按產品獨立實例化。實際檢查範圍、聯網失敗與未驗證項見[連接檢查報告](./audits/2026-09-13-adapter-connections.md)。

賬戶風險（2026-09-11，PWA 工作區）：首批 Binance/Hyperliquid/Bybit/Bitget 在既有賬戶 REST/私有流補充風險信封；Bybit/Hyperliquid 公開維持保證金檔位走原 metadata 支線與 MarketStore。Hyperliquid 原私有連接改訂閱官方 `allDexsClearinghouseState`，保留 DEX 命名空間，REST 狀態複用且限併發，不按目錄幣對創建賬戶請求。字段、單位、批量 ADL、TTL 與未接入邊界見[賬戶與持倉風險契約](./adapters/account-risk.md)。無新交易權限、開倉命令或執行門控。

策略金額表單通過公共行情 Port 的 `fetch_rest_snapshot` 單次讀取 REST 最新成交價與規則，複用現有 Adapter 工廠但不啓動訂閱/管線，不讀寫實時 Store，也不觸發交易。該查詢與逐 Tick 下單的數據流隔離；來源和未支持的 REST 成交價產品見[一次性查詢契約](./adapters/public-market-pollers.md#表單一次性-rest-查詢)及[控制 API](./control-api.md#策略草稿的最小開倉預估)。

策略的每腿槓桿通過賬戶綁定執行產品只讀查詢交易所 min/max/step，未訂閱的幣對也可查詢；選擇只在開倉 prepare 應用，不改變雙腿名義金額和配對數量。各產品來源及不支持的保證金模式見[手動槓桿準備契約](./order-execution.md#手動槓桿準備與只讀範圍)。

## 當前狀態

停用詳情的一次性分鐘歷史使用 `MarketDataAdapter::fetch_minute_candles`：公開成交 OHLC 按指定時間窗口分頁並過濾未閉合分鐘，不創建 owner、運行實時 Producer 或寫價差庫。正常行情節拍、BBO TTL 和執行觸發不變；來源、時間轉換與上游保留範圍見[分鐘歷史契約](./adapters/public-market-pollers.md#按需分鐘成交歷史)。

當前接入 Binance、OKX、Bybit、Bitget、Gate、Gate CrossEx、Hyperliquid、Aster、Kraken 共 22 條受支持生產行情路由；它們對應 9 個物理公開協議源，但賬戶產品嚴格歸屬 arbitern 的 8 個邏輯 Venue。路由由 configured、watched 與 Core 行情租約 owner 按需啓動，默認 `markets.json` 激活 0 條實時管線；保存賬戶和 Episode 不擁有公共行情。9 個幣對目錄 Adapter 是爲控制檯選擇市場保留的獨立發現平面，目錄刷新不等於實時行情訂閱。目錄上次成功條目緩存在 SQLite，啓動恢復、每 5 分鐘刷新，成功只 upsert 返回項；單次缺失不刪除目錄項，也不觸發交易狀態變化。arbitern 的 20 個賬戶產品均已按精確 `(exchange account, MarketType)` 裝配 REST 快照、私有 WS/輪詢、prepare/place/query/cancel 與窮盡式 Fill/Funding history；當前所有 Venue 暫不接入 Coin-M/inverse。全部八個賬戶 Venue 的身份、模式和產品發現各自使用對應的端點與成功條件；驗證失敗也保存，不啓動運行時，不再疊加 API-key metadata、具體權限字符串或提現權限等額外硬門檻；可由同一響應無阻斷讀取的資金權限只作爲提示。schema v3 把交易所 UID 與用戶 alias 分欄保存。Gate 的 Futures/Spot/Stock/CrossEx Futures/CrossEx Spot 歸屬同一邏輯賬戶，Aster 用單一 EVM 私鑰派生 UID 並以 Futures balance 探測同時發現 Futures/Spot。`AccountRuntimeManager` 在產品首次快照成功後註冊同一憑據實例的執行/history Port，停止產品時註銷。實時及補拉的 Order/Fill/Funding 均冪等寫入 SQLite；EpisodeReconciler 按 10 秒等待、30 秒退避與小時資金費補拉完成 Closed 重建。資金劃轉仍未裝配。

訂單執行的恢復邊界（2026-09-22 對齊當前合同）：首次 submit 登記 identity-bound pending；已發送請求的 Transport、Protocol、Rejected、Indeterminate 均保留原單，只有確認未受理的 InvalidOrder、Authentication、UnsupportedMarket 才撤銷本地 Intent；InvalidOrder 包括本地校驗與官方文檔明確的參數拒絕，查詢參數錯誤不作爲原單終態。獨立補倉器至少間隔 4.8 秒查詢同一原單，不換 ID 重發；匹配身份的終態（含零成交）或完整成交 ACK 才結束原單，普通倉位幀不得清除未知單。正成交 delta 保留至權威倉位覆蓋。詳見[策略消費與執行合同](./strategy-consumption.md)。

八個交易所實現均採用功能優先目錄：`discovery/`、`market_data/`、`account/`、`execution/`、`diagnostics/` 和 `shared/`；功能目錄下再按產品劃分。產品 `mod.rs` 僅導出具名職責文件，功能內 `shared/` 只保存多產品複用的協議或會話機制；每個產品仍獨立創建並持有 Client、緩存、隊列、訂閱和關閉狀態。目錄重排不改變外部端點、字段映射、產品實例隔離或 crate 根公開 API。

## 能力矩陣

2026-09-06 已補齊的保護：賬戶 OneWay 淨方向不再僅取 abs 丟失；Gate 標準 Futures 的 query/cancel 按下單時同一 `quanto_multiplier` 把合約張數還原爲基礎幣，部分與終態成交量使用同一單位。公共行情的價格/輔助循環獨立等待，Aster 每個完成 symbol 即發佈。未新增協議端點或 TTL 放寬。

| 服務 | 市場/用途 | 領域頻道 | 外部頻道映射 | 認證 |
|---|---|---|---|---|
| OKX | 公共行情 | BestBidAsk | Spot/Cross Margin/Swap 公共 WS `bbo-tbt`；各自 REST ticker 仍保留 | 無 |
| OKX | 公共行情 | Trades | `trades` | 無 |
| OKX | Swap 實時 REST | LastPrice / MarkPrice / IndexPrice / PremiumIndex / BaseVolume / BaseOpenInterest / QuoteOpenInterest / FundingRateNext / FundingRateUpper / FundingRateLower / SettleTimeNext / SettleInterval；ticker 不提供滾動 24h QuoteVolume，顯式缺失 | `public/funding-rate` + `public/open-interest` + `public/mark-price` + `market/index-tickers` + `market/ticker` | 無 |
| OKX | Spot | LastPrice / AskPrice / BidPrice / BaseVolume / QuoteVolume；WS BBO 四字段 | `bbo-tbt` + `market/ticker`；`ts` 毫秒、`seqId` | 無 |
| OKX | Cross Margin 公共價格 | LastPrice / AskPrice / BidPrice / BaseVolume / QuoteVolume；WS BBO 四字段 | Spot API 家族 `bbo-tbt` + `market/ticker`；獨立 PairId、watch、隊列與 Consumer | 無 |
| Binance | Spot 公共行情 | BestBidAsk | `<symbol>@bookTicker` | 無 |
| Binance | Spot 已訂閱市場 REST | LastPrice / BaseVolume / QuoteVolume | `ticker/price` + `ticker/24hr` | 無 |
| Binance | Cross Margin 公共價格 | BestBidAsk | 獨立 Adapter 連接 Spot API 家族的 `<symbol>@bookTicker` | 無 |
| Binance | Cross Margin 已訂閱市場 REST | LastPrice / BaseVolume / QuoteVolume | Spot `ticker/price` + `ticker/24hr` | 無 |
| Binance | Cross Margin 下一小時借幣利率 | InterestBaseRateNext / InterestQuoteRateNext | Spot `exchangeInfo` + `sapi/v1/margin/next-hourly-interest-rate` | HMAC-SHA256 簽名 |
| Binance | USDⓈ-M Futures 公共行情 | BestBidAsk | `<symbol>@bookTicker` | 無 |
| Binance | USDⓈ-M Futures REST | LastPrice / MarkPrice / IndexPrice / PremiumIndex / BaseVolume / QuoteVolume / BaseOpenInterest / QuoteOpenInterest / FundingRateNext / SettleTimeNext | `ticker/price` + `premiumIndex` + `ticker/24hr` + `openInterest` | 無 |
| Binance | USDⓈ-M Futures 資費規則 REST | FundingRateUpper / FundingRateLower / SettleInterval | `fundingInfo` | 無 |
| Binance | Equity Stock quote | LastPrice / BidPrice / BidSize / AskPrice / AskSize | Equity WS `price` 只過濾並提交 desired symbol，另訂閱 `<symbol>@quote` | 無 |
| Binance | Equity Stock account | `EQ_` Funding Wallet Balance / signed Position / terminal Fill | `sapi/v1/equity/order/open-orders` 檢查可用性 + `sapi/v1/asset/get-funding-asset` 30 秒快照；active/order/trade history 每 3 秒輪詢，25 小時窗口、100 行分頁、2000 完成訂單去重；不復用 Futures ListenKey | HMAC-SHA256 |
| Binance | 保存前/顯式刷新賬戶發現 | 賬戶身份、Portfolio Margin 模式與 arbitern 產品能力；發現 USDⓈ-M/Spot/Stock | `/api/v3/account` + `sapi/v1/account/info`；Portfolio Margin 到此直接發現三產品，不請求 restrictions。Classic 再請求 `sapi/v1/account/apiRestrictions`：`enableFutures` 發現 USDⓈ-M、`enableSpotAndMarginTrading` 發現 Spot、Stock 始終發現 | HMAC-SHA256；不要求 arbitern schema 外的 `enableReading/enableWithdrawals`；`enableMargin` 只解析而不映射獨立產品 |
| OKX | 保存前賬戶發現 | uid、trade/withdraw 權限、賬戶等級、持倉模式；發現 Spot 及已知非簡單模式下的 Swap | `api/v5/account/config` | HMAC-SHA256 + Passphrase；要求 `trade`，`withdraw` 只記錄提示，`acctLv` 只接受 1/2/3/4；不讀取 `enableSpotBorrow`，產品快照由保存後的運行時執行 |
| Bybit | Futures / Spot | linear 全字段；Spot last/BBO/base/quote volume；WS BBO 四字段 | 公共 WS `orderbook.1.<symbol>`（linear/spot，各爲 snapshot）+ V5 `market/tickers`；`data.b/a/u`，`cts` 優先於 `ts`，毫秒；不請求 `inverse` | 無 |
| Bybit | 保存前賬戶發現 | userID、readOnly 與 ContractTrade/Derivatives/Spot 權限組；發現 linear Futures/Spot | V5 `user/query-api` | HMAC-SHA256；按 arbitern，`readOnly=0` 且 ContractTrade/Derivatives 任一數組非空即發現 Futures，Spot 數組非空即發現 Spot；不要求具體權限字符串，schema 外的可選 `Wallet.Withdraw` 只記錄提示，不發現 Cross Margin |
| Bitget | Futures / Spot | Futures 全字段；Spot last/BBO/base/quote volume；WS BBO 四字段 | UTA v3 公共 WS `books1`（每幀 snapshot）+ `market/tickers`/`current-fund-rate`；`data[0].b/a/ts/seq`，毫秒 | 無 |
| Bitget | 保存前賬戶發現 | Classic/UTA 模式、userId 和 產品權限；發現 Futures/Spot | `api/v3/account/settings` + Classic `api/v2/spot/account/info` 或 UTA `api/v3/account/info` | HMAC-SHA256 + Passphrase；Classic Futures 由 `coow`、Spot 由 `stow` 啓用，UTA 的 `uta_trade` 同時啓用 Futures/Spot；`cpow`、`permType`、`uta_mgt` 與 `wwow/withdraw` 只記錄診斷狀態，不阻斷產品發現 |
| Gate | Futures / Spot | Futures 全字段；Spot last/BBO/base/quote volume；WS BBO 四字段 | 公共 WS `futures.book_ticker` / `spot.book_ticker` + 原有 Futures `tickers`/contract、Spot `tickers`；`t` 毫秒、`u`，Futures B/A 張數乘 `quanto_multiplier` 轉 base | 無 |
| Gate | 保存前賬戶發現 | user_id、Classic/Unified 模式與 Futures/Spot/Stock/CrossEx 產品狀態 | `account/detail` + `unified/unified_mode` + 各產品賬戶端點；Key 未開 Account 權限（`account/detail` 403 `FORBIDDEN`）時改讀 `unified/accounts.user_id`，再退到 `futures/usdt/accounts.user`，是同一 UID | HMAC-SHA512；按 arbitern 只以各賬戶端點成功、Stock `user_exists=true`、CrossEx `account_mode=CROSS_EXCHANGE` 發現產品；Futures 賬戶返回 `USER_NOT_FOUND`（從未劃入資金、尚未激活）時仍發現 Futures，權益、餘額與可用保證金按 0、持倉爲空，劃入資金後自然生效；不調用 `account/main_keys`，不以寫權限、`unified` scope 或交易對白名單阻斷保存 |
| Gate | Stock | AskPrice / BidPrice / AskSize / BidSize | 所選 symbol 的公共 WS `stock.orderbooks`，外層 `time` 為毫秒；僅在已緩存正 `max_order_volume` 時建立/保留 size 與訂閱 | 上游不提供 size；兩側 size 是同一 max order volume 的容量假設，不是實測流動性；metadata 不可用時撤銷/不建立訂閱並 fail closed |
| Gate CrossEx | Futures / Spot | 公共 WS 原子四字段 BBO；可路由上游提供非 BBO 慢字段；Futures 僅缺資金費上下限 | 無認證實時 WS `ticker`、Futures `funding_rate` + 進程內上游行情路由 | CrossEx 公共行情無需認證；當前不調用簽名 ticker REST |
| Gate CrossEx | 賬戶協議子產品 | Futures/Spot 快照和私有事件 | `crossex/accounts` + 私有 WS | HMAC-SHA512；只作爲 Gate 邏輯賬戶中的兩個產品，不單獨保存賬戶 |
| Hyperliquid | 永續合約（內部 `Futures`）/ Spot | 永續全字段，包含原生市場與 `xyz:` 等 HIP-3 命名 DEX（資金費上下限採用官方每小時 ±4% 固定規則）；Spot BBO/base/quote volume（兩產品都不持續輸出 last，`recentTrades` 只用於一次性 REST 補價）；兩產品的 `l2Book` 頂層 `px/sz` 同幀輸出 BidPrice/BidSize/AskPrice/AskSize；交易規則中的價格步長按當前 mid/mark 同時滿足產品小數上限和五位有效數字限制 | Info `perpDexs` / `allPerpMetas` / `metaAndAssetCtxs` / `spotMetaAndAssetCtxs` + WS `l2Book` + `recentTrades` | `perpDexs` 與 `allPerpMetas` 必須保持原始數組下標一一對應，不能額外插入默認 DEX 槽位；Spot asset contexts 必須按 `coin` 關聯稀疏 universe，不能按數組位置關聯；目錄只輸出 `isDelisted != true` 的當前可交易定義，解析測試分別固定原生、HIP-3、歷史下線與命名 DEX 口徑 |
| Hyperliquid | 保存前賬戶發現 | 私鑰派生 signer、user/agent/missing 角色、agent 有效期、主/子賬戶歸屬及直接 signer 餘額；發現 Futures/Spot | Info `userRole` + `extraAgents` + Spot state + `perpDexs` 的全部 clearinghouse states | 按 arbitern 把 `missing` 作爲可能的普通直籤地址，並在未填寫賬戶地址時檢查 Spot 與全部默認/命名 Perp DEX；已填寫地址時跳過直籤餘額門禁。保留防呆：誤填當前 API Wallet signer 按留空解析 owner；其他非空地址仍要求是該 owner 的 sub-account |
| Aster | Futures / Spot 公共行情 | BidPrice / BidSize / AskPrice / AskSize + InstrumentMetadata；Futures 另有 FundingRateNext / SettleTimeNext | Futures/Spot v3 `exchangeInfo`；`wss://fstream.asterdex.com/stream` 與 `wss://sstream.asterdex.com/stream` 的 `<symbol>@depth20@100ms`；Futures `<symbol>@markPrice` | WS 組合流把四字段原子放入一個 MarketFrame，Spot 排除 TEST symbol，Futures 只接受 PERPETUAL |
| Aster | 保存前賬戶發現 | 私鑰派生 Ethereum 地址；Futures balance 成功後發現 Futures/Spot | Futures `fapi/v3/balance` | arbitern EIP-712：`AsterSignTransaction` / `1`、chain 1666、zero verifying contract、`Message(string msg)`；與 arbitern 一樣不讀取或門禁 `canTrade/canWithdraw` |
| Kraken | Futures / Spot | Futures 除資金費上下限和離散 next time 外的字段；Spot last/BBO/base/quote volume；WS BBO 四字段 | Spot v2 `ticker`（`event_trigger=bbo`）+ AssetPairs；Futures v1 `ticker` 完整記錄；Spot RFC3339 納秒、Futures `time` 毫秒，公共 Futures 更新約每 1 秒節流 | 無 |
| Kraken | 保存前賬戶發現 | Spot/Futures 兩組 Key 的實際賬戶訪問與 Futures `accountUid`；發現 Futures/Spot | Spot `0/private/Balance` + Futures `derivatives/api/v3/accounts?count=1` | 兩個 arbitern create 賬戶調用成功即可；不請求 API-key metadata，也不推斷權限名稱 |
| arbitern 全部 8 Venue | 創建響應與嚴格賬戶權益 | 按 Venue 錢包拓撲輸出 `name / markets / equity` | Binance PAPI/FAPI + Spot 估值；OKX totalEq；Bybit Unified totalEquity；Bitget Classic/UTA；Gate Unified/Futures/Spot/Stock/CrossEx；Hyperliquid Spot + 各 Perp DEX；Aster Futures + Spot 估值；Kraken Futures portfolioValue | 創建時逐錢包併發且每錢包獨立 5 秒超時，失敗爲 `null`；`account.equity` 要求已保存、未停用、運行時 Ready 且全部錢包成功 |
| Binance / OKX / Bybit / Bitget | 生產賬戶綁定執行 | `PrepareOrder` + `SubmitOrder` + `OrderState` | Binance Spot/USDⓈ-M/Stock；OKX v5 Swap/Spot；Bybit v5 linear/spot；Bitget Classic/UTA Futures/Spot | 私有簽名 REST/WS；Binance Spot 使用原生 `order.place`、Bybit Spot/Futures 使用各自獨立連接的原生 `order.create`，Binance Portfolio Margin 的 UM 下單收到數值 `-4131` 只按原 client ID 重試一次；精確賬戶產品註冊；submit Future 返回後由 AccountMirror pending 與 `OrderRecoveryPort` 處理事實恢復 |
| Gate / Gate CrossEx / Hyperliquid / Kraken / Aster | 生產賬戶綁定執行 | `PrepareOrder` + `SubmitOrder` + `OrderState` | Gate 5 產品；Hyperliquid Futures/Spot；Kraken Futures/Spot；Aster Futures/Spot | 私有簽名/私鑰；精確賬戶產品註冊；不按 Venue 共享憑據實例 |
| Binance / OKX / Bybit / Bitget | 賬戶快照生產已裝配 | catalog-scoped Position + product-scoped Balance | Binance Classic 按產品使用 SAPI/FAPI；Portfolio Margin 的 USDⓈ-M 用 PAPI `/papi/v1/um/positionRisk` 讀取倉位並用 `/papi/v1/um/positionSide/dual` 區分 One-way/Hedge Mode，統一賬戶 `accountEquity` 由獨立錢包權益查詢提供，Spot 仍獨立使用 Spot `/api/v3/account`；Stock 使用 Equity/Funding Wallet；OKX balance/positions；Bybit UTA wallet，linear position 按 USDT/USDC 兩次批量讀取；Bitget Spot/Mix | 保存後由各產品 Supervisor 執行初始快照並每 30 秒 reconcile；明確拒單/不確定結果會即時追加一次 reconcile；失敗保留賬戶、記錄產品狀態並退避重試 |
| Gate / Hyperliquid / Aster / Kraken | 賬戶快照生產已裝配 | catalog-scoped Balance + signed Position | Gate 標準/Stock/CrossEx；Hyperliquid clearinghouse；Aster Futures/Spot；Kraken Spot/Futures | 私有簽名或用戶地址 Info；REST full-set；常規產品 30 秒 reconcile，Hyperliquid 按 arbitern 關鍵賬戶狀態 5 秒 cadence；明確拒單/不確定結果即時追加一次；Gate 合約 multiplier 從 MarketStore catalog 注入；Hyperliquid 新增只發現產品，顯式啓用 Spot 後即使沒有受管幣對也聲明 Spot 餘額覆蓋 |
| Binance | 私有賬戶流生產已裝配 | Position / Balance / account risk / Order / Fill / Liquidation / ADL；資金費由 REST history | Spot `wss://ws-api.binance.com:443/ws-api/v3` 簽名 User Data Stream；普通 Margin executionReport + account；普通 USDⓈ-M ACCOUNT_UPDATE + ORDER_TRADE_UPDATE；Portfolio Margin Cross/UM 使用 PM 統一流並按產品過濾；Stock 使用 Funding Wallet REST 對賬及 3 秒訂單/成交輪詢 | Spot 按 arbitern 使用 `userDataStream.subscribe.signature`；Margin/Futures 使用 SAPI/FAPI ListenKey；統一賬戶使用 PAPI ListenKey + `/pm/ws/`；Stock 無 Futures ListenKey，啓動歷史只 seed、後續終態每單隻發佈一次 Fill |
| OKX / Bybit / Bitget | 私有賬戶流生產已裝配 | Position / Balance / Order / Fill / Liquidation / ADL；Bybit 另有 Funding，OKX/Bitget 由 REST history | OKX account/positions/orders/balance_and_position；Bybit wallet/position/order/execution；Bitget Classic v2 account/positions/orders 與 UTA v3 account/position/order/fill | 登錄簽名；Bitget 按保存的 Classic/UTA 模式選擇 WS 版本並按產品過濾 UTA category；斷線後重新認證訂閱 |
| Gate | 私有賬戶流/輪詢生產已裝配 | Position / Balance / account risk / Order / Fill / Liquidation / ADL；資金費由 REST history | Gate 標準 account/positions/orders/usertrades；CrossEx asset/position/order/usertrades；Stock 30 秒倉位對賬 + 3 秒 active/history terminal Fill 輪詢 | HMAC-SHA512；CrossEx 會話 login；Stock 不編造私有 WS，`time_done` 按秒解釋並使用 100 行/2000 完成訂單去重 |
| Hyperliquid | 私有賬戶流生產已裝配 | Position / Balance / Order / Fill / Funding / Liquidation / ADL | Futures `clearinghouseState` / Spot `spotState` / `orderUpdates` / `userFills` / `userFundings` | 按產品和賬戶地址訂閱；斷線後重訂閱；重連返回的 `isSnapshot=true` 成交/資金費歷史不重複投遞，由 REST history 對賬補齊 |
| Aster | 私有賬戶流生產已裝配 | Position / Balance / Order / Fill | Futures/Spot listenKey user data stream | arbitern EIP-712 REST；Futures/Spot listenKey 分離並每 30 分鐘續期 |
| Kraken | 私有賬戶流生產已裝配 | Position / Balance / Order / Fill / Liquidation / ADL | Spot balances/executions；Futures open_positions/open_orders/fills | Spot REST WebSockets token；Futures challenge；資金費到賬待 history 補拉 |
| arbitern 全部 8 Venue / 20 產品 | 訂單權威查詢/撤單 | `OrderRecoveryPort` 已生產裝配 | OrderState | 私有 REST；identity-bound pending 由獨立 `RepairCoordinator` 每 333ms 掃描，在 4.8 秒後每次 attempt 最多 query 一次；8 秒僅一條腿未知且原 submit Future 已返回、重新取得組合鎖後才限次重發一次；兩腿未知/到達上限停止自動重發並保留 pending/鎖，Binance Stock 保留 cancel/requery 回退 |
| arbitern 全部 8 Venue / 20 產品 | 成交/資金費歷史 | `ExecutionHistoryPort` 窮盡 venue 分頁並返回統一 Fill/Funding | Binance 3、Bybit 2、Bitget 2、Gate 5、OKX 2、Hyperliquid 2、Aster 2、Kraken 2 | 同一賬戶產品憑據；強平/ADL、fee asset/sign、contract multiplier 和時間窗按各產品規則歸一化；實時與歷史 fee 均爲收費負、返傭正 |
| 15 條共享公共輪詢管線 | 已訂閱市場元數據 | InstrumentMetadata | 各 Venue 官方 instruments/symbols catalog；精確匹配產品、校驗狀態、解析 tick/lot/min/max/notional/contract multiplier，失敗按 instrument 隔離並退避重試，不做週期性刷新 | CrossEx catalog 無認證 |
| 9 個物理公開協議源 / 19 個子市場範圍 | 全量幣對目錄與服務端搜索 | PairCatalogEntry(name/instrument/base/quote) | Binance Spot/Futures exchangeInfo + Equity，其中 USDⓈ-M 同時接收 `PERPETUAL` 與 `TRADIFI_PERPETUAL`；OKX instruments；Bybit instruments-info；Bitget instruments；Gate 標準/Stock/CrossEx，Stock 的 `pre_market` 等時段狀態不影響目錄成員資格；Hyperliquid `perpDexs` + `allPerpMetas` + annotations/spot meta（含當前可交易的原生與 HIP-3 定義，排除歷史下線定義）；Aster Futures/Spot v3 exchangeInfo，Spot 目錄不以下單 filter 完整性爲門禁；Kraken AssetPairs/instruments | 公開端點；750ms 錯峯、全局最多 2 個範圍併發；標準 GET 範圍先刷且超時 60 秒，Binance 大響應範圍最後刷新、強制 HTTP/1.1 且超時 180 秒，Spot 請求 `symbolStatus=TRADING`；Gate 標準目錄同樣強制 HTTP/1.1；Hyperliquid Info 使用共享 15 秒邊界，DEX/metadata 長度或命名 DEX 身份錯位時整範圍失敗並保留舊緩存；每範圍獨立提交併每 5 分鐘刷新，失敗只保留該範圍舊值並按 1–30 秒重試；`scripts/audit-pair-catalog.py` 可把官方支持集合與 SQLite 做只讀差分 |
| OKX / Binance | 已訂閱市場 K 線 | KlineSeries | Store 強制最近最多 100 根閉合 1m K 線、從新到舊；每 30 秒刷新 | 無 |
| OKX / Binance 線性合約 | 已訂閱市場歷史資金費率 | HistoricalRateSeries(Funding) | Store 強制最近最多 20 點、從新到舊；每 30 秒刷新 | 無 |
| Binance Cross Margin | 已訂閱市場歷史借貸費率 | HistoricalRateSeries(BaseBorrow/QuoteBorrow) | `interestRateHistory` 日利率除以 24；Store 每類最多 20 點、從新到舊 | HMAC-SHA256 簽名 |
| Binance | Options | 未接入 | 獨立產品行情接口 | — |
| Binance | 成交 | 未支持 | Adapter 會拒絕 | — |
| Lark | 閾值/測試通知 | 多行文本 | webhook `msg_type=text`，`content.text` 以換行連接 | webhook URL |
| Bark | 閾值/測試通知 | 標題 + 多行正文 | push URL JSON，使用 `title` 和 `body` | 設備 push URL |
| Telegram | 閾值/測試通知 | 多行純文字 | Bot API `sendMessage`，使用 `chat_id` 和 `text` | bot token + chat id |

## 公共 BBO 僅使用 WebSocket

公共 REST 使用既有 watch 下的獨立異步請求調度：輔助行情、歷史與規則各自運行；BBO 僅來自 WS；同檔的幣種/端點或原生批次也各自重試和計時，慢請求不形成整輪等待。Binance Spot 保留 20-symbol 批次，Hyperliquid 保留 DEX 分區，存在單位計算依賴的響應併發獲取後合併解析。併發上限、請求超時、有界隊列背壓和取消傳播保留，所有交易所 REST/WS 的行情新鮮度均按本機到達時間判斷，REST 接收時間取各響應 body 讀完的時刻；有源時間時保留有符號差值以還原到達時間，詳見 [Adapter 時間契約](./adapters/README.md)。不會以延長 TTL 或把舊響應標成剛收到來掩蓋慢請求。私有下單、訂單確認和對賬順序不受此改動影響。

新增十條公共 BBO 路由均無需賬戶認證，REST 只保留非 BBO ticker 與輔助數據節拍，並與 WS 共讀同一 desired watch、使用同一容量 8192 的有界隊列；`arrival` 覆蓋順序和 TTL 語義不變。協議字段、快照邊界和官方來源爲：

| 產品 | 公共頻道與官方文檔 | 時間、數量與身份邊界 |
|---|---|---|
| OKX Spot / Cross Margin | [`bbo-tbt`](https://www.okx.com/docs-v5/en/#order-book-trading-market-data-ws-bbo-tbt-channel)，同一 Spot 公共 WS URL | `bids[0]`/`asks[0]`、`ts` 毫秒、`seqId`；Cross Margin 獨立 PairId/watch/queue |
| Bybit Futures linear / Spot | [`orderbook.1.<symbol>`](https://bybit-exchange.github.io/docs/v5/websocket/public/orderbook)，分別連接 linear/spot URL | Level 1 只接受 snapshot；`data.b[0]`/`data.a[0]`、`data.u`，`cts` 優先於 `ts`，毫秒 |
| Bitget Futures / Spot | [`books1`](https://www.bitget.com/docs/uta/websocket/public/Order-Book-Channel)，`wss://ws.bitget.com/v3/ws/public` | 每幀按一檔 snapshot；`data[0].b[0]`/`data[0].a[0]`，`data[0].ts` 毫秒、可選 `data[0].seq` |
| Gate Futures / Spot | [`futures.book_ticker`](https://www.gate.com/docs/developers/futures/ws/en/) / [`spot.book_ticker`](https://www.gate.com/docs/developers/apiv4/ws/en/) | `b/B/a/A`、`t` 毫秒、`u`；Futures B/A 合約張數乘 `quanto_multiplier` 轉 base |
| Kraken Spot | [`ticker` v2](https://docs.kraken.com/exchange/api-reference/spot-websocket-v2/ticker)，`event_trigger=bbo` | WS v2 symbol 用 AssetPairs `wsname` 歸一化 XBT/USD→BTC/USD、XDG/USD→DOGE/USD；`bid`/`bid_qty`/`ask`/`ask_qty`；RFC3339 轉 Unix 納秒；JSON 先啓用 `arbitrary_precision` 再 Decimal；內部 instrument/PairId 仍 XBTUSD/XDGUSD，tokenized 後綴 x/X 大小寫保持 |
| Kraken Futures | [`ticker` v1](https://docs.kraken.com/exchange/api-reference/futures-websocket/ticker) | 完整 ticker `bid`/`bid_size`/`ask`/`ask_size`；`time` 毫秒，公共更新約每 1 秒節流，PF_ size 按 REST 邊界爲 base |

共享 `adapter_polling::public_ws` 會話的連接、發送、訂閱準備和等待均可取消；訂閱準備最長 10 秒，心跳 10 秒，空閒 45 秒，重連退避 1–30 秒。重連使用最新 desired，只有首個有效 frame 入隊後才報告 `Subscribed`。這些是實現邊界，不代表所有頻道固定毫秒推送或永不過期。

## 通知投遞

獨立 Threshold Monitor 每 5 秒讀取所有 Hedging，併爲每個帶 `param` 和 `notify` 的 Threshold 以 `#0 = notify` 評估 BooleanFormula。命中時生成 四行消息（閾值名、long 腿、short 腿、參數值）。逐 tick + 版本組合去重只用於 Hedging Strategist；通知保持 5 秒週期，不參與純監控毛價差、Strategy 目標或固定 5 tick IOC 計算。

閾值、價格及逐品種停復牌事件經 Core v1 發布。通知插件使用精確批准的 `host:port` 投遞 Lark、Bark、Telegram，本地保存回放進度與每渠道去重結果。設定及失敗語義見[通知設定](plugin-runtime.md#通知設定)。

用戶在 [市場配置](/configs/markets.json) 中獨立聲明每個需要採集的 Venue、market_type、原生 instrument 和頻道。`market_type` 是行情 API 路由，不是交易腿：`okx/swap`、`okx/spot`、`okx/cross_margin`、`binance/spot`、`binance/cross_margin` 和 `binance/usdm_futures` 分別路由到獨立 Adapter。Binance 和 OKX 的 Spot/Cross Margin 公共價格均使用各自 Spot API 家族，但每條產品線維護獨立市場身份、訂閱、實時 MPSC 與 Consumer；最終按不同 PairId 匯入共享 Store。

所有實時 WS/REST 結果歸一化爲 `MarketFrame[192B]` 後進入所屬活動 Adapter 容量 8192 的有界 MPSC；同一市場內同級 Producer 共享 Sender，只有一個 Consumer 取得 Receiver。每條活動路由由 Engine Consumer 消費，通過同步內存路由查找派生幀，再經同一個進程級 MarketIngestor 依序提交原生幀與派生幀。MarketIngestor 等待 TickStore 提交後才向 `watch<MarketUpdate>` 發佈 PairId 與最新版本。低頻 `ReferenceData` 由參考 Producer 通過 Ports 層 `MarketStoreWriter` 直接寫入同一個 MarketStore。MarketStore 對 K 線/歷史費率分別執行 100/20 上限和從新到舊排序。完整性邊界和後續 SPSC 計劃見 [實時行情隊列演進計劃](/docs/realtime-queue-plan.md)。

USDⓈ-M 表示以 USDT、USDC 等穩定幣作爲保證金和結算資產的 Binance 合約產品線。Coin-M/inverse 暫不在任何交易所的產品範圍內，OKX Swap 目錄也過濾 `ctType=inverse`。Cross Margin 沒有獨立的公共價格市場，BBO/latest/volume 仍來自各交易所 Spot API；當前只有 Binance 下一小時借幣利率進入已裝配的只讀簽名邊界，OKX 借貸利率尚未接入。餘額/倉位 REST 快照、私有 WS 和賬戶綁定訂單執行已進入賬戶運行時；實際可借額度、借入和歸還仍未接入。實時幀的 `PairId` 同時包含 venue、market_type 和 instrument 的穩定哈希，因此同名 symbol 不會跨市場覆蓋。

## 共享 subscription watch

每個 Adapter supervisor 收到 `SetDesiredSubscriptions { subscriptions }` 後，原子替換精確訂閱快照。WS session 從完整 Subscription 快照計算訂退訂差量；watchlist REST poller 從同一快照提取去重 instrument。該狀態不是獨立消息隊列，不保存歷史，也不出現在 Adapter 邊界之外。

desired 只表達“想要什麼”，不等於上游已經可用。共享公共輪詢管線只有在 catalog、行情 REST 或 WS 握手真實成功後才報告 `Connected`，並且只有某 instrument 的第一幀有效行情進入隊列後才報告該 instrument 的 `Subscribed`。多 symbol REST 按 instrument 隔離失敗，壞 symbol 不會撤銷同輪其他 symbol 已成功的幀。

`desired subscriptions` 是靜態配置與 watched scope 的並集。watched scope 每 1 秒由全部已保存 Hedging（含停用）和持久 PairDefinition/純監控兩腿完整替換；狀態切換不重複訂閱，共用 instrument 繼續去重。兩類 owner 都消失後，下一輪協調會退訂並停止管線。所有產品的 bid/ask 價格由公共 WS 提供，數量通常也由公共 WS 提供；Gate Stock 是用戶批准的受控例外：只有同一幀有效價格和現有 `/stock/symbols/detail` metadata 正 `max_order_volume` 已緩存時才建立/保留對應 WS 訂閱，size 由該容量值推導，metadata 不可用即撤銷/不建立訂閱並 fail closed。WS 與剩餘 REST 輔助任務共讀 watch 和有界隊列。啓動和重連等待 WS 完整首幀，稀疏或斷流時沿用 2 秒 TTL，不由 REST 續期；非 BBO 的 last/mark/index/premium/volume/OI/funding 等字段通常爲 30 秒。逐 instrument 的每秒檔最多 16 路有界併發，Binance Spot/Cross Margin 使用小批量多 symbol 請求；下一輪從本輪開始時間計算，HTTP 延遲不會逐輪累加到刷新週期。Gate CrossEx 使用無認證實時公共 WS，不另發籤名行情 REST。失敗按約 1、2、4、8、16、30 秒重試並加入不突破上限的隨機抖動，成功後恢復所屬檔位。PairCatalog 本身仍每 5 分鐘只刷新產品身份和規則目錄，不攜帶實時行情；19 個目錄子市場按 750ms 錯峯且全局併發爲 2，任一範圍失敗不會撤銷同 Venue 其他範圍的成功目錄。

| 數據 | 明確訂閱範圍 |
|---|---:|
| 完整 BBO 快照（bid/ask 價格與數量） | 僅公共 WS；Gate Stock 的 size 另須同一幀有效價格及現有 metadata 正 `max_order_volume`；無 REST 預熱或兜底 |
| last/mark/index/premium、funding 元數據、成交量、Open Interest | 通常 30 秒 |
| instrument 規則 | 訂閱變化時按 instrument 讀取 |
| symbol/instrument catalog | 獨立目錄每 5 分鐘刷新，不產生 Tick |

OKX、Bybit、Bitget、Gate 標準產品與 Kraken 的十條 BBO WS 路由，以及 Gate CrossEx Futures/Spot、Gate Stock 與 Binance Stock，複用 `adapter-polling` 的可插拔 WS 生命週期。CrossEx 連接 `wss://api.gateio.ws/ws/crossex/public` 的 `ticker` 並把 `bp/bs/ap/as` 原子映射成完整 BBO；Gate Stock 是用戶批准的例外，只在所選股票的正 `max_order_volume` metadata 已緩存時建立/保留 orderbook WS 訂閱，從同一幀有效價格生成兩側 size，metadata 不可用則撤銷/不建立訂閱且不形成可交易 BBO。該 size 不代表可用流動性；部分成交仍走正常 pending/repair。Binance Stock 使用 `price` 流時也只提交 desired symbol，並訂閱對應 `<symbol>@quote`。它們與各自 REST poller 共讀 watch、共享同一有界 MarketFrame Sender，並在斷線後按最新集合恢復訂閱。

## Spot 與 Cross Margin REST

Spot/Cross Margin 各自維護 subscription watch，兩者不共享訂閱狀態或 HTTP task。

- BBO 僅由 WS `bookTicker` 更新，啓動等待首幀，斷流超過原有 2 秒 TTL 後阻止新訂單；不再輪詢 REST 盤口。
- `GET /api/v3/ticker/price` 與 `GET /api/v3/ticker/24hr` 每 30 秒產生 last-price 和 base/quote volume；失敗按統一重試序列退避，成功後分別恢復所屬週期。
- Spot REST 沒有事件時間的響應使用本機接收納秒且 `timeliness=0`；24h ticker 使用 `closeTime` 轉換爲納秒。
- Cross Margin 在訂閱變化時從公開 `exchangeInfo` 獲取每個 symbol 的 base/quote asset，然後把資產去重並按最多 20 個一組，每 30 秒調用簽名的 `GET /sapi/v1/margin/next-hourly-interest-rate?isIsolated=FALSE` 並刷新歷史借貸費率。響應按 symbol 產生 `interest-base-rate-next` 與 `interest-quote-rate-next`。
- `BINANCE_MARGIN_API_KEY` 和 `BINANCE_MARGIN_SECRET_KEY` 必須同時由環境注入。未配置時 WS 與公開 REST 繼續運行，利率支線只上報一次明確 ProtocolError；日誌不輸出 key、secret、signature 或私有響應。
- 現有 TickType 沒有最大可借額度，所以未調用賬戶相關 `maxBorrowable`。借幣利率只描述成本，不能證明某資產此刻確實可借或可借多少。

## 合約 REST 輪詢

`BinanceUsdmFuturesMarketDataAdapter` 的 WS/REST 讀取同一個 subscription watch。同一合約即使以多個領域頻道出現，REST 也只輪詢一份；合約移出後不再輪詢。

- BBO 僅由 WS `bookTicker` 更新，啓動等待首幀，斷流超過原有 2 秒 TTL 後阻止新訂單；不再輪詢 REST 盤口。
- 輔助檔每 30 秒獲取 `ticker/price`、`premiumIndex`、`ticker/24hr`、`openInterest` 和 `fundingInfo`；爲換算 quote OI，同輪會複用 `premiumIndex`。`fundingInfo` 未返回某個 symbol 不代表相關值爲零。
- K 線與歷史資金費率每 30 秒刷新；instrument catalog 在 REST task 啓動時若當前 desired 非空會立即讀取，後續訂閱變化也會讀取，失敗則退避重試。這樣初始 desired 先於 REST task 到達時也不會丟失 metadata 刷新邊沿。REST task 與 WebSocket session 獨立，REST 失敗不會撤銷訂閱或停止 WS；OKX 與 Binance Spot/Cross Margin 採用相同的初始快照語義。

## 關鍵文件

- [OKX Swap 行情實現](/crates/adapters/okx/src/market_data/swap/market_data.rs)
- [OKX 協議映射](/crates/adapters/okx/src/market_data/swap/protocol.rs)
- [OKX REST 輪詢](/crates/adapters/okx/src/market_data/swap/reference.rs) / [OKX REST 實時協議映射](/crates/adapters/okx/src/market_data/swap/rest_protocol.rs)
- [Binance 共享會話引擎](/crates/adapters/binance/src/market_data/shared/session.rs) / [Spot 行情 Adapter](/crates/adapters/binance/src/market_data/spot/market_data.rs) / [Cross Margin 行情 Adapter](/crates/adapters/binance/src/market_data/cross_margin/market_data.rs) / [USDⓈ-M 行情 Adapter](/crates/adapters/binance/src/market_data/usdm_futures/market_data.rs)
- [Binance 公共 BBO 協議映射](/crates/adapters/binance/src/market_data/shared/book_ticker.rs)
- [Spot/Cross Margin 公開 REST](/crates/adapters/binance/src/market_data/shared/spot_market_rest.rs) / [協議映射](/crates/adapters/binance/src/market_data/shared/spot_rest_protocol.rs) / [Cross Margin 利率輪詢](/crates/adapters/binance/src/market_data/cross_margin/interest.rs) / [利率協議](/crates/adapters/binance/src/market_data/cross_margin/interest_protocol.rs)
- [USDⓈ-M REST 輪詢](/crates/adapters/binance/src/market_data/usdm_futures/rest.rs) / [USDⓈ-M 協議映射](/crates/adapters/binance/src/market_data/usdm_futures/rest_protocol.rs)
- [公共 Adapter 契約](/crates/ports/src/market_data.rs)
- [統一領域類型](/crates/domain/src/market.rs)
- [行情市場配置](/configs/markets.json) / [配置說明](/docs/configuration.md)
- [逐 Adapter 數據與計算文檔](/docs/adapters/README.md)

## 連接與恢復策略

兩種實現共同具備：

- Binance Spot/Cross Margin 使用 `wss://stream.binance.com:9443/ws`，USDⓈ-M 使用 `wss://fstream.binance.com/ws`。
- 5 秒連接超時。
- 從 500 毫秒開始、上限 30 秒的指數退避，並增加最多 25% 隨機抖動。
- 重連期間繼續接收最新訂閱集合和停止命令。
- 成功連接後遞增 `connection_epoch`，重新發送目標訂閱。
- WebSocket Ping 時回覆 Pong；遠端關閉或流結束進入重連。

OKX 在 15 秒未收到消息時發送應用層 `ping`，再等待 5 秒 `pong`；Binance 每 30 秒檢查一次，連續 10 分鐘無任何消息則判定連接空閒並重連。這些參數當前都是源碼常量。

## 協議歸一化

- 交易所文本價格先解析爲 Decimal，再編碼爲 MarketFrame 內的 `i128 mantissa + u8 scale`；非法數字返回協議錯誤，不產生行情。
- BBO 的 bid/ask 價格和數量分別映射爲 `BidPrice`、`BidSize`、`AskPrice`、`AskSize`，並放進同一個定長幀；OKX 單邊盤口只在幀內放存在的一側。
- OKX 成交 side 只接受 `buy` / `sell`，兩者都映射爲 `TickType::LastPrice`；成交方向不在當前統一接口中保留。
- Binance USDⓈ-M BBO 優先使用 transaction timestamp，其次 event timestamp；Spot `bookTicker` 不提供事件時間，使用本機接收時間並令 `timeliness=0`。
- Spot/Cross Margin/Futures REST 的毫秒時間在協議邊界轉爲納秒；無交易所時間的 Spot price 和 Margin rate 使用接收時間，`settle-time-next` 的 `value` 也是 Unix 納秒。
- `quote-open-interest` 由 `base-open-interest × mark-price` 派生；當輪 mark price 獲取失敗時只產生 base OI。
- Gate Futures ticker 的 `total_size` 直接乘 `quanto_multiplier` 得到 base OI，不除以 2。2026-08-17 兩次相隔約 27 分鐘、各 40 個高成交額 USDT 合約的聯網橫截面對比中，`total_size / contract_stats.open_interest` 中位數均接近 1，39/40 在 1 的 ±2% 內且沒有樣本接近 2。該驗證不是長期歷史回測，Gate 若改變口徑需要重新採樣。
- Gate Futures 合約目錄讀取 `quanto_multiplier`、`order_price_round` 與 `enable_decimal`：普通合約 `lotSize=quanto_multiplier`，十進制合約再乘 `0.1`；不要求當前公開響應已經移除的 `order_size_min` 或 `market_order_size_max`，對應最小/最大下單量保持未知，`minNotional` 爲 0。
- Hyperliquid Futures 按官方資產無關規則輸出每小時 funding upper/lower `+0.04/-0.04`；它們是協議常量，不是 `metaAndAssetCtxs` 的響應字段。
- `funding-rate-next` 目前映射 Binance `premiumIndex` 響應的 `lastFundingRate` 字段；下游必須按此源字段理解，不應將它當作本地預測值。
- Cross Margin 簽名響應的 `nextHourlyInterestRate` 按 exchangeInfo 的 base/quote 直接產生 `interest-base-rate-next` / `interest-quote-rate-next`。當前仍不產生 `premium-index`，也不把借幣額度僞裝成其他 TickType。
- 實時幀用 `PairId = hash(venue, market_type, instrument)` 隔離 Spot、Cross Margin 與 USDⓈ-M；可讀 `<venue>:<market_type>:<instrument>` 保留在配置和 ReferenceData。
- 交易所毫秒時間在 Adapter 協議邊界轉成 Unix 納秒；`MarketFrame.timeliness_ns` 爲本機接收納秒減去交易所納秒。
- 協議控制錯誤通過 AdapterStatus 上報，當前通常不會立即關閉會話。

## 常用命令

```bash
cargo test -p adapter-okx -p adapter-binance
cargo run -p arb-engine
```

第二個命令會訪問真實公共服務；驗證步驟見 [測試指南](/docs/testing.md)。

## 重要約定

- 修改任何 wire-format 前先覈對服務商當前官方協議，並用脫敏 fixture 固化預期；外部協議可能獨立於本倉庫發佈而變化。
- 交易所特有符號、頻道和錯誤碼只留在對應 Adapter；實時跨模塊只傳統一 Subscription、MarketFrame 和 AdapterStatus。
- 不把“請求已發送”當成“訂閱已確認”；狀態只在解析到服務端確認後更新。
- 端點、超時和頻道變更要同步本文檔、Adapter 測試和 [運維文檔](/docs/operations.md)。
- 已裝配的賬戶執行 Adapter 必須使用無提現權限、可輪換且按 Venue/環境隔離的交易密鑰；日誌不得輸出憑據、簽名或私有原始響應。
- `OrderAcknowledgement` 只表示交易所接受請求，不表示成交；請求已發出後的 `Transport`、`Protocol`、`Rejected`、`Indeterminate` 均保留 identity-bound pending。獨立 `RepairCoordinator` 每 333ms 掃描，在 4.8 秒後按 attempt 查詢原單；正常 submit Future 未返回時只查詢原單（Binance Stock 可按既有規則撤單後複查），返回後 8 秒僅一條腿未知才限次重發一次。兩腿未知或達到上限停止自動重發，遲到的匹配事實仍可解除 pending；完整邊界見[訂單執行契約](./order-execution.md)。
- 私有 WS Adapter 只運行一次認證會話；斷線、token 過期、登錄/訂閱失敗均返回 `AccountSupervisor`，由其按 1–30 秒退避重連。REST snapshot health 與 stream health 獨立，不能互相清除錯誤。
- 資金費只在原生事件或 arbitern 對應賬單歷史能唯一映射 instrument、asset 和穩定 payment id 時產生 `FundingPayment`，不從餘額差額猜測；Bybit REST 使用 `tradeId` 與 WS `execId` 對齊，Hyperliquid REST/WS 統一完整 `coin-time`。Binance、OKX、Bitget、Gate/CrossEx 的 WS 不生成資金費，避免使用與 REST 不同的合成 ID；這些產品及 Kraken 均由既有 history 補拉。

## 已知問題

- Binance 的 pending request 按 request id 跟蹤；OKX 當前不按 request id 關聯確認和 pending operation，錯誤定位能力不同。
- Futures 與 OKX REST 只有按訂閱數量的保守調度；Spot/Cross Margin 使用批量請求。全局仍沒有跨各 Adapter 的統一 weight 調度器、協議版本監測或完整性指標。
- 市場訂閱按 1 秒 last-known-good 語義熱重載；端點、超時和隊列容量不可配置。
- 訂閱拒絕通過現有 ProtocolError/AdapterStatus 上報，專用錯誤收集管道尚未實現。
- 未驗證不同網絡區域下的可達性、代理要求或服務商使用條款。

## 後續待辦

- 修復重複投遞並完善各 Adapter 的訂閱狀態機測試。
- 建立專用訂閱錯誤管道，統一收集交易所拒絕與協議錯誤。
- 提取公開、可校驗的連接配置；對生產端點覆蓋設置顯式白名單或安全邊界。
- 爲官方 instrument catalog 增加週期刷新與規則變更監控。
- 記錄並監控連接次數、重連原因、消息延遲、解析錯誤和消費者 lag。

## 待確認事項

- 計劃支持的市場類型、頻道、交易對和網絡區域。
- 服務商連接/訂閱頻率限制及項目需要遵守的具體閾值。
- 是否需要代理、測試網或備用端點；這些都沒有當前倉庫配置證據。
- 生產憑據/測試網矩陣、全局交易所限頻、完整風險政策與雙腿部分成交後的人工處置流程。

## 卡片執行與整點估算外部協議（2026-09-23）

Bybit Futures 已複用共享 WS RPC 的無狀態認證與 ACK 編解碼，下單使用 linear `order.create`，移除每單 REST pre-check；模式、槓桿、查詢/撤單和歷史仍使用相應 REST。Bybit Delivery 由公開 contractType 識別並貫穿 Engine 的單向能力，永續保留雙向模式許可。

整點估算資金費通過獨立 `fetch_funding_quote` 一次性公共查詢，複用現有產品工廠與 HTTP 超時。Binance 取 fundingRate 記錄的 markPrice；Bybit/OKX/Bitget/Aster 取各自指定時間偏移的 mark K 線開盤價；Gate 取 mark_ 合約 K 線首行 o；Hyperliquid 取 fundingHistory 與當前 markPx/oraclePx。七家解析均有本地零費率、缺失/非法價格和時間匹配迴歸；本輪未聯網調用這些端點。Kraken 只保留實際資金費賬單，不做整點估算。LIQ/ADL 繼續消費已有八傢俬有協議歸一化的 cause，不增加私有訂閱。

CrossEx 的估算查詢只在當前目錄路由能唯一反查原生訂閱時轉發至底層公共 Adapter，保留目標時間；無匹配返回缺失，不解析或猜測新的 CrossEx 歷史端點。
