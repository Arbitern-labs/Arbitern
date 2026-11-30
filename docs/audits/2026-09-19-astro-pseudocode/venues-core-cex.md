# Astro v1.8.16 核心 CEX 下單僞代碼

返回[總入口](README.md)。

本文只描述發佈包 `astro-core/src/trade` 中反彙編可確認的 Binance Spot/Future、OKX Spot/Future、Bybit Spot/linear、Bitget（非 Bitget-R）Spot/Future、Aster Spot/Future。Binance-S 與 Bitget-R 不在範圍內。證據是 `/tmp/astro-bytecode-study/trade__*.readable.txt` 及必要時的 raw/object dump；未調用 wrapper、未聯網。文中的 `@N` 是對應函數內的字節碼偏移，不是 readable 文件行號。

## 共同行爲

這些模塊普遍先選擇產品步長，再調用 `calcPrecision(inputQty, selectedStep)`；該調用的返回值就是取整後的數量，不是精度倍數。隨後模塊把訂單放入 配對訂單 Map `TradeData[id]`，登記 `addPendingOrder` 與數據庫 `addOrder`，並在各自路徑調用共享 `checkOrderStatus`，最後提交 REST 或交易 WebSocket 請求。`reOrderTimes` 非零時會先重建本地訂單 Map。SR/FR 的腿匹配 `buyEx/raname` 或 `sellEx/rbname` 時，來源模塊會把步長切換爲 `raStepSize/rbStepSize`；這一規則不是隻屬於 FR。

```text
selectedStep = productStep
if type is SR or FR and this leg matches buyEx/raname:
    selectedStep = raStepSize
if type is SR or FR and this leg matches sellEx/rbname:
    selectedStep = rbStepSize
roundedQty = calcPrecision(inputQty, selectedStep)
clientId = venuePrefix + symbol(with USDT removed) + '-' + shortUUID
record TradeData, pending/order facts
call shared checkOrderStatus when this module path reaches it
build the venue request from roundedQty and any venue-specific unit/rate conversion
send request and inspect its local ACK
```

## Binance

### Future — `binanceFutureTrade`

參數保存爲 `a1=side`（slot 5）、`a2=inputQty`（slot 4）、`a3=reduceOnly`（slot 3）、`a4=context`（slot 2）。模塊不是“只接受 SR/FR”：普通類型也進入後續路徑；只有 `type` 爲 SR/FR、symbol 爲 `USDCUSDT` 且 `usdcNoTrade` 命中時纔在 `@77`、`@99`、`@108` 附近跳過真實下單。基礎步長及 SR/FR 兩個方向的覆蓋分別在 `@226`、`@272`、`@289` 選擇。

```text
selectedStep = stepSize
apply the SR/FR buyEx/raname or sellEx/rbname override
roundedQty = calcPrecision(inputQty, selectedStep)    # @454, @471
if roundedQty == 0: roundedQty = selectedStep         # @472, @481
rate = market-symbol rate or F-source rate             # @226, @230
request.quantity = String(rate * roundedQty)           # @1303, @1308
if reduceOnly:
    BUY  -> positionSide SHORT
    SELL -> positionSide LONG                           # @573, @594
else:
    BUY  -> positionSide LONG
    SELL -> positionSide SHORT                          # @597, @614
```

請求爲 `POST https://papi.binance.com/papi/v1/um/order`，可見查詢字段包括 `newClientOrderId`、`symbol`、`positionSide`、`side`、`type=MARKET`、`quantity`、`timestamp` 與簽名；認證使用 `X-MBX-APIKEY`。共享 `checkOrderStatus` 和本地登記在請求前發生。HTTP `status===200` 才記錄成功（`@1507`、`@1517`）；`-4131` 錯誤存在一次 `setImmediate` 重試標記（`@1684`、`@1732`、`@1756`）。

### Spot — `binanceSpotTrade`

參數爲 `a1=side`（slot 4）、`a2=inputQty`（slot 3）、`a3=context`（slot 2）。Spot 步長選擇後，`roundedQty = calcPrecision(inputQty, selectedStep)` 出現在 `@492`、`@509`；該函數的 zero fallback 也保留。普通 Spot 的 `open` 只進入本地記錄，side 不在此處改爲相反方向。WS API 請求在 `@2847` 創建，對象常量和動態賦值共同構造以下業務字段：

```json
{
  "id": "requestId",
  "method": "order.place",
  "params": {
    "newClientOrderId": "...",
    "symbol": "...",
    "side": "BUY|SELL",
    "type": "MARKET",
    "quantity": "rate * roundedQty",
    "timestamp": "...",
    "apiKey": "...",
    "signature": "..."
  }
}
```

`method="order.place"` 與 `type="MARKET"` 來自對象字面量中的固定值；發送 JSON 在 `@2998`、`@3104`。WS ACK 由該函數之後的獨立 handler 按 `status`/`result` 判斷。Spot margin 的 isolated/cross 分支分別走 `https://api.binance.com/sapi/v1/margin/order` 與 `https://papi.binance.com/papi/v1/margin/order`，固定 `type=MARKET`，isolated 另傳 `isIsolated=TRUE`；數量仍由來源 rate 與取整數量組合；它們調用共享 `checkOrderStatus`，沒有模塊內獨立的 REST 查單函數。未發現 TIF 字段。

## OKX

### Spot — `OKXSpotTrade`

參數爲 `a1=side`（slot 4）、`a2=inputQty`（slot 3）、`a3=context`（slot 2）。`instId` 由 symbol 轉換爲 OKX 格式。步長選擇後，`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@373`、`@390`，rate 在 `@123`、`@127`，默認 `sz = rate * roundedQty` 在 `@1294`、`@1302`。

`OKXSpotTrade` 的對象常量可見訂單對象字段 `tag`、`instId`、`tdMode`、`clOrdId`、`side`、`ordType="market"`、`sz`、`tgtCcy="base_ccy"`。`isFutureMode` 時 `tdMode=cash`，否則爲 `cross`；isolated 且非 future 會被改爲 cross。當 `spotMarginType` 爲 cross/isolated 時用它覆蓋 `tdMode`；其中 future mode 會設置 `ccy=USDT`，BUY 會清空 `tgtCcy` 並按 `(0.9998 * roundedQty * spotPrice * rate).toFixed(2)` 生成 `sz`，只有 `type=FS` 的 BUY 另外設 `reduceOnly=true`（`@1395`、`@1445`）。共享查單入口在 `@1449`，簽名/POST 在 `@1539` 之後；`status===200 && data.code==="0"` 才記錄成功。模塊自身未發現 REST 查單函數，也未發現 TIF。

### Future — `OKXFutureTrade`

參數爲 `a1=side`（slot 5）、`a2=inputQty`（slot 4）、`a3=reduceOnly`（slot 3）、`a4=context`（slot 2）。基礎步長及 SR/FR 覆蓋在 `@226`、`@289`、`@338`；`futureUnit["okx-"+symbol]` 在 `@358`、`@393` 讀取。`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@448`、`@465`，隨後換算 `convertedQty=toSafeNumber(roundedQty/futureUnit*rate)/rate`（`@485–510`），最終 `sz=String(rate*convertedQty)`。請求對象在 `@1015` 創建，`sz` 使用 rate 與轉換後的數量（`@1065`、`@1073`）。

`OKXFutureTrade` 的對象常量可見 `tag`、`instId`、`tdMode="cross"`、`clOrdId`、`side`、`ordType="market"`、`sz`、`reduceOnly`；`posSide` 動態加入。`reduceOnly=true` 時 BUY→`short`、SELL→`long`，否則 BUY→`long`、SELL→`short`（`@1086`、`@1115`、`@1117`、`@1142`）。共享 `checkOrderStatus` 在 `@1142`，POST/簽名使用 `/api/v5/trade/order`；成功條件爲 HTTP 200 且 `data.code==="0"`。未發現 TIF。

## Bybit

### Spot/linear — `bybitTrade`

參數爲 `a1=side`（slot 2）、`a2=inputQty`（slot 3）、`a3=category`（默認 `linear`，slot 4）、`a4=reduceOnly`（slot 5）、`a5=context`（slot 6）。linear 使用 `stepSize`，spot 使用 `spotStepSize`；SR/FR 兩個方向的步長覆蓋在 `@371`、`@409`、`@469`。`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@532`、`@551`，zero fallback 還會嘗試 spot 步長（`@552`、`@593`）。linear 的 rate 在 `@258`、`@269`；最終 `qty = rate * roundedQty`（`@1677`、`@1689`）。

```text
params = {orderLinkId, category, symbol, side, orderType:"Market", qty}
side: BUY -> Buy, SELL -> Sell
spot + isolated: log unsupported and return                  # @1709, @1764
spot + cross: isLeverage=1, marketUnit="baseCoin"            # @1765, @1792
linear + delivery: positionIdx=0
linear otherwise: BUY(reduceOnly?2:1), SELL(reduceOnly?1:2)
linear: reduceOnly = input reduceOnly                         # @1796, @1898
```

請求通過 WS 發送，envelope 爲 `{header:{"X-BAPI-TIMESTAMP":...},op:"order.create",args:[params]}`；發送在 `@2039`、`@2120`。共享 `checkOrderStatus` 在 `@1902`，普通下單沒有 TIF 或模塊內 REST 查單入口。client id 前綴爲 linear `bbf-`、spot `bbs-`（`@905`、`@922`）。

## Bitget（非 Bitget-R）

### Spot — `bitgetSpotTrade`

參數爲 `a1=side`（slot 4）、`a2=inputQty`（slot 3）、`a3=context`（slot 2）。基礎 `stepSize` 與 `spotStepSize` 在 `@181`、`@269`、`@303` 選擇；SR/FR 兩個方向都可覆蓋。`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@373`、`@390`。隨後 multiplier 默認爲 `1.0016`（`@454`），cross/isolated 爲 `0.9998`（`@474`、`@508`），SF/SR 恢復爲 `1.0016`（`@523`、`@545`）。BUY 數量爲 `toSafeNumber(spotPrice * roundedQty * multiplier, 2)`（`@567`、`@590`），SELL 數量爲 `rate * roundedQty`（`@592`、`@597`）。

統一賬戶由 `global["bitget-unified"]` 控制：統一路徑使用 `/api/v3/trade/place-order`，對象以 `clientOid`、`symbol`、`side`、`orderType="market"`、`force=""`、`size` 爲基礎並轉爲 `category="SPOT"`、`qty=size`，刪除 `size/force`；margin cross 轉爲 `category="MARGIN"`。非統一 margin cross/isolated 分別使用 `/api/v2/margin/crossed/place-order` 與 `/api/v2/margin/isolated/place-order`，BUY/SELL 的 quote/base size 分支保留。統一 isolated 會轉爲 cross。ACK 以 `data.code==="00000"` 判斷；未發現 TIF。

### Future — `bitgetFutureTrade`

參數爲 `a1=side`（slot 5）、`a2=inputQty`（slot 4）、`a3=reduceOnly`（slot 3）、`a4=context`（slot 2）。基礎步長及 SR/FR 覆蓋在 `@195`、`@263`、`@317`；`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@387`、`@404`。非統一路徑的 `size = rate * roundedQty`（`@1083`、`@1091`）；統一路徑把該字段改名爲 `qty` 並刪除 `size`（`@1098`、`@1118`）。

統一賬戶 endpoint 爲 `/api/v3/trade/place-order`，非統一爲 `/api/v2/mix/order/place-order`（`@1008`、`@1014`），固定 `orderType="market"`、`marginMode="crossed"`，另填 `productType/marginCoin`。方向分支如下（`@1120–1248`）：

```text
if unified:
    side = 原方向小寫
    posSide = close ? (BUY ? short : long) : (BUY ? long : short)
else:
    tradeSide = close ? "close" : "open"
    side = close ? (BUY ? "sell" : "buy") : 原方向小寫
```

共享 `checkOrderStatus` 在 `@873`；ACK `data.code==="00000"` 成功（`@1517`、`@1529`）。未發現 TIF。

## Aster

### Future — `asterFutureTrade`

參數爲 `a1=side`（slot 5）、`a2=inputQty`（slot 4）、`a3=reduceOnly`（slot 3）、`a4=context`（slot 2）。基礎步長及 SR/FR 覆蓋在 `@84`、`@152`、`@206`；`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@276`、`@293`，zero fallback 爲 `@294`、`@303`。該模塊直接以 `String(roundedQty)` 寫入請求 `quantity`（`@972`、`@976`），沒有額外 rate/unit 乘法。`reduceOnly=true` 時 BUY→`positionSide=SHORT`、SELL→`LONG`；否則 BUY→`LONG`、SELL→`SHORT`（`@395`、`@416`、`@419`、`@436`）。

認證後調用 `POST https://fapi.asterdex.com/fapi/v3/order`（`@933`、`@998`），可見字段爲 `newClientOrderId`、`symbol`、`positionSide`、`side`、`type="MARKET"`、`quantity`；MARKET 來自已展開的對象常量。HTTP `status===200` 才成功（`@1108`、`@1118`）。

### Spot — `asterSpotTrade`

參數爲 `a1=side`（slot 4）、`a2=inputQty`（slot 3）、`a3=context`（slot 2）。`stepSize`/`spotStepSize` 及 SR/FR 覆蓋在 `@153`、`@211`、`@265`；`roundedQty = calcPrecision(inputQty, selectedStep)` 在 `@335`、`@352`，直接以 `String(roundedQty)` 寫入 `quantity`（`@1215`、`@1219`），沒有 rate/unit 乘法。認證後調用 `POST https://sapi.asterdex.com/api/v3/order`（`@1182`、`@1241`），可見字段爲 `newClientOrderId`、`symbol`、`side`、`type="MARKET"`、`quantity`；未發現 spot margin、借貸或 repay 字段。HTTP `status===200` 才成功（`@1351`、`@1361`），未發現 TIF 或模塊內 REST 查單入口。

## 證據邊界

這裏的“成功”只表示模塊自己的 HTTP/WS ACK 判斷，不表示成交。訂單身份、pending 與後續確認由本地 `TradeData`、共享 `checkOrderStatus` 和重試回調繼續處理。未在上述 readable/raw 證據中發現模塊顯式設置 `timeInForce`、`IOC`、`FOK` 或 `GTC`；已展開訂單對象常量以確認 MARKET/Market/market、WS method/op 等固定字段；沒有將外部 API 的默認 TIF 補寫爲源碼行爲。
