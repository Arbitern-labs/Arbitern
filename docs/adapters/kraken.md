# Kraken 執行 Adapter

## 行情資金費率

Kraken Futures `/derivatives/api/v3/tickers` 同時返回兩套費率：`fundingRate` / `fundingRatePrediction` 是絕對值（每張合約的計價幣金額，約等於小數費率 × markPrice），`relativeFundingRate` / `relativeFundingRatePrediction` 是小時級小數費率。`FundingRateNext` 只取 `relativeFundingRate`：它是當前小時生效、在下一個整點結算的費率，與 `/derivatives/api/v4/historicalfundingrates` 最新一條的 `relativeFundingRate` 相同，和其他交易所“本期、下次結算”的小數費率語義一致；`SettleInterval` 固定 1 小時。預測值和絕對值不寫入 Tick。2026-10-19 實網 PF_XBTUSD：`fundingRate` 0.856、`relativeFundingRate` 0.0000103（markPrice 82767）。Kraken 公共 WS 只輸出 BBO，不含費率；`fetch_funding_quote` 不支持 Kraken，Astro 整點估算也跳過 Kraken。

## 賬戶風險

Kraken Futures `/api/v3/accounts` 的 `accounts.flex.marginEquity` 與
`maintenanceMargin` 形成交易所賬戶級 `equity / maintenance margin`。REST 快照保留該原始
比值爲 `AccountEquityToMaintenance`，舊 `liquidation_probability` 繼續使用倒數兼容字段；缺失
或維持保證金爲零時保持不可用。Kraken Spot 與 Futures 私有 WS 當前沒有賬戶級該比率，不能用
倉位或現金餘額推算。

Kraken Spot 與 Futures 使用獨立的 API Key/Secret、簽名和產品 Adapter。訂單數量始終是基礎幣數量；`quote_quantity` 不適用，傳入時在協議邊界拒絕。Spot 查詢/撤銷優先使用原生 `txid`，否則使用 `cl_ord_id`；Futures 查詢/撤銷優先使用原生 `order_id`，否則使用 `cliOrdId`。Adapter 不借幣。

## Limit

Limit 訂單保留現有 REST 語義：Spot `ordertype=limit` 帶 `price` 與支持的 `timeinforce`，Futures 使用 `orderType=lmt`、`limitPrice` 和對應的客戶端訂單號。現有簽名和原生訂單身份不變。

## Market

Kraken 保留 native market 作爲協議例外，不把 Market 轉成項目級的 10% adverse limit：

- Spot `AddOrder` 使用 `ordertype=market`、`type`、`volume`、`pair` 和 `cl_ord_id`。`volume` 是基礎幣數量；不發送項目的 BBO 參考 `limit_price`，也不發送 Limit 專用價格或時效字段。
- Futures `sendorder` 使用 `orderType=mkt`、`symbol`、`side`、`size` 和 `cliOrdId`，可附帶 `reduceOnly`，不發送 `limitPrice`。Kraken 官方將 `mkt` 定義爲帶 1% price protection 的 immediate-or-cancel 訂單。

Spot 成功響應必須有 `txid`。Futures HTTP 成功且 `sendStatus.status=placed` 並有 `order_id` 即確認訂單，即使響應沒有正數的立即成交量；零成交保留爲待查詢/待私有事實收斂，不被誤報爲拒絕。

依據：[Kraken Spot Add Order](https://docs.kraken.com/api-reference/trading/add-order)、[Kraken Futures Send order](https://docs.kraken.com/api-reference/order-management/send-order)、[Kraken client order identifiers](https://docs.kraken.com/api/blog/cl-ord-id/)。
