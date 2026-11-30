# Astro v1.8.16：Gate、Gate CrossEx、HTX、MEXC、KuCoin、Backpack

返回[總入口](README.md)。

本文只記錄發佈包 `SourceCode/astro/releases/v1.8.16/extracted/astro-core/src/` 中其他 CEX 的靜態下單分支。輸入是 V8 `.jsc` 字節碼；`函數 @偏移` 是函數內字節碼偏移。這裏的 `TradeData`、pending order 和數據庫記錄是 Astro 的下單前登記/恢復狀態，不是 arbitern 的生產合同。

## 共用的登記與確認邊界

各交易函數通常按幣對配置取腿的 `stepSize`；SR/FR 且當前腿標的等於 `raname`/`rbname` 時改用對應的 `raStepSize`/`rbStepSize`。隨後各函數調用 `calcPrecision`，但零結果的回退取決於產品分支：部分現貨路徑在 `spotStepSize` 上重算，仍爲零時回退原步長，不能概括爲所有函數統一直接返回。Gate future、HTX future 和 MEXC future 還把合約張數換算爲交易所的 contract/volume 單位。`reOrderTimes` 爲真時，函數先把 `TradeData[pairId]` 換成新 `Map`，然後給新請求登記；初次下單的 descriptor `times` 爲 1，重試調用會保留其重試計數字段。

可觀察的共同順序是：

```text
quantize/convert quantity
  -> TradeData.orders[clientId] = pairId
  -> TradeData[pairId][clientId] = {open, size, isBuyEx, reOrderCallback, times}
  -> addPendingOrder({coin, symbol, pairId, reqId, open, size, isBuyEx, ...})
  -> checkOrderStatus(exchange, isSpot, {id: clientId, symbol, ...})
  -> db.queries.addOrder(...)
  -> send REST/WebSocket request
```

`trade/order-check::startOrderCheck @0–39` 每 333ms 驅動一次普通訂單隊列；單項檢查在 `checkOrderStatus` 匹配到 `TradeData.orders` 後才繼續。已識別的完成/終止處理會刪除全局 `TradeData.orders`、配對 Map 的 client ID 和 pending 記錄；HTTP 發出後但狀態未知的請求繼續留給檢查器。各交易函數本身通常只把 HTTP 接受或失敗寫入日誌/告警，不把 HTTP 202/200 當成交。

Gate、HTX（僅 SELL）、MEXC、KuCoin 和 Backpack 的現貨路徑都有小額尾單分支，但閾值按模塊分別是 `spotPrice * quantizedQuantity < 1.5`（Gate @1256–1402）和 `< 5.5`（HTX @949–1066、MEXC @927–1073、KuCoin @917–1052、Backpack @951–1105）；閾值未命中時再檢查 `quantizedQuantity > requestedQuantity` 且 `floatEqual` 不成立，滿足則轉人工/機器人處理。Gate 的 `tmpSpotSellTail` 還參與步長重算。這些是靜態代碼中的閾值，不代表交易所的統一最小名義價值。

## Gate 普通：`gateSpotTrade` 與 `gateFutureTrade`

### 產品和數量

`startGateTrade @0–1017` 按活動策略收集 Gate 現貨與期貨腿，並在啓動階段調用 `setCoinLeverage`。現貨下單函數爲 `gateSpotTrade @0–2225`；期貨下單函數的函數內偏移爲 `gateFutureTrade @0–2066`（異步恢復點 @1569）。期貨路徑從 `global.futureUnit['gate-'+coin]` 讀取合約單位；缺少 step 或 futureUnit 直接返回。

Gate 合約名統一通過 `toGateFutureContract @0–88` 處理：已經是 Gate 合約格式的名稱原樣保留，否則將末尾的 `USDT$` 替換爲 `_USDT`。數量經過 `calcPrecision`，然後按 `contractSize` 與 `futureUnit` 換算；最終由 `toGateSizeString @0–48` 以最多 10 位小數輸出並去掉尾隨零。Delivery 與永續使用同一 future 函數，HTTP 路徑由 delivery 判定選擇：

```text
path = /api/v4/ + (isDelivery ? delivery : futures) + /usdt/orders
```

這裏的 `isDelivery` 是函數從幣對/市場標識得到的分支（@166–187），不是根據 API 響應猜測。

### 現貨請求

現貨從 `coin` 取 `name` 和 `rate`（@92–127），SR/FR 可按異幣腿覆蓋 step。`spotMarginType` 只允許 `cross` 或 `isolated` 的選項函數 `getGateSpotOrderOptions @0–61`；非這兩種值返回空對象。請求對象由 `gateSpotTrade @1446–1552` 構造，boilerplate 固定爲 market order + IOC：

```text
{
  type: market,
  time_in_force: ioc,
  text: clientId,
  currency_pair: coin.replace("USDT", "_USDT"),
  side: BUY/SELL -> lower-case,
  amount: String(amount),
  ...getGateSpotOrderOptions(spotMarginType, isBuyEx)
}
```

這裏 `precisionQty` 先按 step 量化（零結果在 `spotStepSize` 上重算，仍爲零時回退原 step）；BUY 的 `amount = toSafeNumber(precisionQty * spotPrice * multiplier, 2)`，SELL 的 `amount = precisionQty * rate`。`multiplier` 默認 `1.0016`，FS 或現貨保證金 `cross/isolated` 爲 `0.9998`，SF/SR 恢復爲 `1.0016`。該輔助對象按 `cross`/`isolated` 及買入腿佈置賬戶字段；函數隨後在 @1566–1614 記錄 `account`、`auto_borrow`、`auto_repay`，說明保證金借入/歸還屬於 Gate 現貨選項，而不是另一套 FS 策略。簽名是 `gateSign(POST, body, API_SECRET)`，請求爲 `POST /api/v4/spot/orders`（@1403–1788）。HTTP 201 且 `data` 存在才記錄成功（@1822–1926）；失敗/異常只發 `FS_WARNING`，不宣稱成交（@1931–2225）。

### 期貨/交割請求

方向 `side` 直接轉小寫；當輸入 `side === SELL` 時數量字符串取負值，再經過 Gate 格式化（@1320–1353）。`reduceOnly` 由函數入參原樣寫爲布爾值（@1357–1376），沒有額外的開平編碼或 position-side 字段：

```text
{
  text: clientId,
  contract: toGateFutureContract(coin),
  side: side.toLowerCase(),
  size: toGateSizeString(side == SELL ? -contractQty : contractQty),
  reduce_only: Boolean(reduceOnly),
  price: "0",
  tif: "ioc",
  type: "market"
}
```

簽名請求使用 `GATE_FUTURE_DECIMAL_HEADERS` 與 `X-Gate-Channel-Id`，HTTP 201 且 `data` 存在才記爲接受（@1589–1675）；風險限制錯誤 `RISK_LIMIT_EXCEEDED` 會調用 `reOrderCallback`（@1927–2026），其他錯誤只告警。Accept 仍不是 fill；成交和終止由普通 333ms 檢查器/私有事實確認。

## Gate CrossEx

### 別名和市場路由

`utils/gate-crossex::GATE_CROSSEX_CONFIG` 在模塊初始化 @101–288 精確創建七個 key：

```text
gc-binance, gc-okx, gc-gate, gc-bybit, gc-kraken, gc-hl, gc-deribit
```

`isGateCrossEx @0–30` 只是 `Object.prototype.hasOwnProperty(GATE_CROSSEX_CONFIG, exchange)`；它不是“該賬戶、該幣種、該市場都可交易”的能力證明。`assertGateCrossExMarket @0–74` 還要按配置的 `spot`/`future` 布爾值檢查產品類型。已展開的路由配置爲：

| Alias | Spot | Future | Spot quote | Future quote |
|---|---:|---:|---|---|
| `gc-binance` | yes | yes | USDT | USDT |
| `gc-okx` | yes | yes | USDT | USDT |
| `gc-gate` | yes | yes | USDT | USDT |
| `gc-bybit` | yes | yes | USDT | USDT |
| `gc-kraken` | no | yes | — | USD |
| `gc-hl` | no | yes | — | USDC |
| `gc-deribit` | yes | yes | USDT | USDC |

`shouldStartGateCrossEx @0–184` 掃描策略兩腿，只要 `buyEx` 或 `sellEx` 是上述 key 就啓動模塊。`startGateCrossExTrade @0–823` 構造合約初始化用的 alias 集合：FS 時不把 sellEx（B 腿爲 Spot）放進 dual-mode/槓桿初始化集合；這不會禁止 FS 的 Spot 下單。隨後再啓動私有監視器。

交叉市場標識由 `toGateCrossExSymbol @0–115` 生成：先以配置的 `exchangeType`、`SPOT|FUTURE` 和解析出的 base/quote 組合；格式爲：

```text
<exchangeType>_<SPOT|FUTURE>_<base>_<quote>
```

`parseGateCrossExSymbol` 反向解析並返回 exchange、exchangeType、businessType、isSpot、base、quote。Quote 使用 spotQuote 或 futureQuote；當 quote 是 `USDT` 時保留交易所配置的另一 quote 規則。不能僅憑 `gc-*` 名稱推斷具體產品清單或賬戶權限。

### 下單和方向

`gateCrossExTrade @0–1827` 計算兩腿對應 step；SR/FR 走 `raStepSize`/`rbStepSize`，`getStepSize @0–155` 在現貨尾單場景可進一步採用 `spotStepSize`。缺失或非有限 step 時返回；`calcPrecision` 得到零時回退到 step。之後先將量化數量乘以該腿 `rate` 並保留 12 位；若爲 Spot BUY，再乘 `spotPrice` 和費率補償並作爲 quote 金額，Spot SELL 和 Future 則保留爲 base/contract 數量。Spot BUY 的補償爲 `type === FS` 的 `0.9998`，其他類型爲 `1.0016`（@411–539）。

client ID 使用 `createGateCrossExOrderText @0–17` 的 `t-gcx-` 前綴，規範化爲 trim/lowercase 且必須匹配允許格式。訂單登記 descriptor 除共用字段外還保存 `exchange`、`type`、`crossSymbol`、`side`（@848–957）。

`buildGateCrossExOrderBody @0–128` 先從 boilerplate 固定填入 market order + IOC，再輸出 `{text, symbol, side}`：

```text
if isSpot:
  side == BUY ? quote_qty = String(quoteQty) : qty = String(qty)
else:
  qty = String(qty)
  reduce_only = Boolean(reduceOnly)
  position_side = getGateCrossExPositionSide(side, reduceOnly)
```

`getGateCrossExPositionSide @0–96` 的映射是：普通模式 BUY→LONG、SELL→SHORT；`reduceOnly=true` 時 BUY→SHORT、SELL→LONG。請求通過 `gateCrossExPlaceOrder` 發到 `/api/v4/crossex/orders`（API helper @817–854）。HTTP 202 且 `data.order_id` 存在纔算 accepted；隨後 @1339–1377 安排 6000ms 後的單項檢查並 `unref` 定時器。accepted 不等於 filled。

### CrossEx 失敗和恢復

400–500 之間但不等於 408 的響應在 `gateCrossExTrade @1607–1805` 嘗試從數據庫恢復訂單上下文；可恢復時置 `retryAllowed=true`、刪除內存 Map/pending，然後交給普通 `checkOrderStatus`；否則保留檢查路徑。私有監視器的 `gate-crossex-order-handler::clearLiveOrder @0–54` 會同時刪除全局/配對訂單 Map 和 pending；`handleGateCrossExOrderPayload @0–930` 只對匹配上下文、有效狀態和可驗證成交執行 `casFillOrder`/倉位更新，重複事件返回 duplicate。

`gate-crossex-recovery` 模塊初始化 @46–72 的常量爲：初次檢查 8 次、撤單嘗試 8 次、撤單後檢查 8 次、撤單後找不到 5 次、初始延遲 600ms、最大延遲 5000ms。`nextDelay @15–34` 讀取 `INITIAL_DELAY_MS=600`、`MAX_DELAY_MS=5000`，按指數退避再封頂 5000ms；`decideGateCrossExRecovery @0–324` 按上述計數返回 REQUEUE、CANCEL 或 STOP。該 600ms/5s 邏輯是 CrossEx 私有恢復器，不能解釋成普通訂單檢查器的 333ms，也不能把普通 `order-check` 中的 4800ms 常量替換成 CrossEx 專用延遲。

## HTX

### Spot：`htxSpotTrade @0–1181`

`startHtxSpotTrade @0–938` 只爲策略中 `buyEx`/`sellEx` 包含 `htx` 且產品可用的 SF/SR/FS/FR 路由啓動現貨 WebSocket。下單數量先取 `stepSize`，SR/FR 對應腿可取 `raStepSize`/`rbStepSize`，並執行現貨 tail 的 `spotStepSize` 處理（@35–223）。`calcPrecision` 爲零時先用 `spotStepSize` 重算，仍爲零則回退原 step；BUY 的 `amount = toSafeNumber(quantity * spotPrice * 1.0016, 2)`，SELL 的 `amount = quantity`。當前 BUY 且 FS 時方向內部標誌改爲買入（@627–673），便於掛回現貨腿。

client ID 是 `API_BROKER_CODE-htx-s-<symbol 去掉 USDT>-UUID`，過長時用短 UUID fallback（@452–590）。登記與 `checkOrderStatus('htx', true, {id, symbol})` 在 @590–936。賣出小額分支在 @939–1066。

正常請求通過已認證的 HTX WebSocket 發送：

```text
{
  ch: "create-order",
  params: {
    "account-id": htxSpotID,
    symbol: symbol.toLowerCase(),
    type: side == BUY ? "buy-market" : "sell-market",
    amount: String(quantity),
    source: "spot-api",
    "client-order-id": clientId
  }
}
```

字段和 `ws.send(JSON.stringify(...))` 位於 @1068–1180。靜態函數只在 WS 發出後交給 HTX order monitor/普通檢查確認；連接錯誤和重連由 `reconnectWebsocket` 管理，不能視爲訂單拒絕。

### Future：`htxFutureTrade @0–1029`

futureUnit 從 `global.futureUnit['htx-'+symbol]` 取（@207–316），數量轉爲 volume 並量化；client ID 是時間戳+遞增計數器的 HTX future 形式（@393–504）。登記、pending 和 `checkOrderStatus('htx', false, {id, symbol})` 在 @505–847。

方向和持倉字段不是數字編碼：普通模式 BUY→`long`、SELL→`short`；`reduceOnly=true` 反轉爲 BUY→`short`、SELL→`long`（@851–888）。請求在 @891–1028：

```text
{
  data: {
    contract_code: symbol.replace("USDT", "-USDT"),
    margin_mode: "cross",
    position_side: mapped long/short,
    side: side.toLowerCase(),
    type: "market",
    volume: String(volume),
    client_order_id: clientId,
    reduce_only: reduceOnly ? 1 : 0,
    channel_code: API_BROKER_CODE
  }
}
```

此路徑使用 HTX trade WebSocket；ACK、成交和重連分別由 WS order monitor、`checkOrderStatus` 和 socket lifecycle 處理。

## MEXC

### Spot：`mexcSpotTrade @0–1794`

`startMexcTrade @0–716` 根據 `aPairAvailable`/`bPairAvailable` 過濾 SF/SR/FS/FR。數量按 step、SR/FR 異幣腿 step 和 spotStepSize 計算（@57–321）；現貨 BUY 與 SELL 都以 base quantity 發送，`calcPrecision` 爲零時先用 `spotStepSize` 重算，仍爲零纔回退原 step。client ID 爲 `mexc-<symbol 去掉 USDT>-UUID`，過長時 fallback（@493–671）；descriptor/pending/DB 在 @753–1007。

正常 REST 請求爲 `/api/v3/order`（@1074–1413），字段爲：

```text
{
  symbol: encodeURIComponent(symbol),
  side: side.toUpperCase(),
  type: 'MARKET',
  newClientOrderId: clientId,
  timestamp,
  quantity: String(quantity)
}
```

查詢參數按 key 排序後 HMAC-SHA256 簽名；HTTP 200 且 response.data truthy 才記錄 success（@1447–1561），否則發 `FS_WARNING`。字節碼未在該函數的失敗分支中直接刪除 TradeData/pending，後續統一訂單檢查/清理負責確認與回收。現貨 `spotPrice * quantizedQuantity < 5.5` 直接走小額人工分支；否則在 `quantizedQuantity > requestedQuantity` 且 `floatEqual` 不成立時走該分支（@927–1073）。

### Future：`mexcFutureTrade @0–1712`

futureUnit 從 `global.futureUnit['mexc-'+symbol]` 讀取（@263–352），`calcPrecision` 後以 `toSafeInt(quantity / futureUnit)` 得到整數 `vol`（@352–400）。client ID、登記和 DB 在 @638–1007。MEXC 的方向編碼是唯一的數字側碼：

```text
reduceOnly=false: BUY -> 1, SELL -> 3
reduceOnly=true:  BUY -> 2, SELL -> 4
```

映射位於 @594–638。請求是 `/api/v1/private/order/create`，body 固定還包括 `price: 0`、`type: 5`、`openType: 2`，並使用 `symbol` 把 `USDT` 換成 `_USDT`、`vol` 和 `side`（@1007–1273）；HMAC 參數簽名後 POST。HTTP 200 且 `data.success === true` 才記錄成功（@1307–1435），失敗只告警，實際成交仍由訂單監視確認。

## KuCoin

### Spot：`kucoinSpotTrade @0–1962`

`startKucoinTrade @0–399` 僅爲配置中的 KuCoin 可用腿啓動，現貨數量在 @54–272 按 step/spotStepSize 量化，SR/FR 可換 ra/rb step；BUY 與 SELL 都以 base quantity 發送，零結果按 spotStepSize/原 step 回退。client ID 爲 `kcs-<symbol 去掉 USDT>-UUID`（@472–610）；descriptor、pending 與 `db.queries.addOrder` 在 @732–906。`spotPrice * quantizedQuantity < 5.5` 直接走小額尾單分支；否則在 `quantizedQuantity > requestedQuantity` 且 `floatEqual` 不成立時走該分支（@917–1052）。

正常 POST `/api/v1/orders`（@1053–1543）的 JSON 爲：

```text
{
  clientOid: clientId,
  type: "market",
  symbol: symbol.replace("USDT", "-USDT"),
  side: side.toLowerCase(),
  size: String(quantity)
}
```

函數以 `response.data.code === "200000"` 且嵌套 `data.orderId` 爲 accepted，並把 `orderId -> clientOid` 放入 `TradeData.kucoinExOrderIds`（@1582–1663）。這是交易所訂單 ID 的關聯，不是成交事實；失敗路徑只告警。

### Future：`kucoinFutureTrade @0–1777`

future 數量按 step 和 `calcPrecision` 計算；client ID 爲 `kcf-<symbol 去掉 USDT>-UUID`（@405–537），descriptor、pending、DB 在 @537–784。方向/持倉字段使用字符串：普通 BUY→LONG、SELL→SHORT；`reduceOnly=true` 反轉；`positionSide` 映射位於 @786–830。請求 `POST https://api-futures.kucoin.com/api/v1/orders` 的 body 在 @852–981：

```text
{
  clientOid: clientId,
  type: "market",
  side: side.toLowerCase(),
  symbol: symbol.replace("USDT", "USDTM"),
  leverage,
  qty: String(quantity),
  positionSide: mapped LONG/SHORT,
  marginMode: global.KUCOIN_CROSS_MODE[symbol] === true ? "CROSS" : "ISOLATED",
  reduceOnly: Boolean(reduceOnly)
}
```

HTTP response 要求 `data.code === "200000"` 和嵌套 `data.data.orderId`，再把該 order ID 登記到 `kucoinExOrderIds`（@1416–1530）。

## Backpack（內部標識 `bp`）

`startBpTrade @0–209` 先按策略中 `bp` 的 Spot/Future 可用腿啓動。統一函數 `bpTrade @0–1702` 的 `linear` 參數區分 Future 與 Spot；`bpFutureTrade @0–90` 和 `bpSpotTrade @0–76` 只是 wrapper。Spot 數量按 `spotStepSize`，Future 及 SR/FR 按對應 step；Spot 的 `quantity` 是 base quantity，Future 的 `quantity` 是 contract quantity，均不轉換爲 quote 金額；`reOrderTimes` 清空配對 Map，client ID 由全局遞增 counter 生成並登記（@524–635）。方向和數量的產品分支在 @639–721：Future 取 linear，FS 的現貨腿 BUY 有額外反轉邏輯。

REST body 在 @1105–1237：

```text
{
  clientId: parseInt(counter),
  orderType: "Market",
  side: side == BUY ? "Bid" : "Ask",
  symbol: linear ? symbol.replace("USDT", "_USDC_PERP")
                 : symbol.replace("USDT", "_USDC"),
  quantity: String(quantity),
  reduceOnly: Boolean(reduceOnly)
}
```

簽名內容固定包含 `instruction=orderExecute`、timestamp 與 `window=5000`，請求爲 `POST https://api.backpack.exchange/api/v1/order`（@1247–1379）。HTTP 200 且 `data` truthy 才記錄 success（@1418–1507）；失敗和異常只發 FS warning，字節碼未顯示 ACK 即成交或直接清除訂單登記。

## 不能從這些模塊推出的結論

- 交易函數中的 `HTTP 201/202/200`、WebSocket send 或 `data.success` 只表示請求被接受/發送；成交、部分成交、終止與重複事件由 order monitor、`checkOrderStatus` 或私有賬戶事實處理。
- `gc-*` 只表示 CrossEx 路由 key；產品支持仍受 `assertGateCrossExMarket`、instrument 配置、賬戶初始化和可用市場約束。
- 5.5 是 Astro 小額尾單人工處理閾值；它不是各交易所的統一 minNotional 證明。
- 未在這些下單函數中觀察到 `clearTimes` 字段或全局“輪數清零”動作；觀察到的是 `reOrderTimes` 重建配對 Map 和 descriptor `times` 計數。
