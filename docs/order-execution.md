# 訂單執行 Adapter 契約

Domain 保存統一訂單字段，Ports 表達 prepare/place/query/cancel/history 能力，Engine 負責數量、方向、風險和訂單身份，Adapters 只編碼各產品協議。Apps 只裝配精確賬戶產品和生命週期。

## 統一執行語義

`SubmitOrder` 使用原生產品要求的 `MarketType`、instrument、方向、數量單位、IOC、滑點和 client ID。金額和數量始終使用 Decimal；合約張數、乘數、現貨基礎幣數量及報價幣預算在產品 Adapter/規則邊界轉換，不能由通用執行器猜測。

正常 Tick 只產生當前信號批准的腿計劃。舊的雙腿 `Ready` 總 gate、Episode 放行和 `single_round` 目標鎖存不再是執行合同；每條腿先經過對應產品的 pre-trade/prepare，SF/SS AB、FR/SR 和 FF/FS 使用各自的數量策略。產品協議不支持的字段必須在 Adapter 明確拒絕，不把一種產品的訂單模型複製給另一產品。

修復器的 `execute_single` 用於凍結的 LIQ/ADL 補償和顯式 `close_only`/reduce-only 命令。它不能因爲普通兩腿倉位不等創建新的策略批次，也不能越過已批准目標。Gate、Bitget 等產品的 pre-trade 選擇由 Engine 複用產品元數據和執行能力完成；原生 order adapter 繼續獨立處理簽名、單位和響應身份。

## 賬戶模式與方向

衍生品 Long/Short 與非負數量 magnitude 分離；OneWay 在賬戶事實中保留 `net_side`，原生單向產品的訂單同樣使用 OneWay。Bybit Linear Delivery 根據 instrument 元數據生成 `positionIdx=0`（含初始零倉），Perpetual 仍驗證雙向並使用 1/2；不能由 symbol 字符串或空倉響應猜測產品類型。需要雙向持倉的產品必須先通過賬戶模式許可，非零 OneWay 倉位不能被配置腿覆蓋。現貨賣出檢查基幣庫存，買入檢查計價/結算幣可用餘額；不能拿另一產品或另一賬戶的餘額替代。

`prepare` 應用控制配置的槓桿；新建合約卡片和省略舊序列化字段默認 1×，顯式 null/None 保留交易所設置，不自動調最大槓桿。槓桿不乘到訂單數量；同批開倉必須先完成兩腿必要 prepare，一腿失敗時不提交另一開倉腿，已批准減倉不受對腿失敗阻止。保證金只讀取後臺賬戶幀維護的內存額度，不增加逐單餘額或保證金 HTTP 查詢。`reduce_only`、`close_only` 和風險減倉只允許減少當前已知倉位。

## 未知訂單與確認

請求發送前通過 `begin_order_intent` 綁定精確賬戶產品、client ID、方向、數量和卡片歸屬。確認未受理的 `InvalidOrder`、`Authentication`、`UnsupportedMarket` 或原生明確資金拒絕 `InsufficientFunds` 記錄零成交拒絕並結束本次 Intent，包括本地校驗及 Adapter 按官方協議確認的參數或認證拒絕；Transport、Protocol、Rejected 和 Indeterminate 只要請求可能已經發出，就保留 pending。查詢報錯不能據此清除已有 pending。資金拒絕同時使內存可用保證金失效，等待後臺更新；卡片保留交易所原生錯誤碼和消息並暫停自動交易，手動清倉仍可執行。

獨立 `RepairCoordinator` 每 333ms 掃描 pending。訂單發出至少 4.8 秒後才查詢原 locator，查詢之間至少間隔 4.8 秒；匹配終態或完整成交 ACK 結束原單；Binance Spot 的 WS 零成交終態仍保留 pending，REST 同終態結束原單，正成交 delta 直到權威倉位覆蓋前都保留。查詢、撤單和 requery 不換 ID 重發未知原單。Tick 的 Astro 重調是單獨規則：超過 8 秒時普通最多 2 次、風險減倉最多 12 次，重調使用原數量和新 client ID，並保留舊身份。

跨賬號請求在進程內按 Venue/產品共享 key 限流：Spot/Futures 爲 10/1000ms，Binance Stock 爲 2/1000ms，Gate CrossEx 產品共用 key。風險一次恢復 supersede 卡片舊 pending 並清除 stopTrade/singleLeg；舊身份仍可查詢和記賬，控制面的 active/update 不清除該狀態。

Gate Stock、CrossEx、Bitget Spot/UTA、Aster、Kraken 等產品若只能用 venue order ID 或原生 cloid 查詢，限制必須由 Adapter 暴露爲恢復能力；上層不能把“查不到”解釋爲空倉或未提交。

## 產品訂單線路

Binance Spot 普通訂單使用簽名 WebSocket API `order.place`，Bybit Spot/Futures 使用各自獨立連接的認證 WebSocket Trade API `order.create`；兩者按產品複用連接，建立、認證、ACK 和心跳均有界。訂單發送後斷線返回 `Indeterminate`，保留原始 client ID 且不自動重放；查詢、撤單、未完成訂單和成交歷史仍由各自簽名 REST 路徑完成，詳見[Binance Spot Adapter](./adapters/binance-spot.md)和[Bybit Spot Adapter](./adapters/bybit-spot.md)。

Hyperliquid 沒有獨立 Market wire：每次提交或重試都從 Info `allMids` 讀取最新 mid，並以買入 `mid × 1.1`、賣出 `mid × 0.9` 編碼爲 IOC limit。Binance Portfolio Margin USDⓈ-M 在 `/papi/v1/um/order` 收到數值錯誤 `-4131` 時只按原 `newClientOrderId` 重試一次，並重新計算時間戳和簽名；Classic `/fapi` 與其他錯誤不重試。Hyperliquid 的反向平倉還必須同時滿足全局環境變量 `ARB_HL_CLOSE_ALLOW_REVERSE_POSITION=true`（默認 `false`）和卡片 `disable_hl_reverse_close=false`。

上述訂單線路當前僅有代碼和離線協議測試，尚未以真實賬戶完成 live 下單驗收。

## 時鐘、行情與安全

正常和修復訂單都必須使用有效 source-time BBO、產品 lot/minNotional 和賬戶狀態。每腿行情維護最近 100 個遞增源時間樣本並按間隔自適應 freshness；策略最初 1200ms 不計算，獨立異步 NTP/交易所校準結果超過 2222ms 絕對偏差時停止應用。

憑據只由運行時環境或部署祕密注入，不進入訂單、日誌、測試夾具或文檔。Adapter 不記錄 Secret、Token、私鑰、簽名串或完整簽名 URL；協議錯誤保留最小脫敏上下文。

卡片一鍵清倉使用專用 POST close 命令，不驗證開倉配置；後臺按每腿確認倉位分別執行，繞過自動 stopTrade、對腿未知開倉和開倉資金限制。同腿未知平倉不重複提交，原單查詢/撤單保持原身份。詳見[執行合同](./strategy-consumption.md#手動清倉可用保證金與報錯2026-09-23)。

## 顯式全賬戶清理

交易所頁的「全部平倉並重置」是開發維護例外。它先停止並 join 正常 Tick、333ms 查詢器和賬戶寫入者，再用交易所當前完整訂單、倉位和餘額事實執行一次性 reduce-only 清理，不讀取或恢復本地歷史未決 Intent。本次新提交結果未知仍按本次原 ID 查詢；只有全部產品成功且寫入者退出後才清空包括歷史未決記錄在內的交易狀態並重啓。配置保留，策略停用；失敗保留事實和本次原單，不猜舊卡片歸屬。

## 當前範圍

生產裝配保留 Binance、OKX、Bybit、Bitget、Gate、Hyperliquid、Aster、Kraken 的現有 Spot、Margin、Swap、Futures、Stock 產品能力；當前不啓用幣本位/inverse。真實成交仍取決於權限、餘額、交易所模式和網絡，不以離線測試代替實網驗收。

Gate CrossEx 查詢年齡和重查間隔使用 600ms，其餘產品爲 4.8 秒。

Bybit Futures prepare 保留賬戶模式和手動槓桿設置，移除逐單 REST order/pre-check；普通減倉原本就不走 opening prepare。linear 下單使用 `order.create`，查詢、撤單和歷史繼續 REST；發送後斷線不重放。

## 客戶端訂單身份與參數拒絕

### 生產客戶端訂單 ID（2026-09-22）

正常交易、補倉與顯式清理中的本次新提交均調用 `execution_client_order_id`：11 字節系統隨機數編碼爲 18 位無填充 Base32（ASCII 字母數字），不額外拼接前綴或序號。Domain 的寬字符集用於承載已有外部訂單，不代表各交易所都支持 `-`／`_`。正常執行的恢復、查詢、撤單保留歷史原 ID，不把舊 ID 轉換爲新格式；顯式重置不查詢本地歷史 pending 或非法 ID，只按本次操作保留未知新提交的原 ID。

本次按 ID 的生成、提交和 REST/WS 恢復字段檢查八個邏輯 Venue，確認並修復清理的 `_` 與 Kraken Spot 23 字符超限；沒有實盤發單驗收。官方未明確給出限制的產品保持“未確認”，不聲稱已通過交易所全產品驗證。

| Venue | 官方格式／當前編碼邊界 | 文檔 |
|---|---|---|
| OKX Spot / Cross Margin / Swap | `clOrdId` 最多 32 位字母數字；共用發送前校驗 | [Place order](https://www.okx.com/docs-v5/en/#order-book-trading-trade-post-place-order)、[說明](https://www.okx.com/docs-v5/trick_en/) |
| Kraken Spot / Futures | Spot 自由文本最多 18 位；當前 Adapter 不採用 UUID 特例；Futures 原樣發送 | [Spot ID](https://docs.kraken.com/exchange/guides/general/clordid)、[Futures](https://docs.kraken.com/api-reference/order-management/send-order) |
| Binance Spot / USDⓈ-M / Stock | 現有字段原樣發送；USDⓈ-M 最多 36 位；Stock 特有限制未確認 | [Spot](https://developers.binance.com/en/docs/binance-spot-api-docs/rest-api/trading-endpoints)、[USDⓈ-M](https://developers.binance.com/docs/derivatives/usds-margined-futures/trade/rest-api/New-Order) |
| Bybit Spot / Cross Margin / Futures | 最多 36 位字母數字、連字符、下劃線；原樣發送 | [Place order](https://bybit-exchange.github.io/docs/v5/order/create-order) |
| Bitget Classic / UTA | 當前各路徑原樣發送；UTA 文檔最多 32 位 | [Order management](https://www.bitget.com/docs/catalog/trading/order-management) |
| Gate Spot / Futures / CrossEx / Stock | 標準及 CrossEx 共用 `t-` 前綴、內部 ID 最多 26 位；Stock 原樣發送，特有限制未確認 | [API v4](https://www.gate.com/docs/developers/apiv4/en/)、[CrossEx](https://www.gate.com/docs/developers/crossex/) |
| Hyperliquid Spot / Futures | 現有 Adapter 將內部 ID 確定性映射爲 128 位十六進制 `cloid`；該映射不變 | [Exchange endpoint](https://hyperliquid.gitbook.io/Hyperliquid-docs/for-developers/api/exchange-endpoint) |
| Aster Spot / Futures | 原樣發送；Futures 最多 36 位，Spot 長度限制未確認 | [Spot](https://asterdex.github.io/aster-api-website/spot/spot-account-and-trading-api/)、[Futures](https://asterdex.github.io/aster-api-website/futures-v3/account%26trades/) |

OKX 單單失敗響應既檢查頂層 `code`，也保留 `code=1` 內的 `sCode/sMsg`。官方明確的 `51000` 參數拒絕（HTTP 200–299 或 400）歸爲 `InvalidOrder`，新提交記錄零成交拒絕並立即返回；`50004` 官方說明結果未知，仍保留原 ID，不把所有 `Rejected` 一概視作零成交。已有未決訂單的查詢參數錯誤只說明查詢失敗，不能據此僞造終態、刪除記錄或換 ID 重發。原單確認中的永久查詢錯誤現在直接顯示，不再吞掉並循環等待五分鐘。見 [OKX 錯誤碼](https://www.okx.com/docs-v5/en/#error-code)與[官方 FAQ](https://www.okx.com/en-ar/help/api-faq)。

### 訂單不存在的協議分類（2026-11-12）

查單／撤單時，交易所官方明確的「訂單不存在」答覆由各 Adapter 共享 REST 層映射爲 `OrderExecutionError::OrderNotFound`：Binance `-2013`（HTTP < 500）、Gate `ORDER_NOT_FOUND`（HTTP 4xx，408/429 除外；標準 API 與 CrossEx 共用同一映射）、Hyperliquid `orderStatus` 返回 `unknownOid`。OKX、Bybit、Bitget、Kraken、Aster 尚未覈實官方含義，仍保留原分類。單次答覆不結清訂單；結清條件見[策略消費與執行合同](strategy-consumption.md)。

### 確定參數／認證錯誤的協議分類（2026-09-22）

以下分類由各 Adapter 的共享 REST 層完成，賬戶讀取與訂單提交／恢復複用同一分類；不在 Engine 按交易所錯誤碼分支。明確參數錯誤映射爲 `InvalidOrder`／`InvalidRequest`，認證錯誤映射爲 `Authentication`。這些錯誤用於讀取時立即報告；只有**本次新提交**明確未受理才能結束本次 Intent，正常執行中的查詢報錯絕不代表歷史原單終態。

| 協議 | 參數錯誤 | 認證錯誤 | 官方依據 |
|---|---|---|---|
| OKX 執行 REST | `51000` | 本次未擴展 | [錯誤碼](https://www.okx.com/docs-v5/en/#error-code) |
| Bybit V5（Spot／Margin／Futures 共用） | `10001`、`10029` | `10003`、`10004`、`10005` | [V5 errors](https://bybit-exchange.github.io/docs/v5/error) |
| Bitget Classic／UTA 共用 REST | `40017`、`40034`、`25100`、`25200` | `40001`、`40002`、`40003`、`40006`、`40009` | [UTA REST errors](https://www.bitget.com/docs/uta/error-code/restapi) |
| Kraken Spot（賬戶／訂單／歷史共用） | `EGeneral:Invalid arguments`（含冒號參數後綴）、`ETrade:Invalid request` | `EAPI:Invalid key`、`EAPI:Invalid signature`、`EGeneral:Permission denied`、`EAccount:Invalid permissions` | [Spot errors](https://docs.kraken.com/exchange/guides/general/errors) |

只分類上述明確錯誤；限流、服務故障、時間窗口／nonce、未知錯誤和衝突的 HTTP 服務故障狀態保留現有處理。Kraken 多錯誤信封含任一未分類錯誤時不推斷未受理。REST 錯誤分類不改變 WS 訂單事實解析；Binance、Aster、Gate、Hyperliquid 及 Kraken Futures 本次未改響應語義，靜態橫向檢查不等於全部協議錯誤已分類或實盤驗證。
