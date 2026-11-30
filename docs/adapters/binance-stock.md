# Binance Equity Stock Adapter 契約

全賬戶清理通過獨立 `fetch_instrument_metadata` 複用 Equity exchange-info 與 tokenised-assets 規則查詢；不調用要求 REST LastPrice 的表單快照。空錢包無需規則和盤口，非空資產實際賣出仍等待有效 WS BBO。

Binance Stock 與 arbitern 0.0.80 一致，是 Binance Equity / bStocks 獨立產品，不是 USDⓈ-M `fapi` 中的 `TRADIFI_PERPETUAL`。領域層使用獨立 `MarketType::Stock`；Pair 的原生 instrument 與 `EQ_` Funding Wallet 資產後綴一致，例如 `arbitern` ↔ `EQ_arbitern`。

| 能力 | 上游接口 | 歸一化邊界 |
|---|---|---|
| 產品目錄 | `bapi/equity/v2/public/equity/symbol/get-exchange-info` + `bapi/asset/v2/public/asset/asset/get-tokenised-asset` | 只發布同時存在於 Equity exchange-info 與 tokenised-assets `uq` 的產品；base=instrument、quote/settle=USDT |
| 公共行情 | `wss://nbstream.binance.com/equity/stream` 的 `price` 與所選 `<symbol>@quote`；無 REST 盤口輪詢 | 只提交 desired symbol 的 Last 與 BidPrice/BidSize/AskPrice/AskSize；四個 BBO 字段同幀，所有時間使用本機接收納秒，因爲上游消息不提供事件時間 |
| 賬戶可用性 | 簽名 `GET /sapi/v1/equity/order/open-orders` | 每個 Adapter 生命週期首次快照前檢查一次；不讀取或記錄訂單正文 |
| REST 賬戶快照 | 簽名 `POST /sapi/v1/asset/get-funding-asset` | 只讀取 `EQ_` 前綴資產，去掉前綴後形成 Stock Balance，並按請求 instrument 映射 signed Position |
| 私有更新 | 無 Futures ListenKey；active orders + 25 小時 order/trade history | Stock 不復用 `fapi` 私有流；`AccountSupervisor` 每 30 秒執行 Funding Wallet REST 對賬，獨立輪詢器按 arbitern 每 3 秒查詢訂單/成交。啓動時只 seed 已完成訂單，隨後僅在 trade 數量覆蓋 `filledQty` 後發佈一次 Fill，最多保留 2000 個完成訂單 ID |

Stock 全量規則響應可超過 2 MB。目錄發現、行情元數據和執行初始化的公開規則/日曆讀取共用 180 秒目錄超時；簽名私有請求仍爲 10 秒。調用方原有取消與重試負責生命週期，不因規則讀取較慢擴大私有訂單等待時間。

Binance Stock 不使用 `apiRestrictions.enableFutures`。按 arbitern 0.0.80，Classic 賬戶無條件發現 Stock（Spot 仍由 `enableSpotAndMarginTrading` 控制）；Portfolio Margin 不請求 `apiRestrictions`，直接發現 USDⓈ-M、Spot、Stock。arbitern schema 外的 `enableReading/enableWithdrawals` 不作爲保存門禁。

真實憑據煙測必須使用無提現/劃轉權限密鑰；日誌和錯誤不得輸出 key、secret、signature、完整私有響應或 Funding Wallet 資產明細。

## 下單

`BinanceStockOrderAdapter` 使用簽名 `POST /sapi/v1/equity/order/place`，獨立於 Spot/Futures
請求編碼。Limit 訂單保持 `orderType=LIMIT`、`price`、base `quantity` 和 `timeInForce=DAY`。
Market 訂單使用 `orderType=MARKET`，省略 `price` 與 `timeInForce`；Market SELL 發送 base
`quantity`，Market BUY 發送 Engine 明確批准的 quote `notional`（`SubmitOrder.quote_quantity`）。
Market BUY 缺少該批准金額時拒絕請求，不從 BBO 或數量自行推導補償金額。
