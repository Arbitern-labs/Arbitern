# 合約數量單位：跨層複覈

基線 `70a8774`。檢查實際裝配、行情/賬戶 REST/WS、執行/query/history 和 Engine 入口，並運行現有 parser 測試；沒有真實交易請求。主審另查閱官方公開協議，排除了兩項僅由字段名引起的疑點。

## 已修復：OKX Swap 賬戶 REST/WS 的合約數量歸一化

本次修復將 OKX Swap/Futures 賬戶路徑中的原生合約張數統一轉換爲基礎幣數量：`pos`、訂單 `sz/accFillSz` 和成交 `fillSz` 都乘以目錄中已有的 `OkxSwapContractSpec.contract_multiplier`（即 `ctVal`）。同一轉換同時用於 REST 快照和私有 WS 事件；沒有乘數的非零衍生品 instrument 會顯式返回賬戶請求錯誤，不會靜默把張數當作基礎幣。`OkxSwapAccountAdapter::with_contracts` 由應用裝配注入同一合約目錄，現貨/槓桿餘額路徑保持原有資產單位。

執行/query/history 繼續使用產品層已有的基礎幣輸入輸出轉換。公共 BBO 與 instrument 規則的原生數量字段不在本次賬戶同步修復範圍內，仍按其各自協議契約處理。

## 根因與修復前證據

執行層 `crates/adapters/okx/src/execution/swap/order.rs:186` 把基礎幣數量除以 `contract_multiplier` 再提交，query/cancel 的 `normalize_order_state` 則把返回張數乘回來；歷史成交同樣在產品層處理乘數。這確定了此產品執行器的內部單位是基礎幣。

但其他入口未做相同轉換：

| 入口 | 當前實現 | 定位 |
|---|---|---|
| REST 倉位 | `pos` 取絕對值後直接生成 AccountPosition | `crates/adapters/okx/src/account/shared/session.rs:197` |
| WS 倉位 | `parse_position` 直接輸出原生 `pos` | 同文件 `:1104` |
| WS 訂單/成交 | `sz`、`accFillSz`、`fillSz` 原值輸出到 Order/Fill | 同文件 `:1022`、`:1061` |
| 公共 BBO | 原生 bids/asks size 直接生成 BidSize/AskSize | `crates/adapters/okx/src/market_data/swap/protocol.rs:161` |
| 下單數量規則 | `lotSz/minSz/maxMktSz` 原樣存到 metadata | `crates/adapters/okx/src/market_data/swap/reference.rs:694` |

裝配排除了“後面可能還有統一換算”的解釋：`account_verifier.rs:682` 構造 OKX account adapter 時沒有注入合約表，只有 execution adapter 注入 `OkxSwapContractSpec`；`AccountInstrument` 沒有乘數字段；`ObservedAccountSink` 直接轉發給 Mirror；MarketStore 的 normalize_series 不轉換 Instrument 數量；正常/補倉規劃直接消費上述數值。

[OKX 官方協議](https://www.okx.com/docs-v5/en/) 明確區分現貨基礎幣數量與 SWAP/FUTURES 的合約數量，`sz/accFillSz` 在衍生品端是張數，線性合約名義價值包含 `ctVal` 因子。這支持上述單位判斷，不是因爲字段叫 size 就推斷。

**可復現例子：**假設某線性合約 `ctVal=0.01 BTC`，20 張表示 0.2 BTC。現有賬戶 parser 輸出數量 20，而執行查詢按乘數輸出 0.2。相同訂單經 WS 與 query 進入 Engine 可能產生不同數量；Mirror/補倉可誤判平衡、收益投影可使用錯誤成交數量。價格/餘額/最大倉位門禁不能把單位衝突變成正確值。沒有實盤執行，不把這一例子的理論誤差寫成已發生的損失。

已運行的 parser 測試 `account::shared::session::tests::parses_account_position_orders_and_fills_without_vip_fills` 使用 `ctVal=0.1`，明確斷言原生 `pos=2` 輸出基礎幣數量 `0.2`、訂單 `sz=2/accFillSz=1` 輸出 `0.2/0.1`、`fillSz=1` 的賣出 Fill 輸出 `-0.1`；執行層已有 `converts_base_quantity_to_okx_contracts_and_back` 用非 1 乘數檢查 query 換算。兩組單測均通過，固定了賬戶與執行路徑的同單位邊界。REST 路徑仍未模擬真實服務。

賬戶 REST/WS 與執行/query/history 現在使用同一基礎幣數量合同；公共 BBO/規則仍需按其獨立市場數據契約解釋，不能因爲賬戶路徑已轉換就把原生行情字段重複乘一次。本次修復沒有實盤執行或真實賬戶回包驗證。

## 同根因排查結果

| 產品 | 複覈結果 |
|---|---|
| Gate 普通 Futures | verifier 注入 catalog `quanto_multiplier`；REST `size` 與私有 WS 數量顯式乘回基礎幣，執行反向轉換。同類賬戶路徑未發現 OKX 的漏乘缺口。`gate_one_way_position_scales_native_signed_size_and_preserves_direction` 與賬戶 parser 測試通過。 |
| Gate CrossEx | **排除僅因未使用 contract_size 而認定缺陷。** 代碼原樣使用 qty；[官方 CrossEx 協議](https://www.gate.com/docs/developers/apiv4/en/crossex/) 說明 qty 爲基礎幣數量，contract_size 已廢棄、統一使用數量。不能套用 Gate 普通 Futures 的張數轉換，強行乘會引入錯誤。REST/WS 原生值保留測試通過；未實盤驗證所有下游 Venue。 |
| Kraken Futures | **當前 PF 產品沒有證實同類單位缺陷。** catalog 僅接受 `flexible_futures` 且 `PF_` 前綴；[官方 Multi-Collateral 說明](https://support.kraken.com/hc/articles/what-are-derivatives-eea) 描述線性合約每合約爲一基礎幣單位，代碼按原數量處理與這一產品範圍相容。不能擴展到 inverse/非 PF 產品；本次沒有真實賬戶回包。 |
| Binance/Aster USDⓈ、Bybit/Bitget linear、Hyperliquid、Spot/Stock | 執行與賬戶清單檢查其原生數量和方向映射；沒有憑“存在 multiplier 字段”發起一律換算。未對每個 instrument 做真實協議往返認證，結論僅限代碼中可檢查的產品路徑。 |

## 實際驗證

本次運行：OKX account parser 1 項、Gate futures account parser 3 項、Gate futures WS 轉換 1 項、CrossEx WS 原生數量 1 項、CrossEx metadata 1 項、Kraken signed position parser 1 項，均通過。這些都屬於 workspace 既有測試，不重複累計。另由主審運行 OKX 非 1 乘數執行轉換測試。

上述官方文檔查閱日期爲 2026-09-17。公開文檔覈對與“真實賬戶/下單 API 測試”是兩回事；後者本次沒有執行。
