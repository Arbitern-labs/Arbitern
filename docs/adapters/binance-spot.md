# Binance Spot Adapter

## 接入

支持無訂閱的按需 1m 成交歷史查詢，複用 `klines` 解析並按請求時間窗口分頁；見[分鐘歷史契約](public-market-pollers.md#按需分鐘成交歷史)。

表單一次性查詢複用公開 `GET /api/v3/ticker/price?symbol=...` 與 `GET /api/v3/exchangeInfo?symbol=...&showPermissionSets=false`，返回精確 instrument 的規則和正數 `price`；不啓動訂閱、不寫 Store/隊列。與下面的正常輪詢生命週期相互獨立。

| Adapter 名字 | WS 接入 | REST 接入 |
|---|---|---|
| `BinanceSpotMarketDataAdapter` | `<symbol>@bookTicker` → 同幀 BidPrice、BidSize、AskPrice、AskSize | `exchangeInfo` 解析後只發布 watched 元數據；`ticker/price`、`ticker/24hr`；watched 1m `klines` |

輪詢分檔：訂閱變化時讀取 `GET /api/v3/exchangeInfo`；BBO 僅由 WS 提供；latest、24h volume 與最近 100 根 1m K 線每 30 秒。輔助 ticker、K 線、元數據是獨立異步任務；ticker 保留每批 20 個 symbol 的原生批量請求，輔助檔最多 4 個請求，K 線逐 symbol 最多 4 路。每個批次/端點獨立發佈、計時與退避，不等待同檔最慢請求完成整輪；新訂閱立即開始首批。成功週期從該請求開始時間計算，失敗按約 1/2/4/8/16/30 秒帶抖動重試。訂閱變化和關閉會取消在途請求，接收時間在響應 body 讀完後記錄。

## 實時值來源與時間

| TickType | 來源 | `value` | `time` / `timeliness` |
|---|---|---|---|
| BidPrice / BidSize / AskPrice / AskSize | WS `bookTicker`，無 REST 預熱或兜底 | b / B / a / A，同一 MarketFrame | Spot bookTicker 無事件時間：本機接收納秒 / 0 |
| LastPrice | REST `ticker/price` | price | 端點無事件時間：本機接收納秒 / 0 |
| BaseVolume / QuoteVolume | REST `ticker/24hr` | volume / quoteVolume | closeTime 轉納秒 / `received-closeTime` |

## ReferenceData

- InstrumentMetadata 來源 `GET /api/v3/exchangeInfo?showPermissionSets=false`。關閉未使用的 permissionSets 展開以縮小全市場響應；`instrument_kind=spot`，風險來源爲 `not_applicable`。
- KlineSeries 來源 `GET /api/v3/klines?interval=1m&limit=100`。只保存閉合 K 線；volume 爲 base volume，quote asset volume 爲 quote volume。

## 下單

`BinanceSpotOrderAdapter` 使用 Binance Spot WebSocket API 的簽名 `order.place` 請求提交訂單，
連接按產品複用，連接建立、ACK 和心跳都有界；發送後斷線會返回 `Indeterminate`，保留原始
`client_order_id`，不會自動重放。Limit 訂單沿用 `type=LIMIT`（PostOnly 爲 `LIMIT_MAKER`）、
價格和領域時效；Market 訂單發送 `type=MARKET` 與 base `quantity`，省略 `price` 和
`timeInForce`。`limit_price` 在 Market 請求中只是引擎提供的 BBO 參考，不會被編碼爲限價。

訂單查詢、撤單和未完成訂單恢復繼續使用簽名 REST `GET/DELETE /api/v3/order` 與
`GET /api/v3/openOrders`；成交歷史繼續使用 REST `GET /api/v3/myTrades`。協議參考：
[Binance Spot WebSocket API `order.place`](https://developers.binance.com/docs/binance-spot-api-docs/websocket-api/trading-requests)。
