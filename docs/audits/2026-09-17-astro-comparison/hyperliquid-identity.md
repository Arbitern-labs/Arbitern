# Hyperliquid cloid / runtime client ID 複覈

基線：`HEAD 70a8774312ec6cc7c4af054d9e6631cc0c38d676`。本複覈未改生產邏輯；追加了一個 Kraken Spot 離線行爲測試。

## 1. Runtime 輸入 ID 不是 `0x` + 32 hex

生產 helper `apps/arb-engine/src/runtime_support.rs:16-43` 的實際形狀是：

1. 生成 UUID v4 形式的 32 個 hex 字符（中間有 4 個 `-`）。
2. 去除 `-` 後取前 22 個字符。
3. 前面加 `q`，再構造 `ClientOrderId`。

因此正常下單和補倉使用的輸入都是 `q[0-9a-f]{22}`，長度 23 字節；已有生產測試也斷言長度 23（`apps/arb-engine/src/repair_runtime.rs:1933-1939`）。所有生產規劃入口都直接調用該 helper（正常雙腿/修復/重試入口見 `apps/arb-engine/src/hedging_runtime.rs:2276,2297,2485,2497,2519,2536`、`apps/arb-engine/src/repair_runtime.rs:648,748,755`）。`ClientOrderId` 允許最多 32 字節，但並未把 runtime ID 預先做成 Hyperliquid wire cloid。

## 2. Submit/query/cancel 的轉換是確定的，但不是數學上的二次冪等

Hyperliquid adapter 的唯一轉換函數是 `crates/adapters/hyperliquid/src/execution/shared/order.rs:684-687`：

```text
cloid(input) = "0x" + hex(Keccak256(input)[0..16])
```

Submit 對原始 runtime ID 調用一次（`:168-190`）；query 無 venue order ID 時對 `locator.client_order_id`（仍是原始 runtime ID）調用一次（`:296-328`）；cancel 對同一 locator 調用一次（`:357-386`）。所以同一原始 ID 在 submit/query/cancel 間穩定、可恢復；代碼路徑沒有把已經生成的 `0x...` wire 值再次傳入 `cloid`。

這個函數不是 `cloid(cloid(x)) == cloid(x)` 的數學冪等函數。離線 probe：

```text
input=q0123456789abcdef012345 input_len=23
wire=0xd8cb953d2a6d8379e6d6332178d4e8e9 wire_len=34
cloid(input) == wire => true
cloid(wire) => 0xa75cab14b77fb67bdc69b346c80bca86
```

上面的 probe 使用與生產相同的 `sha3::Keccak256`、16-byte 截斷和 `hex` 編碼，在 `/tmp/hl-cloid-probe-20260917` 構建運行；沒有網絡訪問。現有單測 `cloid_is_stable_and_128_bits`（`.../order.rs:852-854`）也確認同一輸入穩定、輸出總長 34（`0x`+32 hex）；本次 focused run `cargo test -p adapter-hyperliquid cloid_is_stable_and_128_bits` 通過。Kraken 相關 focused run `cargo test -p adapter-kraken execution::shared::order::tests::sums_only_kraken_execution_events` 也通過。

## 3. ACK 與早/晚 WS 的實際路徑

- `PositionConvergenceExecutor::submit_decision` 先 `AccountMirror::begin_order_intent` 保存原始 runtime ID，再調用 adapter submit；ACK 返回後 `AccountMirror::acknowledge_order` 保存 venue order ID（`crates/engine/src/position_convergence.rs:618-663`、`crates/engine/src/account_mirror.rs:462-473`）。Hyperliquid ACK 的 `client_order_id` 仍返回原始 runtime ID，`venue_order_id` 來自 filled/resting oid（`.../order.rs:436-479`）。
- **ACK 先於 WS：** 後續 WS 事件的 `venue_order_id` 與 locator 已綁定，雖然事件裏的 `client_order_id` 是 wire cloid，Mirror 仍可通過 venue order ID 匹配；如果是 terminal + positive fill，`apply_order_frame` 在 `:802-834` settle。
- **WS 先於 ACK：** private `userFills`/`orderUpdates` 事件確實把 `cloid` 直接寫入 `client_order_id`（`crates/adapters/hyperliquid/src/account/shared/account_stream.rs:204,232,286`）。此時 Mirror 的 pending locator 還沒有 venue ID，原始 runtime ID 與 wire cloid 不相等，所以早到的 terminal event 不會通過 client ID settle。待 submit ACK 返回後 locator 綁定 venue ID；若該 terminal 事件已被 Mirror 保存而未重新投遞，現有 150ms repair scanner 在每次 pending 達到約 4.8 秒的 query 階段按 venue ID 查詢並 `confirm_order`，最終收斂。
- **Submit 無 ACK/Indeterminate：** locator 保留原始 runtime ID，Hyperliquid recovery query 會重新計算同一個 hash cloid（`:307-328`）；因此 REST recovery 仍可按 cloid 找單。若 query 也返回 `unknownOid`，按現有合同保持 pending/Indeterminate，不能解釋爲未成交。

## 4. 影響定級

這不是“runtime client ID 已經是 cloid 導致二次 hash”的 bug：runtime ID 是 23 字節 `q...`，轉換隻執行一次，query/cancel 的輸入也保持原始 ID。真實差異是 **WS wire cloid 沒有反解爲原始 runtime ID**，導致 WS 先到且 ACK 尚未綁定 venue ID 時，Mirror 不會立即按 client ID settle；現有 venue-ID query/recovery 會在 ACK 或後續 150ms recovery 輪次補齊身份。因此應標爲“早到 WS 的匹配/收斂延遲邊界”，而不是已證明的永久丟單或安全漏洞。建議補一條離線 parser/Mirror 迴歸測試固定早到 WS 與 ACK 先到兩種順序；本次不修改倉庫。

## 5. Kraken / Gate 影響複覈

- Kraken Futures 的生產規劃在 `crates/engine/src/position_convergence.rs:316-327` 固定 `TimeInForce::Ioc`；因此 `sendStatus=placed + zero EXECUTION` 檢查主要影響 adapter 暴露的 GTC/PostOnly 泛接口，且可能影響 IOC 未成交回包的協議形狀。當前沒有實網/fixture 證據證明 Kraken IOC 一定返回 positive EXECUTION 或一定返回 placed zero，故應定爲低優先級協議兼容風險，不能直接稱生產訂單必現拒單。
- Gate CrossEx Futures dust 分支的 `/crossex/closePosition` 請求體確實沒有 `text`（`crates/adapters/gate/src/execution/cross_ex/futures/order.rs:265-290`），但代碼也先從響應取 venue order ID（`:534-553`）。只有“請求已發出但 ACK 無法取得且沒有 venue ID”的 Indeterminate 窗口會退回 `t-<client>` recovery，而該 text 從未發送；這是稀有 dust + transport recovery 能力限制。沒有真實服務/協議證據支持該 endpoint 接受 client ID，因此不能把它描述成服務端拒絕 client ID 或訂單安全漏洞。

## 6. Kraken Spot runtime ID 是確定的生產阻斷

這項與 Hyperliquid/Gate 的邊界不同：它是靜態可達的本地拒絕。`execution_client_order_id` 永遠生成 23 字符 `q[0-9a-f]{22}`；正常雙腿和補倉均使用它。Kraken Spot `prepare_order` 是 no-op（`crates/adapters/kraken/src/execution/spot/order.rs:52-56`），而 `submit_spot` 在任何 nonce、簽名或 HTTP 之前要求長度 `<=18`（`crates/adapters/kraken/src/execution/shared/order.rs:286-314`）。因此所有生產 Kraken Spot 正常/補倉 submit 都會返回 `InvalidOrder`，不會到達 Kraken HTTP。

調用鏈是 `PositionConvergenceExecutor::submit_decision` 先登記 Intent，再由 `execute_pair` 的兩個 `submit_after_preparation` 併發提交（`crates/engine/src/position_convergence.rs:498-535,598-663`）。Kraken Spot 一側本地失敗會把該 Intent 零結算，但對側可能已提交併成交；這是潛在單腿暴露路徑，不能稱已經發生損失。補倉生成同樣的 23 字符 ID，因此會重複失敗，直到賬戶停用/修復或代碼變更。

本次僅在共享執行測試區追加離線迴歸測試 `runtime_length_client_id_is_rejected_before_kraken_spot_http`。測試通過 `KrakenSpotOrderAdapter::submit_order` 真實走生產入口，先構造 `adapter-polling` 以安裝測試進程 rustls provider，使用 fake credentials 和 `q+22hex`；斷言返回 `InvalidOrder("...at most 18 characters")`。fake secret 爲非法 base64，若長度 guard 被移除，測試會先在簽名階段失敗而不會誤報通過；當前 focused run 通過：

```text
cargo test -p adapter-kraken runtime_length_client_id_is_rejected_before_kraken_spot_http
1 passed; 0 failed; no network request

cargo test -p adapter-kraken --lib
33 passed; 0 failed; 1 ignored (public network smoke test)
```

對其餘生產 Adapter 的代碼級長度門禁掃描只找到 Gate `gate_text_for_client_id` 的 26 字符原始 ID檢查（runtime 23，加 `t-` 後 25，仍可通過）和 Kraken Spot 的 18 字符檢查。Binance/OKX/Bybit/Bitget/Aster/Hyperliquid/​Kraken Futures 沒有更短的本地長度 guard；它們分別原樣發送、hash 成固定 cloid 或依交易所字段交給遠端，未發現與 runtime 23 字符同根的本地必拒路徑。
