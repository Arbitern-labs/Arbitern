# Aster Adapter

## 公共行情

Futures 的公共 `<symbol>@markPrice` 與盘口共用訂閱與有界行情隊列，每 3 秒發布同幀的 `FundingRateNext` 和 `SettleTimeNext`。轉換與時間來源見 [公共行情契約](public-market-pollers.md#訂閱行情)。[Aster Mark Price Stream](https://asterdex.github.io/aster-api-website/futures-v3/websocket-market-streams/#mark-price-stream)

## 下單

Aster Spot 和 Futures 都使用各自的簽名 v3 REST `/api/v3/order` 與 `/fapi/v3/order`。兩條產品
線均以 base `quantity` 提交訂單，Market BUY 不使用 quote 借貸或自動補償金額。

- Limit 訂單發送 `type=LIMIT`、`timeInForce=IOC`、價格和 base `quantity`，並保留產品需要的
  `positionSide`。
- Market 訂單發送 `type=MARKET` 與 base `quantity`，省略 `price` 和 `timeInForce`；Futures 仍
  發送 Hedge Mode 的 `positionSide`。

領域 `limit_price` 在 Market 請求中只是 BBO 參考，用於準備階段的名義金額校驗，不會被編碼爲
原生限價。
