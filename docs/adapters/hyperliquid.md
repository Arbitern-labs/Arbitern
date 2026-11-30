# Hyperliquid 執行 Adapter

Hyperliquid Spot 與 Futures 共用簽名的 Exchange 請求，但各自擁有獨立產品 Adapter。訂單數量始終是基礎幣數量；`quote_quantity` 不適用，傳入時在協議邊界拒絕。訂單身份使用原始 client order id 的穩定 128-bit `cloid`，恢復優先按交易所 `oid`，沒有 `oid` 時按該 `cloid` 查詢或撤銷。

## Limit

Limit 訂單繼續使用現有 Hyperliquid wire：`order_type.limit.tif` 分別映射 `Gtc`、`Ioc`、`Alo`，價格先按產品允許的小數位和五位有效數字網格處理，再按買入向上、賣出向下取整。FOK 在 Adapter 邊界拒絕。

## Market

Hyperliquid 沒有獨立的 native market wire。依據 Astro v1.9.16 的固定審計證據，Market 訂單編碼爲 `order_type: {limit: {tif: "Ioc"}}`，並在每次實際提交前通過 Info `allMids` 讀取最新 mid，再構造 10% adverse limit：買入爲 `mid × 1.1`，賣出爲 `mid × 0.9`。因此重試會重新讀取 mid，不會繼續使用上一次訂單保存的 BBO 參考價。結果繼續經過同一 Hyperliquid 價格網格，分別按買入向上和賣出向下取整，然後寫入 wire `p`；數量寫入 `s`。讀取不到當前 mid 時不提交訂單。

服務端接受條件仍是 `status=ok`、`response.type=order`、`statuses` 數組存在且沒有失敗項，並取得 `oid`。接受只代表訂單已被交易所確認，`immediately_filled` 可以爲零；後續成交由賬戶事實和訂單查詢收斂。

依據：[Astro v1.9.16 Hyperliquid 審計](../audits/2026-09-19-astro-v1.9.16/venues-dex-stock.md)、[Hyperliquid Exchange API](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint)、[Hyperliquid Rust SDK](https://github.com/hyperliquid-dex/hyperliquid-rust-sdk)。本項目不在 Adapter 中借幣或改變賬戶保證金語義。
