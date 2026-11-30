# Bitget 訂單數量單位

Bitget Spot Market BUY 的請求數量是 quote 金額。UTA REST/私有 WS 使用 cumExecQty/accBaseVolume 作爲 base 成交量；Classic 使用 fillQuantity/baseVolume 作爲 base 成交量。qty、size、quantity 或 amount 不能被解釋爲 Market BUY 的 base 數量。

歸一化後的 Market BUY requested_quantity 使用當前明確的 base 成交量作爲至少已成交下界。REST 查詢在缺少明確 base 成交字段時返回協議錯誤；私有訂單幀跳過缺少 base 成交字段的 Market BUY，避免生成零成交終態。非 Market BUY 繼續使用產品協議中的 base requested 字段，訂單狀態依據交易所的顯式狀態。

Classic Spot v2/舊官方 Spot 訂單詳情響應的 data 可能是單項數組；歸一化同時兼容單項數組和對象。Classic 訂單詳情字段爲 quantity（Market BUY 時 quote）與 fillQuantity（base），UTA 訂單詳情爲 qty/amount（Market BUY 時 quote）與 cumExecQty（base）。

依據：[Bitget UTA 訂單管理](https://www.bitget.com/docs/catalog/trading/order-management)、[Bitget Classic Spot 官方訂單詳情](https://bitgetlimited.github.io/apidoc/en/spot/)。

## 賬戶風險字段

Bitget UTA 的 `/api/v3/account/assets` 與私有 `account` 流使用 `mgnRatio` 作爲賬戶級原生比率；同一響應裏的 `mmr` 仍是美元維持保證金金額。Classic 倉位 REST 的 `marginRatio` 和 Classic 私有 `account` 流的 `crossedRiskRate` 也都是賬戶級原生比率，統一輸出爲 `AccountMaintenanceRatio`。Classic 倉位的 `keepMarginRate` 只表示持倉檔位維持保證金率；`unionMm` 是絕對金額，不轉換爲賬戶比率。
