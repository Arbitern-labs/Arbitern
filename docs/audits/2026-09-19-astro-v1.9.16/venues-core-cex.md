# Astro v1.9.16 核心 CEX 下單靜態審計

返回[總入口](README.md)。

本文只描述發佈包 `astro-core/src/trade` 中反彙編可確認的 Binance Spot/Future、OKX Spot/Future、Bybit Spot/linear、Bitget（非 Bitget-R）Spot/Future、Bitget CFD Future 和 Aster Spot/Future。證據是本次 v1.9.16 生成的 `trade__*.constants.readable.txt` 以及必要時的 raw/object dump；未調用交易模塊入口，未聯網，未使用真實賬戶。文中的 `@N` 是對應函數內的字節碼偏移，不是 readable 文件行號。Bitget CFD 是獨立的 `trade/bitget-cfd-trade.jsc` 路由，不能與普通 Bitget Future 的 `bitgetFutureTrade` 或 Bitget Spot 共用標識、字段或確認語義。

## 共同行爲

這些模塊通常先讀取產品步長，再調用 `calcPrecision(inputQty, selectedStep)`；該調用的返回值是取整後的數量。隨後模塊將訂單放入配對訂單 Map `TradeData[id]`，登記 pending/order 事實，並在各自路徑調用共享 `checkOrderStatus`（Bitget CFD 使用自己的查詢/財務填充流程）。SR/FR 的腿匹配 `buyEx/raname` 或 `sellEx/rbname` 時，來源模塊會把步長切換爲 `raStepSize/rbStepSize`；這不是隻屬於 FR。

```text
selectedStep = productStep
if type is SR or FR and this leg matches buyEx/raname:
    selectedStep = raStepSize
if type is SR or FR and this leg matches sellEx/rbname:
    selectedStep = rbStepSize
roundedQty = calcPrecision(inputQty, selectedStep)
record TradeData, pending/order facts
call the venue's shared/status path
build the venue request from roundedQty and any venue-specific rate/unit conversion
```

多數 CEX 模塊的 `status===200` 或交易所業務 code 只表示本地請求 ACK；它不表示成交。訂單身份、pending、重試和後續確認仍由 `TradeData`、共享查單/監控和回調繼續處理。

## Binance

### Future — `binanceFutureTrade`

`a1=side`（slot 5）、`a2=inputQty`（slot 4）、`a3=reduceOnly`（slot 3）、`a4=context`（slot 2）。普通類型也進入路徑；只有 `type` 爲 SR/FR、symbol 爲 `USDCUSDT` 且 `usdcNoTrade` 命中時，在 `@77–119` 附近登記後跳過真實下單。`logicalSymbol` 存在時優先使用它（`@54–66`）。有 `marketSymbol` 時調用 `getMarketSymbolRate("binance", marketSymbol)`，否則調用 `getSourceNameRate("binance", "F", symbol)`（`@139–219`），並對來源名 URL 編碼。

```text
selectedStep = stepSize
apply the SR/FR buyEx/raname or sellEx/rbname override   # @272–399
roundedQty = calcPrecision(inputQty, selectedStep)       # @454–466
if roundedQty == 0: roundedQty = selectedStep            # @472–481
request.quantity = String(rate * roundedQty)             # @1313–1321
if reduceOnly:
    BUY  -> positionSide SHORT
    SELL -> positionSide LONG                            # @573–594
else:
    BUY  -> positionSide LONG
    SELL -> positionSide SHORT                           # @597–614
```

請求爲 `POST https://papi.binance.com/papi/v1/um/order`。查詢串可見 `newClientOrderId`、`symbol`、`positionSide`、`side`、`type=MARKET`、`quantity`、`timestamp`、`signature`（`@1248–1428`），簽名爲 HMAC-SHA256 hex，認證頭爲 `X-MBX-APIKEY`（`@1353–1477`）。請求前調用共享 `checkOrderStatus`（`@1211–1244`）；HTTP `status===200` 才記錄成功（`@1519–1564`）。錯誤 code `-4131` 設置 `retry4131`，通過 `setImmediate` 觸發一次後續重試（`@1688–1779`）。

### Spot — `binanceSpotTrade`

`a1=side`（slot 4）、`a2=inputQty`（slot 3）、`a3=context`（slot 2）。函數先消費一次性的 `context.tmpSpotSellTail`（`@50–73`），該標記隻影響本輪來源 rate/尾部適配。它讀取 `getSourceNameRate("binance", "S", symbol)`、`spotPrice`、`stepSize` 和 `spotStepSize`（`@73–198`）；SR/FR 的兩個步長覆蓋在 `@233–340`。`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@391–447`，若主步長結果爲零則嘗試 Spot 步長。

正常 Spot 路徑先要求 WebSocket 爲 `OPEN`（`@1104–1138`）。模塊用 `rate * roundedQty` 作爲 wire quantity；名義金額小於 `5.5`，且不滿足其餘小額條件時，記錄小單警告並通過 `FS_ROBOT` 返回（`@1194–1340`）。普通 WS API 對象在 `@2667–2863` 構造，核心字段爲：

```json
{
  "id": "requestId",
  "method": "order.place",
  "params": {
    "newClientOrderId": "...",
    "symbol": "...",
    "side": "BUY|SELL",
    "quantity": "rate * roundedQty",
    "timestamp": "...",
    "apiKey": "...",
    "signature": "..."
  }
}
```

對象常量還包括 `type="MARKET"`；JSON 發送在 `@2867–2924`。Spot margin 的 isolated 分支走 `POST https://api.binance.com/sapi/v1/margin/order`（`@1341–1591`），查詢串包含 `isIsolated=TRUE`、`newClientOrderId`、`quantity`、`side`、`symbol`、`timestamp`、`type=MARKET` 和簽名；cross 分支走 `POST https://papi.binance.com/papi/v1/margin/order`（`@1938–2234`），字段爲 `newClientOrderId`、`symbol`、`side`、`type=MARKET`、`quantity`、`timestamp`、簽名。兩個 REST 分支都要求 HTTP 200（isolated `@1628–1695`，cross `@2271–2359`）。未發現 TIF、借幣或 repay 字段。

## OKX

### Spot — `OKXSpotTrade`

`a1=side`（slot 4）、`a2=inputQty`（slot 3）、`a3=context`（slot 2）。`logicalSymbol` 優先，否則使用入參 symbol（`@73–94`）；rate 來自 `getSourceNameRate("okx", "S", symbol)`（`@95–130`）。基礎步長、Spot 步長和 SR/FR 覆蓋在 `@146–325`，`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@376–432`，零值時嘗試另一條步長。

訂單對象在 `@1151–1310` 構造：`tag=API_BROKER_CODE`、`instId=symbol.replace("USDT", "-USDT")`（如 `BTCUSDT → BTC-USDT`）、`tdMode`（future mode 爲 `cash`，否則 `cross`）、`clOrdId`、小寫 `side`、`ordType="market"`、`sz`。若 `spotMarginType` 爲 cross/isolated，會覆蓋 `tdMode`；isolated 且非 future 會被改成 cross（`@1177–1212`、`@1328–1365`）。僅在 cross/isolated 且 future mode 時加入 `ccy=USDT`；該分支的 BUY 會將 `tgtCcy` 設爲 undefined，並用 `(0.9998 * roundedQty * spotPrice * rate).toFixed(2)` 生成 `sz`；`type=FS` 的 BUY 還加入 `reduceOnly=true`（`@1365–1449`）。

共享查單入口在 `@1453–1509`。請求爲對 `apiRoot + /api/v5/trade/order` 的 POST，body 爲上述 JSON，HMAC-SHA256 結果轉 Base64 後放入 `OK-ACCESS-SIGN`；同時構造 `OK-ACCESS-KEY`、`OK-ACCESS-PASSPHRASE`、`OK-ACCESS-TIMESTAMP`（`@1510–1737`）。成功要求 HTTP 200 且 `data.code === "0"`（`@1771–1887`）。未發現 TIF 或模塊內獨立 REST 查單函數。

### Future — `OKXFutureTrade`

`a1=side`（slot 5）、`a2=inputQty`（slot 4）、`a3=reduceOnly`（slot 3）、`a4=context`（slot 2）。有 `marketSymbol` 時使用市場 rate，否則使用 `getSourceNameRate("okx", "F", symbol)`（`@64–165`）；instrument id 由 `toOkxFutureInstId` 生成（`@166–195`）。基礎步長及 SR/FR 覆蓋在 `@216–357`，`global.futureUnit["okx-" + symbol]` 在 `@358–393` 讀取；`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@448–475`，並計算 `convertedQty = toSafeNumber(roundedQty / futureUnit * rate) / rate`（`@477–510`）。

請求 body 在 `@1015–1083`：`tag`、`instId`、`clOrdId`、小寫 `side`、`sz=rate*convertedQty`、`reduceOnly`；`tdMode="cross"`，並動態添加 `posSide`。`reduceOnly=true` 時 BUY→`short`、SELL→`long`，否則 BUY→`long`、SELL→`short`（`@1077–1142`）。請求爲 `apiRoot + /api/v5/trade/order` 的 POST，簽名爲 HMAC-SHA256 Base64（`@1180–1387`）；共享查單在 `@1142–1180`，成功條件爲 HTTP 200 且 `data.code === "0"`（`@1424–1508`）。未發現 TIF。

## Bybit

### Spot/linear — `bybitTrade`

`a1=side`（slot 2）、`a2=inputQty`（slot 3）、`a3=category`（默認 `linear`，slot 4）、`a4=reduceOnly`（slot 5）、`a5=context`（slot 6）。linear 讀取 `stepSize`，spot 讀取 `spotStepSize`（`@273–335`）；SR/FR 覆蓋在 `@336–493`；`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@535–595`，零值時嘗試 Spot 步長。linear 且有 market symbol 時 rate 來自 `getMarketSymbolRate("bybit", marketSymbol)`，否則按 category 使用 `getSourceNameRate`（`@153–261`）；最終 qty 爲 `rate * roundedQty`（`@1681–1693`）。

在發送前把輸入方向規範爲 Bybit 的 `Buy`/`Sell`（`@622–680`），並消費 `tmpSpotSellTail`（`@70–97`）。訂單參數在 `@1647–1700`、`@1769–1902`：

```text
{orderLinkId, category, symbol, side, orderType:"Market", qty}
spot + isolated: log unsupported and return             # @1700–1768
spot + cross: isLeverage=1, marketUnit="baseCoin"       # @1769–1800
linear + delivery: positionIdx=0
linear otherwise: BUY(reduceOnly?2:1), SELL(reduceOnly?1:2)
linear: reduceOnly = input reduceOnly                    # @1800–1902
```

請求通過 WS 發送，envelope 在 `@1950–2043` 構造爲 `{header:{"X-BAPI-TIMESTAMP":...}, args:[params]}`，隨後按 `isExcludeUID` 決定是否在 header 加 `Referer=BROKER_ID`（`@2043–2078`）；`op="order.create"` 爲已展開的 envelope 常量。發送在 `@2078–2134`。共享查單在 `@1902–1950`。client id 前綴爲 linear `bbf-`、spot `bbs-`（`@908–974`）。未發現 TIF 或普通下單路徑內 REST 查單。

## Bitget（普通 Spot/Future，非 Bitget-R）

### Spot — `bitgetSpotTrade`

`a1=side`（slot 4）、`a2=inputQty`（slot 3）、`a3=context`（slot 2）。rate 來自 `getSourceNameRate("bitget", "S", symbol)`；Spot price、`stepSize`、`spotStepSize` 在 `@131–183` 讀取，SR/FR 覆蓋在 `@184–325`；`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@376–432`。數量 multiplier 初值爲 `1.0016`，cross/isolated 爲 `0.9998`，SF/SR 再設回 `1.0016`（`@457–550`）。BUY wire size 是 `toSafeNumber(spotPrice * roundedQty * multiplier, 2)`（`@551–593`），SELL 是 `rate * roundedQty`（`@595–600`）。

統一賬戶由 `global["bitget-unified"]` 控制。普通對象以 `clientOid`、`symbol`、小寫 `side`、`size` 爲核心（`@1584–1663`）：統一路徑使用 `/api/v3/trade/place-order`，改爲 `category="SPOT"`、`qty=size` 並刪除 `size/force`（`@1663–1689`）；cross margin 改爲 `category="MARGIN"`（`@1716–1739`）。非統一 margin cross/isolated 分別使用 `/api/v2/margin/crossed/place-order` 與 `/api/v2/margin/isolated/place-order`（`@1741–1801`），`loanType="normal"`，並按方向將 size 改成 `baseSize` 或 `quoteSize`（`@1801–1868`）。請求爲 POST，簽名爲 HMAC-SHA256 Base64，認證頭含 `X-CHANNEL-API-CODE`、`ACCESS-KEY`、`ACCESS-SIGN`、`ACCESS-PASSPHRASE`、`ACCESS-TIMESTAMP`（`@1868–2180`）。成功條件爲 `data.code === "00000"`（`@2214–2303`）。未發現 TIF 或顯式 borrow/repay。

### Future — `bitgetFutureTrade`

`a1=side`（slot 5）、`a2=inputQty`（slot 4）、`a3=reduceOnly`（slot 3）、`a4=context`（slot 2）。rate 使用 `getSourceNameRate("bitget", "F", symbol)`，並固定讀取 product `USDT-FUTURES`、margin coin `USDT`（`@64–194`）。基礎步長及 SR/FR 覆蓋在 `@194–336`；`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@387–414`，零值回退到選中步長。

非統一 body 以 `clientOid`、`symbol`、`productType`、`marginCoin`、小寫 `side`、`size=rate*roundedQty` 爲核心（`@1006–1095`），統一路徑把 `size` 改成 `qty` 並刪除 `size`（`@1098–1118`）。統一 endpoint 爲 `/api/v3/trade/place-order`，非統一爲 `/api/v2/mix/order/place-order`（`@996–1014`）；均爲 POST，簽名爲 HMAC-SHA256 Base64，使用與 Spot 相同的頭字段（`@1252–1480`）。統一路徑加入 `category`，並按 `reduceOnly` 和 side 設置 `posSide`：BUY→`short`/`long`、SELL→`long`/`short`；非統一路徑使用 `tradeSide="close"|"open"`，close 時反轉 side（`@1120–1252`）。共享查單在 `@869–907`，成功要求 `data.code === "00000"`（`@1514–1581`）。未發現 TIF。

## Bitget CFD — `bitgetCfdFutureTrade`（獨立路由）

這是 `trade/bitget-cfd-trade.jsc` 的 CFD 訂單隊列，與普通 Bitget Future 的 `bgf-`、`/api/v2/mix/order/place-order`、`productType`、`marginCoin`、`posSide/tradeSide` 均不是同一合同。模塊導出 `bitgetCfdFutureTrade`（模塊初始化 `@118–152`），並從 `../utils/bitget-cfd` 取得 `bitgetCfdRequest`、`getBitgetCfdSourceNameRate`、`getBitgetCfdInstrument` 和 `selectBitgetCfdClosePositions`（`@333–372`）。

`bitgetCfdFutureTrade` 是排隊入口。它先讀取產品 `stepSize`，並在 SR/FR 對 `bitgetcfd` 腿應用 `raStepSize/rbStepSize` 覆蓋（`@37–173`）；隨後只做 side、輸入量和 step 的本地預檢，調用 `calcPrecision` 並拒絕結果不大於零的輸入（`@174–344`）。CFD source rate、`contractSize`、`stepVolume`、`minVolume` 和 `maxVolume` 的實際校驗屬於後續 `executeTrade`，不屬於這個入口函數。

入口創建的是排隊描述符，`reqId` 爲 `"bcfd-queued-" + generateShortUUID()`（`@345–366`），並記錄 `size`、`unit` 和 `createdAt`（`@370–399`）。它把 `createdAt + CONFIRMATION_TIMEOUT_MS` 寫入對應的 `TradeData` 描述符（`@403–471`）；模塊初始化的 `CONFIRMATION_TIMEOUT_MS` 字面值是 `45000`（模塊 `@396–408`，使用處 `@416–426`）。

入口隨後解析 CFD instrument（`@477–491`），進入按 instrument symbol 串行的本地隊列（`@556–765`）；隊列 `pending >= 2` 時只記錄“未發送”，不繼續發請求（`@607–663`）。隊列執行閉包是無名函數：它生成實際交易 reqId `"bcfd-" + generateShortUUID()`（閉包 `@0–16`），從排隊描述符讀取 `confirmationPendingUntil` 並交給 `markPending`（閉包 `@124–129`；`markPending @22` 寫入該字段）。因此，`bcfd-queued-` 是排隊項身份，實際交易項使用另一個 `bcfd-` 身份。

`executeTrade` 才負責交易前的 CFD 產品和數量語義：它取得 instrument，拒絕未解析 symbol，並要求交易開關字符串爲 `"2"`（`@63–210`）；讀取 source rate 和 `contractSize`（`@210–255`），按以下公式計算數量（`@257–294`）：

```text
quantity = toSafeNumber(sourceRate * inputLots / contractSize, 10)
```

它在 `@295–477` 檢查 quantity 是否有限、是否在 `minVolume/maxVolume` 範圍內，以及是否爲 `stepVolume` 的整數倍；失敗在 `@479–524` 拋出無效數量錯誤。平倉分支才以 `GET /api/v3/cfd/trade/current-positions`、`symbol` 查詢（`@555–671`），再由 `selectBitgetCfdClosePositions` 選擇 position id（`@672–740`）；隨後從 `TradeData` 刪除排隊訂單（`@741–782`），進入數據庫訂單登記循環（`@808–1026`）。

真正的直接請求構造集中在 `submitOrder`：

1. 先以 `GET /api/v3/cfd/trade/unfilled-order`、`{symbol}` 讀取未完成訂單（`@127–169`），以當前 `reqId` 和歷史 id 做 baseline；baseline 校驗與 `previousIds` 建立在 `@197–406`。開倉還會再次讀取 `GET /api/v3/cfd/trade/current-positions`、`{symbol}`（`@414–571`）。
2. `closePosition=true` 時選擇 `POST /api/v3/cfd/trade/close-positions`，body 只有 `{positionId, qty:String(lots)}`（`@583–628`）。
3. 新開倉時選擇 `POST /api/v3/cfd/trade/place-order`，body 爲 `{symbol, side, qty:String(lots)}`（`@591–668`）。這裏的 `side` 保留 CFD 路由傳入方向；平倉通過 `positionId` 和選中的 position 處理，不復用普通 Bitget Future 的 close side 反轉。
4. 兩條 POST 都經 `bitgetCfdRequest` 並傳入 `beforeSend`（`@671–713`）；響應必須帶 `trxId`，否則拋出 “accepted without trxId”（`@741–801`）。隨後最多 30 次輪詢（循環上限 `@927–968`），每次等待 1100ms（`@1007–1025`）。確認截止時間在 `submitOrder @996–1005` 檢查。金融填充和訂單狀態的匹配調用位於 `@1064–1209`，匹配到當前 `trxId` 才返回成功。

`settleBitgetCfdOrder` 的成功收尾會更新成交併刪除對應 `TradeData.orders` 項（`@1523–1551`）；`executeTrade` 的異常恢復路徑在 `@1454–1462` 刪除 `confirmationPendingUntil`。`setRetry @67` 也會刪除該字段。代碼中沒有把確認截止時間寫進普通 Bitget Future 的訂單對象。

模塊的歷史與確認輔助請求還包括 `GET /api/v3/cfd/trade/history-order`（`getOrderHistory @54–64`）和金融填充查詢；這些不是普通 Bitget Future 的 `/api/v2/mix/order` 查單。CFD 代碼中未見 `timeInForce`、IOC、FOK、GTC、借幣或 repay 字段，也未把 CFD 請求寫成普通 Bitget 的 `category/qty/posSide/tradeSide` 對象。

## Aster

### Future — `asterFutureTrade`

`a1=side`（slot 5）、`a2=inputQty`（slot 4）、`a3=reduceOnly`（slot 3）、`a4=context`（slot 2）。基礎步長及 SR/FR 覆蓋在 `@84–225`；`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@276–305`，零值回退爲 selected step。`reduceOnly=true` 時 BUY→`positionSide=SHORT`、SELL→`LONG`；否則 BUY→`LONG`、SELL→`SHORT`（`@395–437`）。請求直接使用 `String(roundedQty)` 寫入 `quantity`，沒有 rate/unit 乘法（`@925–998`）。

認證後調用 `POST https://fapi.asterdex.com/fapi/v3/order`，請求對象可見 `newClientOrderId`、`symbol`、`positionSide`、`side`、`type="MARKET"`、`quantity`（`@929–1003`）；HTTP `status===200` 才記錄成功（`@1108–1153`）。

### Spot — `asterSpotTrade`

`a1=side`（slot 4）、`a2=inputQty`（slot 3）、`a3=context`（slot 2）。一次性 `tmpSpotSellTail` 在 `@51–74` 消費；`stepSize`/`spotStepSize` 和 SR/FR 覆蓋在 `@106–287`，`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@338–394`，零值時嘗試另一條步長。請求直接以 `String(roundedQty)` 寫入 `quantity`，沒有 rate/unit 乘法（`@1137–1250`）。

認證後調用 `POST https://sapi.asterdex.com/api/v3/order`，可見 `newClientOrderId`、`symbol`、`side`、`type="MARKET"`、`quantity`（`@1177–1250`）；HTTP `status===200` 才成功（`@1352–1400`）。未發現 Spot margin、借貸、repay、TIF 或模塊內 REST 查單入口。

## 證據邊界

“成功”只表示該模塊自己的 HTTP/WS ACK 判斷，不表示成交。訂單身份、pending、重試和成交確認由模塊外的 `TradeData`、數據庫、共享 `checkOrderStatus`、訂單監控及回調繼續處理。未在上述 v1.9.16 readable/raw 證據中發現模塊顯式設置 `timeInForce`、`IOC`、`FOK` 或 `GTC`；已展開對象常量只用於確認 `MARKET`/`Market`/`market`、WS method/op 和業務字段。沒有把交易所默認 TIF、默認借貸或外部 API 當前可用性補寫爲源碼行爲。
