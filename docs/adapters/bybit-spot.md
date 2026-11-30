# Bybit Spot Adapter

## 下單

`BybitSpotOrderAdapter` 使用 Bybit WebSocket Trade API 的
`wss://stream.bybit.com/v5/trade`。每個產品實例按需建立並複用一條連接，首次使用和每次
重連先發送 `auth`：簽名輸入爲 `GET/realtime{expires}`，隨後發送 `order.create`。
訂單請求使用 `reqId`、`header.X-BAPI-TIMESTAMP`、`header.X-BAPI-RECV-WINDOW` 和單元素
`args`；`reqId` 與領域 `client_order_id` 相同，用於匹配 ACK 和恢復原單。

Spot Limit 沿用 `orderType=Limit`、價格和領域時效；Market 使用基礎幣數量、
`marketUnit=baseCoin`，省略價格和 `timeInForce`。Spot 不發送 Futures 的 `positionIdx`、
`reduceOnly` 或 `isLeverage`。WebSocket ACK 只表示請求被接受，成交確認繼續由賬戶事件和
REST 恢復事實完成。

連接建立、認證、ACK 和文本 `{"op":"ping"}` 心跳都有界。發送後斷線返回
`Indeterminate` 並保留原始 `client_order_id`，不會自動重放；連接建立或認證失敗發生在訂單
發送前時返回傳輸錯誤。

查詢、撤單、未完成訂單和成交歷史繼續使用簽名 REST V5：`/v5/order/realtime`、
`/v5/order/cancel` 和 `/v5/execution/list`。協議參考：[Bybit WebSocket Trade
Guideline](https://bybit-exchange.github.io/docs/v5/websocket/trade/guideline)、[Place
Order](https://bybit-exchange.github.io/docs/v5/order/create-order)。

Spot 與 Futures 複用 `execution/shared/order_ws.rs` 的無狀態認證、envelope 和 ACK 解碼；各產品仍分別實例化自己的連接、隊列及重連生命週期。Futures 的模式、槓桿及 Delivery positionIdx 語義見[訂單執行契約](../order-execution.md)。
