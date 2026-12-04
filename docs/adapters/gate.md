# Gate 訂單數量單位

## 公共行情

Gate Stock 公共 `stock.orderbooks` 發布同幀買賣價格；WS 不提供數量。這是用戶批准的例外：只有同一幀價格通過既有 freshness/plausibility 校驗，且現有 `/stock/symbols/detail` `InstrumentMetadata` 已緩存正 `max_order_volume` 時，Adapter 才把該值同時作爲 bid/ask size 發布並建立/保留 WS 訂閱；metadata 失效或不可用時撤銷/不建立訂閱並 fail closed。這是下單容量假設，不是實測盤口流動性，不能用來保證成交；部分成交仍按正常 pending/repair 確認。Gate CrossEx Futures 公共 `funding_rate` 在 watched 與 scanned 會話均發布預估費率與下次結算時間。轉換與時間來源見 [公共行情契約](public-market-pollers.md#訂閱行情)。[Gate CrossEx WebSocket](https://www.gate.com/docs/developers/crossex/ws/en/)

## 資金費賬單

Futures REST `/futures/usdt/account_book` 的 `time` 為 Unix 秒，可帶小數。沿用成交歷史的換算，先乘 1,000 並四捨五入至毫秒，再乘 10⁶ 得到納秒，用於歷史窗口過濾。[Gate Futures API](https://www.gate.com/docs/developers/apiv4/en/futures/)

## 賬戶風險

Gate Unified `/unified/accounts` 的 `total_maintenance_margin_rate` 與 CrossEx
`/crossex/accounts` 的 `maintenance_margin_rate` 雖然名稱含有 rate，原生值語義都是
`equity / maintenance margin`（CrossEx 文檔示例爲 `1200 / 250 = 4.8`）。賬戶快照將其保留爲
`AccountEquityToMaintenance`；舊 `liquidation_probability` 仍使用倒數兼容字段。普通 Gate
Classic 賬戶沒有這兩個賬戶級值時保持不可用，不用逐倉位維護率代替。當前 Gate 私有流只訂閱
標準 futures/spot 與 CrossEx asset/position 幀，這些幀沒有賬戶彙總比率；賬戶比率以 REST 快照爲準。

Gate 普通 Spot 的 Market BUY 請求使用 quote 金額。訂單響應中的 amount 與 left 仍是 quote 單位；它們不能通過相減轉換爲 base 成交量。只有明確的累計 base 字段（通常爲 filled_amount，兼容 filled_size/executed_qty）可以寫入 filled_quantity。

普通 Spot REST 查詢在 Market BUY 缺少明確 base 成交字段時返回協議錯誤，避免把未歸一化訂單僞造成零成交終態。私有 spot.orders 幀在同樣情況下跳過訂單幀，由獨立 spot.usertrades 的 base amount 成交事件提供事實。Market BUY 的 requested_quantity 使用當前明確的 base 成交量作爲至少已成交下界；訂單狀態只依據交易所狀態和 finish_as，不比較 quote amount 與 base filled_amount。

Gate CrossEx Spot 的 qty 與 executed_qty 本來就是 base 單位，繼續按原字段歸一化，不套用普通 Spot 的 quote 規則。ACK 只確認訂單身份，不報告即時成交。

依據：[Gate Spot API](https://www.gate.com/docs/developers/apiv4/en/spot/)、[Gate WebSocket API](https://www.gate.com/docs/apiv4/ws/index.html)、[Gate CrossEx API](https://www.gate.com/docs/developers/apiv4/en/crossex/)。
