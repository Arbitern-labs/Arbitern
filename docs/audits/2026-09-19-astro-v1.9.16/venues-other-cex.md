# Astro v1.9.16 其他 CEX 下單靜態審計

返回[本批報告入口](README.md)。

本文記錄發佈包 `SourceCode/astro/releases/v1.9.16/extracted/astro-core/src/` 中 Gate、Gate CrossEx、HTX、MEXC、KuCoin 和 Backpack 的靜態下單分支。證據是本次 v1.9.16 的 V8 `.jsc` readable/raw dump 和對象常量；沒有啓動交易模塊、訪問賬戶或聯網下單。文中的 `@N` 是函數內字節碼偏移，不是 readable 文件行號。`TradeData`、pending order、數據庫登記和模塊外 monitor 屬於 Astro 的歷史實現，不是 arbitern 的生產合同。

## 共用的登記與確認邊界

這些交易函數通常先讀取產品步長。SR/FR 且當前腿標的等於 `raname`/`rbname` 時，會把步長切換爲 `raStepSize`/`rbStepSize`；隨後調用 `calcPrecision`。現貨路徑的零結果回退到 `spotStepSize` 或原步長取決於具體模塊，不能概括爲所有 venue 都直接返回。Gate、HTX、MEXC future 還把量化後的邏輯數量換成合約張數或 volume。

從各模塊可觀察到的登記順序是：

```text
quantize/convert quantity
  -> TradeData.orders[clientId] = pairId
  -> TradeData[pairId][clientId] = order descriptor
  -> addPendingOrder(...)
  -> checkOrderStatus(exchange, isSpot, ...)
  -> db.queries.addOrder(...)
  -> send REST/WebSocket request
```

登記、請求 ACK 和成交確認是三個不同層次。HTTP 200/201、Gate CrossEx 的接受響應、WebSocket `send` 或 `data.success` 只能證明模塊接受或發出了請求；成交、部分成交、終止和重複事件仍由 order monitor、共享查單或私有賬戶事實處理。

這些現貨路徑存在小額尾單分支：Gate 使用 `spotPrice * quantizedQuantity < 1.5`（`gateSpotTrade @1246–1402`），HTX 使用 `< 5.5`（`htxSpotTrade @949–1073`），MEXC 使用 `< 5.5`（`mexcSpotTrade @931–1078`），KuCoin 使用 `< 5.5`（`kucoinSpotTrade @910–1057`），Backpack 使用 `< 5.5`（`bpTrade` 的約 `@968` 起）。這些是 Astro 模塊內的處理閾值，不是各交易所統一的最小名義價值證明。

## Gate 普通：`gateSpotTrade` 與 `gateFutureTrade`

### 現貨

`startGateTrade` 的函數範圍爲 `@0–1017`；現貨路徑是 `gateSpotTrade @0–2225`（模塊 readable 行約 `1232`）。現貨步長、Spot 步長和 SR/FR 的腿覆蓋在 `@138–321`，`calcPrecision` 及零值回退在 `@388–451`。代碼讀取 `spotPrice`，並以交易類型、FS 或保證金模式選擇數量補償係數：普通值爲 `1.0016`，FS 或 `cross/isolated` 分支爲 `0.9998`（`@524–612`）。

請求前先構造並登記 `t-gts-` client id（`@731–1165`），然後執行小額尾單判斷。正常請求爲 `POST /api/v4/spot/orders`（`@1407` 起）。量化後的 `r8` 在該請求前分成兩種 amount：BUY 爲 `toSafeNumber(spotPrice * r8 * multiplier, 2)` 的 quote 金額，SELL 爲 `rate * r8` 的 base 金額（計算在 `@551–600`，對象寫入在 `@1504–1509`）。字段包括：

```json
{
  "type": "market",
  "time_in_force": "ioc",
  "text": "clientId",
  "currency_pair": "COIN_USDT",
  "side": "buy|sell",
  "amount": "BUY quote amount | SELL base amount"
}
```

Gate 的現貨輔助選項在 `@1525–1614` 生成，可能加入 `account`、`auto_borrow` 和 `auto_repay`；它們由 `spotMarginType` 與方向決定，屬於 Gate 請求字段。HTTP `status === 201` 且存在響應 `data` 才記錄請求成功（`@1845–1934`）。該成功分支沒有把響應當作 fill。

### Future

`gateFutureTrade @0–2066` 從 `global['gate-' + coin]` 讀取 `futureUnit`（`@410–431`），並在 `@523–606` 結合 `contractSize`、`futureUnit` 和安全數值轉換生成合約量。client id 前綴爲 `t-gtf-`（`@757` 附近），隨後登記 pending/order 事實。Gate delivery 與 perpetual 仍由同一函數處理，路徑按產品類型選擇 `/api/v4/delivery/usdt/orders` 或 `/api/v4/futures/usdt/orders`（`@1207–1229`）。

訂單 body 的核心字段在 `@1274–1376`：

```json
{
  "text": "clientId",
  "contract": "...",
  "side": "buy|sell",
  "size": "signed contract quantity",
  "reduce_only": true,
  "price": "0",
  "tif": "ioc",
  "type": "market"
}
```

SELL 的 `size` 以負值寫入，`reduce_only` 由函數入參傳遞。響應成功只代表 Gate 接受請求；`RISK_LIMIT_EXCEEDED` 會進入模塊自己的 `reOrderCallback` 風險限制分支（約 `@1964`），不能解釋爲通用下單重試合同。

## Gate CrossEx

### 路由別名與產品限制

v1.9.16 的 `utils/gate-crossex` 初始化了以下 8 個路由 key：

```text
gc-binance, gc-okx, gc-gate, gc-bybit,
gc-kraken, gc-hl, gc-deribit, gc-lighter
```

對應配置可展開爲：

| Alias | Spot | Future | Spot quote | Future quote |
|---|---:|---:|---|---|
| `gc-binance` | yes | yes | USDT | USDT |
| `gc-okx` | yes | yes | USDT | USDT |
| `gc-gate` | yes | yes | USDT | USDT |
| `gc-bybit` | yes | yes | USDT | USDT |
| `gc-kraken` | no | yes | — | USD |
| `gc-hl` | no | yes | — | USDC |
| `gc-deribit` | yes | yes | USDT | USDC |
| `gc-lighter` | no | yes | — | USDC |

`isGateCrossEx` 只判斷 alias 是否在該配置中；實際產品還要經過 `assertGateCrossExMarket`、instrument、賬戶初始化和 dual-mode 條件。`shouldStartGateCrossEx`、`startGateCrossExTrade` 會按策略兩腿收集所需 alias；FS 的現貨腿不應被當作 future 初始化，但仍能進入 CrossEx Spot 路由。

交叉市場標識由 `toGateCrossExSymbol @0–115` 組合 exchange type、`SPOT|FUTURE`、base 和 quote；反向解析由 `parseGateCrossExSymbol` 完成。不能只根據 `gc-*` 名稱推斷某個幣種或賬戶一定可交易。

### 數量、方向和請求

`gateCrossExTrade` 使用 `getStepSize @0–153` 讀取對應腿步長，SR/FR 使用對應的 `raStepSize`/`rbStepSize`。量化後按腿的 rate 歸一化；Spot BUY 再結合 `spotPrice` 和補償係數轉成 quote 數量，Spot SELL 和 Future 保留爲數量。`buildGateCrossExOrderBody @0–164` 的固定對象常量爲 market order + IOC，方向和數量字段按產品類型分支：

```text
if isSpot:
    BUY  -> quote_qty = quote amount
    SELL -> qty = base amount
else:
    qty = contract/base amount
    reduce_only = Boolean(reduceOnly)
    position_side = getGateCrossExPositionSide(side, reduceOnly)

position side:
    normal BUY  -> LONG       normal SELL -> SHORT
    reduce BUY  -> SHORT      reduce SELL -> LONG
```

訂單 text 使用 `t-gcx-` 前綴，並在發送前規範化爲小寫受限格式。Gate CrossEx API helper 的下單端點爲 `POST /api/v4/crossex/orders`；查詢和撤單使用 `/api/v4/crossex/orders/` 路徑。訂單接受、私有 monitor、恢復和最終成交分別由不同模塊處理，接受響應不能被寫成 fill 或倉位事實。

v1.9.16 的 CrossEx body 對 Hyperliquid future symbol 前綴 `HYPERLIQUID_FUTURE_` 有一個窄例外：該分支省略 `reduce_only`；不能把這個例外推廣到其他 future alias。普通 future 仍寫 `position_side` 和 `reduce_only`。

## HTX

### Spot：`htxSpotTrade @0–1184`

步長讀取在 `@60–97`，SR/FR 腿覆蓋在 `@132–225`，精度計算和零值回退在 `@262–314`。`tmpSpotSellTail` 會先被消費；BUY 的數量按 `toSafeNumber(quantity * spotPrice * 1.0016, 2)` 形成，SELL 使用 base quantity（`@315–378`）。client id 形如 `API_BROKER_CODE-htx-s-<symbol 去掉 USDT>-UUID`（`@492–548`），登記和 `checkOrderStatus` 位於 `@593–939`，隨後執行 `< 5.5` 的 SELL 尾單處理。

正常請求走已認證 HTX trade WebSocket；body 位於 `@1071–1148`：

```json
{
  "account-id": "htxSpotID",
  "symbol": "symbol.toLowerCase()",
  "type": "buy-market|sell-market",
  "amount": "quantity",
  "client-order-id": "clientId",
  "source": "spot-api"
}
```

`ws.send` 在 `@1151–1184`。該發送動作不是成交確認。

### Future：`htxFutureTrade @0–1029`

步長和 SR/FR 覆蓋在 `@36–170`，從 `global['htx-' + symbol]` 取 `futureUnit`（`@207–237`），再在 `@272–316` 用 `toSafeInt(qty / futureUnit)` 生成 volume。client id 是時間戳和計數器組合的 HTX future 形式（`@430–504`），登記在 `@505–847`。

持倉方向爲普通 BUY→`long`、SELL→`short`；`reduceOnly` 時反向（`@849–891`）。WebSocket data body（`@891–1028`）包括 `contract_code`（把 `USDT` 換成 `-USDT`）、`position_side`、小寫 `side`、`volume`、`client_order_id`、`reduce_only: 1|0`、`channel_code: API_BROKER_CODE` 和 cross margin 模式。ACK 仍由 order monitor/查單與私有事實繼續確認。

## MEXC

### Spot：`mexcSpotTrade @0–1797`

基礎步長和 spot step 位於 `@86–127`，SR/FR 覆蓋在 `@166–273`，`calcPrecision` 和零值回退在 `@324–405`。client id 爲 `mexc-<symbol 去掉 USDT>-UUID`（`@538–632`），登記在 `@634–931`；`spotPrice * quantity < 5.5` 的尾單邏輯位於 `@931–1078`。

正常 REST 請求從 `/api/v3/order` 分支開始（`@1078` 起），請求字段包括：

```json
{
  "symbol": "encoded symbol",
  "side": "BUY|SELL",
  "type": "MARKET",
  "newClientOrderId": "clientId",
  "timestamp": "...",
  "quantity": "base quantity"
}
```

字段寫入在 `@1097–1156`，排序 query 的 HMAC-SHA256 在 `@1160–1291`。HTTP 200 和響應 `data` 的檢查在約 `@1467`，僅表示請求被接受。

### Future：`mexcFutureTrade @0–1797`

該函數從 `global['mexc-' + symbol]` 讀取 `futureUnit`（`@263–303`），在 `@352–400` 量化並轉換爲整數 volume；零 volume 在 `@401–490` 直接結束。reduce/open 方向採用 MEXC 數字 side：

```text
reduceOnly=false: BUY -> 1, SELL -> 3
reduceOnly=true:  BUY -> 2, SELL -> 4
```

映射位於 `@598–638`，client id 使用 `mxf-` 前綴（約 `@680`），登記在 `@762–1007`。請求 endpoint 是 `/api/v1/private/order/create`（`@1028` 起），symbol 把 `USDT` 轉成 `_USDT`，body 包括 `price: 0`、`vol`、數字 `side`、`type: 5`、`openType: 2` 和 `externalOid`。簽名認證使用 `ApiKey`、`Request-Time`、`Signature` 和 source 頭。readable 分支以 HTTP 200 及 `data.success` 檢查接受結果；沒有把它當作成交。

## KuCoin

### Spot：`kucoinSpotTrade @0–1965`

步長在 `@83–124`，SR/FR 腿覆蓋在 `@163–270`，精度和零值回退在 `@321–402`。client id 爲 `kcs-<symbol 去掉 USDT>-UUID`（約 `@517`），登記在 `@613–910`；`spotPrice * quantity < 5.5` 的尾單邏輯在 `@910–1057`。Spot BUY 和 SELL 都以 base quantity 下單。

請求爲 `POST https://api.kucoin.com/api/v1/orders`（`@1057` 起），body 核心字段如下：

```json
{
  "clientOid": "clientId",
  "type": "market",
  "symbol": "COIN-USDT",
  "side": "buy|sell",
  "size": "base quantity"
}
```

字段構造在 `@1079–1146`。響應需要 `data.code === "200000"` 且有嵌套 `data.orderId`（`@1594–1654`）；訂單 id 與本地 client id 的映射不是成交事實。

### Future：`kucoinFutureTrade @0–1965`

步長和 SR/FR 覆蓋在 `@57–209`，精度在 `@260` 附近，槓桿由 `getLegLeverage` 取得（`@318–347`）。client id 使用 `kcf-`（約 `@493`），登記在 `@587–805`。普通 BUY→`LONG`、SELL→`SHORT`，reduce-only 時反向（`@807–851`）。

請求爲 `POST https://api-futures.kucoin.com/api/v1/orders`（`@851` 起），symbol 把 `USDT` 換成 `USDTM`，body 包括：

```json
{
  "clientOid": "clientId",
  "type": "market",
  "side": "buy|sell",
  "symbol": "COINUSDTM",
  "leverage": "leg leverage",
  "qty": "quantity",
  "positionSide": "LONG|SHORT",
  "marginMode": "CROSS|ISOLATED",
  "reduceOnly": true
}
```

`marginMode` 由 `KUCOIN_CROSS_MODE[symbol] === true` 選擇（`@873–1002`）。HTTP 結果要求 code `200000` 和 order id（`@1446–1502`）。

## Backpack（內部標識 `bp`）

`startBpTrade` 先按策略中 `bp` 的 Spot/Future 可用腿啓動；`bpFutureTrade` 和 `bpSpotTrade` 是分別調用統一 `bpTrade` 的 wrapper。統一函數在 v1.9.16 讀取步長、Spot 步長及 SR/FR 腿覆蓋，`calcPrecision` 爲零時在相應 fallback 分支處理。Spot quantity 是 base quantity，Future quantity 是 linear contract quantity；該模塊沒有把二者轉成 quote 金額。統一 `bpTrade` 的函數內範圍爲 `@0–1705`；`@1401` 是 await 後的 `ResumeGenerator`，不是函數末端。wrapper 的函數內範圍分別約爲 `bpFutureTrade @0–90`、`bpSpotTrade @0–76`。

`tmpSpotSellTail` 在 `@50–82` 消費，尾單檢查使用 `5.5` 閾值（約 `@968–1078`）。登記使用全局短計數器，訂單 body 的核心字段位於 `@1105–1225`：

```json
{
  "clientId": 123,
  "orderType": "Market",
  "side": "Bid|Ask",
  "symbol": "COIN_USDC|COIN_USDC_PERP",
  "quantity": "base or contract quantity",
  "reduceOnly": true
}
```

Spot 把 `USDT` 替換成 `_USDC`，Future 把它替換成 `_USDC_PERP`。簽名 query 固定含 `instruction=orderExecute`、timestamp 和 `window=5000`（`@1256–1288`）；請求爲 `POST https://api.backpack.exchange/api/v1/order`（`@1335` 起），認證頭包括 timestamp、API key 和 signature。HTTP 200 且 `data` truthy 才記錄接受（約 `@1437`），未顯示 ACK 即成交或直接清理 pending。

## 不能從這些模塊推出的結論

- `status===200/201/202`、WebSocket send 和 `data.success` 只表示請求接受或發送，不表示成交、倉位已更新或兩腿已收斂。
- `gc-*` 是 Gate CrossEx 路由 key；產品、賬戶、instrument、dual-mode 和權限檢查仍是獨立條件。`gc-lighter` 的 future-only 配置不能推導 Spot 能力。
- Gate 的 `1.5`、其餘現貨路徑的 `5.5` 是 Astro 小額尾單處理閾值，不是交易所統一 minNotional。
- 未在上述下單函數中看到可以將 `TradeData`、pending 或本地 ACK 直接當作不可變成交事實的邏輯；arbitern 不能照搬這些歷史狀態生命週期。
- 本文只覆蓋 Gate 普通/CrossEx、HTX、MEXC、KuCoin、Backpack；其他 venue 由同批 `venues-core-cex.md`、`venues-dex-stock.md` 或獨立報告覆蓋。沒有聯網驗證動態市場清單、賬戶權限、當前接口可用性或實際成交時序。
