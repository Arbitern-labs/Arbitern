# Astro v1.9.16：Hyperliquid、Lighter、鏈上 DEX 與特殊產品下單僞代碼

返回[總入口](README.md)。

本報告覆蓋發佈包 `SourceCode/astro/releases/v1.9.16/extracted/astro-core/src/trade/` 中以下十個交易模塊：`hl`、`lighter`、`ondoperps`、`jup`、`okxdex`、`uniswapv3`、`pancakeswapv3`、`binance-s`、`bitget-r`、`gate-cfd`。它們是從 V8 `.jsc` 反彙編和可讀化輸出得到的靜態行爲記錄；沒有啓動 Astro、連接賬戶或發送真實訂單。

文中 `函數名@偏移` 的偏移是函數內部字節碼偏移，不是源碼行號。模塊包裝器通常先做精度、訂單登記和 `reOrderCallback` 綁定，再調用真實提交 helper；數據庫寫入、日誌和回調是 Astro 舊程序的觀察結果，不是 arbitern 的執行合同。沒有從靜態證據確認的產品地址、動態目錄、賬戶權限、上游默認值和最終成交行爲保持爲“待確認”。

## 總覽

| 模塊 | 產品路由 | 數量與價格 | `reduceOnly` / TIF | 提交成功條件 |
|---|---|---|---|---|
| `hl` | Spot、Hyperliquid linear Future | Spot/合約各自 step；合約數量直接進入 `sz` | `order_type.limit.tif=Ioc`；`slippage=0.1`；Future 另傳經 reverse-close 條件計算的 `reduce_only` | `status=ok`、`response.type=order`、`statuses` 爲數組且無失敗狀態 |
| `lighter` | Spot、Future | Spot 用 `spotUnit` 轉整數；Future 用 `futureUnit` 轉整數；價格隨訂單參數傳入 | Future 傳 `ReduceOnly`；包裝器未見顯式 TIF、滑點，helper 默認值待確認 | 首次 JSON `ok && tx_info`，再 `/api/v1/sendTx` HTTP 200 且 `code=200` |
| `ondoperps` | Future；Spot 明確不支持 | `size=String(qty)` | `reduceOnly` 經 reverse-close 條件計算；未見 TIF、價格或滑點字段 | HTTP 2xx 且 `data.success=true` |
| `jup` | Solana Spot | BUY 將 `qty*price` 按 quote decimals 轉整數；SELL 按 token decimals 轉整數 | 無 reduce-only、TIF；Jupiter Ultra 報價/簽名/執行 | 有 transaction/requestId、簽名執行返回並確認 |
| `okxdex` | EVM 或 Solana Spot | 按 token decimals 轉整數，OKX DEX quote/swap API；默認滑點參數爲 `0.5` | 無 reduce-only、TIF；滑點作爲 swap API 參數 | 鏈上交易廣播，receipt/RPC 狀態爲成功並可構造結果 |
| `uniswapv3` | EVM Spot | quote/token decimals，自動探測 fee tier；`amountOutMinimum` 使用滑點 | 無 reduce-only、TIF；未觀察到獨立 deadline 字段 | receipt `status=1` |
| `pancakeswapv3` | EVM Spot | 與 Uniswap V3 相同；Pancake fee tier 與 allowance 獨立緩存 | 無 reduce-only、TIF；deadline 爲當前秒加 1800 | receipt `status=1` |
| `binance-s` | Binance Stock Spot | BUY 發送 quote notional；SELL 發送 base quantity | 無 reduce-only、TIF；BUY 的輸入價格只用於 notional | 響應 `status=S` 且有 `orderId`；否則按 definitive/unknown 分流 |
| `bitget-r` | Bitget-r Spot | BUY 爲 `qty*spotPrice*1.0016` 後按 quote precision；SELL 對數量乘 source rate 後按 12 位處理 | 無 reduce-only、TIF | `data.code=00000` |
| `gate-cfd` | Gate TradFi CFD Future | `quantity*rate/contractVolume` 轉 lot；價格除以 `rate`；close 另需 position ID | 無顯式 TIF、滑點；close 使用專用 close endpoint | HTTP 200；close 還必須有 position close id，open 取 queue id |

路由取決於產品類型：HL、Lighter、Ondo Perps、Gate CFD 等 Future 產品可作爲 FF/FR 的 Future 腿，支持的現貨產品可作爲 SF/FS/SR 的 Spot 腿；Spot-only 的 DEX、Binance Stock、Bitget-r 不能作爲 FR/FF 的 Future 腿。模塊存在分發分支不代表產品目錄、賬戶權限、餘額、借幣額度或交易時段已經驗證。

## Hyperliquid（`hl`）

`hlTrade` 是 Spot 和 linear Future 共用包裝器。它從市場元數據讀取 `stepSize`，Spot 另讀 `spotStepSize`；SR/FR 且同一條 HL 腿時改用 `raStepSize` 或 `rbStepSize`。隨後以共享 `calcPrecision(quantity, step)` 量化數量，並在結果爲零時按現貨 step 重算或回退到可用 step（`hlTrade@0–2272`）。數量方向通過 `isBuyExchange(..., "hl", ...)` 計算（`@849–884`）。

可讀化僞代碼如下：

```text
step = parseFloat(market.stepSize)
if marketType == "spot": step = parseFloat(market.spotStepSize)
if type in {SR, FR} and this is the HL leg:
    step = parseFloat(raStepSize or rbStepSize)
normalizedQuantity = calcPrecision(quantity, step)
isBuyEx = isBuyExchange(pair, marketType == "spot", "hl", side)
requestedReduceOnly = Boolean(reduceOnly)
reverseCloseAllowed = marketType == "linear"
                   && requestedReduceOnly
                   && Boolean(settingJSON.HL_CLOSE_ALLOW_REVERSE_POSITION)
                   && !pair.disableHlCloseReversePosition
exchangeReduceOnly = reverseCloseAllowed ? false : requestedReduceOnly

if reOrderTimes:
    TradeData[pair.id] = new Map()
clientId = randomClientOrderId()
TradeData.orders.set(clientId, pair.id)
TradeData[pair.id].set(clientId, {
    open, size: normalizedQuantity, isBuyEx, reOrderCallback,
    times: reOrderTimes ? reOrderTimes + 1 : 1, rate
})
db.addOrder(...)
checkOrderStatus("hl", marketType == "spot", {id: clientId, symbol, user})

coin = marketType == "linear"
    ? symbol.replace("USDT", "-PERP")
    : symbol.replace("USDT", "-SPOT")
payload = {
    cid: clientId, coin, is_buy: side == "BUY",
    sz: rate * normalizedQuantity,
    order_type: {limit: {tif: "Ioc"}},
    reduce_only: marketType == "linear" ? exchangeReduceOnly : false,
    slippage: 0.1
}
result = await placeOrder(payload)
statuses = result?.response?.data?.statuses
success = result?.status == "ok"
       && result?.response?.type == "order"
       && Array.isArray(statuses)
       && !statuses.some(failureStatus)
```

`hlTrade` 對象字面量及其嵌套 boilerplate 展開後明確包含 `order_type: {limit: {tif: "Ioc"}}` 和 `slippage: 0.1`；這些靜態字段因此不會出現在後續每個 `DefineNamedOwnProperty` 指令中。包裝器動態填充 `cid`、`coin`、`is_buy`、`sz` 和合約 `reduce_only`（`hlTrade@1493–1615`），隨後調用 `placeOrder`（`hlTrade@1615–1635`）。helper 的 `orderToWire@0–491` 在沒有 `limit_px` 時讀取 `order_type.limit.tif`，命中 `Ioc` 就調用 `calculateIocLimitPrice@0–500`（`orderToWire@74–122`）；該 helper 讀取實時 mids，有限 `slippage` 按 BUY 使用 `mid*(1+slippage)`、SELL 使用 `mid*(1-slippage)`，默認值纔是 `0.01`，本包裝器傳入的 `0.1` 覆蓋它（`calculateIocLimitPrice@110–411`）。最終 wire action 含 `t`（order type）、`p`（計算出的限價）、`r`（reduce-only）和 `c`（client id）（`orderToWire@321–468`）。`exchangeReduceOnly` 只在線性合約路徑進入 payload，Spot 固定爲 false。`hlTrade@677–723` 先在 linear、原始 reduce-only 爲真、`HL_CLOSE_ALLOW_REVERSE_POSITION` 開啓且 `disableHlCloseReversePosition` 未開啓時識別 reverse-close；此時把交易所字段強製爲 `false`，否則保留原始 reduce-only 值。函數在成功時記錄結果，狀態、響應或 `statuses` 不符合條件時寫失敗診斷和 `FS_WARNING`（`hlTrade@1660–2094`），異常進入 catch；`hlTrade` 的錯誤處理繼續到 `@1999`。Spot 對 `normalizedQuantity*spotPrice < 5.5`，或量化數量大於原請求數量且二者未通過 `floatEqual` 的情況寫“小單手工處理”提醒，並觸發 `FS_ROBOT` 訂閱動作（`hlTrade@1280–1408`）。

`hlFutureTrade` 和 `hlSpotTrade` 只是分發包裝器，實際量化和 payload 都匯入 `hlTrade`。因此不能從這兩個名字推導出另一套合約或現貨數量語義。

## Lighter

`createLighterTrade@0–414` 是 `lighter` 與 `rh-lighter` 共用的工廠。它按交易所標籤讀取部署配置，包括 `apiBase`、`chainId`、`globalPrefix` 和 `dbExchangeId`（`@138–171`），並把包含 `#` 的標籤拆成交易所標籤和交易模塊（`@266–339`）。它返回啓動鉤子以及相互獨立的 Spot、Future 和槓桿閉包（`@383–414`）；工廠本身不提交訂單。

### Spot

`lighterSpotTradeImpl@0–2683` 先讀取 `stepSize`、Spot step 和 SR/FR 特殊 step，再按 `calcPrecision` 計算。它從全局 `spotUnit["lighter-" + symbol]` 讀取單位，拒絕缺失單位；最終執行 `toSafeInt(quantity / spotUnit)`（`@473–598`）。市場 ID 從 `LIGHTER-SPOT-MARKET-ID` 中按去掉 `USDT` 的 symbol 查找，找不到即返回（`@1221–1284`）。

訂單 JSON 字段在 `lighterSpotTradeImpl@1435–1552`：

```text
param = {
    PrivateKey, AccountIndex, ApiKeyIndex,
    MarketIndex: marketId,
    ClientOrderIndex: parseInt(reqId),
    BaseAmount: safeInt(quantity / spotUnit),
    Price: priceInput,
    IsAsk: side == "SELL",
    ExpiredAt: Date.now() + 15000,
    Nonce,
    ChainId: deployment.chainId
}
txInfo = await generatePlaceOrderParam(param)
```

生成參數後先解析 JSON，要求 `ok` 爲真且 `tx_info` 是非空字符串；再向 `baseUrl + /api/v1/sendTx` 發送 `tx_type=14`、`tx_info` 和 `price_protection=false`，用時間戳、簽名和 API key 組成請求頭（`lighterSpotTradeImpl@1569–2180`）。只有 HTTP 200 且響應 `data.code=200` 才記錄成功（`@2017–2149`）。發送失敗會寫 `FS_WARNING`；特定響應 code `21104` 會把當前 nonce 清零（`@2395–2475`）。該 Spot 包裝器未顯式提供 TIF、reduce-only 或滑點字段；生成參數 helper 的默認值未在本節展開。

### Future

`lighterFutureTrade` 把調用轉給 `lighterFutureTradeImpl`。Future 讀取 `futureUnit["lighter-" + symbol]`，執行 `toSafeInt(quantity / futureUnit)`（`lighterFutureTradeImpl@276–430`）。其訂單 JSON 與 Spot 相同，但增加 `ReduceOnly` 和部署 `ChainId`；字段構造位於 `lighterFutureTradeImpl@1220–1378`：

```text
param = {
    PrivateKey, AccountIndex, ApiKeyIndex,
    MarketIndex: marketId,
    ClientOrderIndex: parseInt(reqId),
    BaseAmount: safeInt(quantity / futureUnit),
    Price: priceInput,
    IsAsk: side == "SELL",
    ExpiredAt: Date.now() + 15000,
    Nonce,
    ReduceOnly: resolvedReduceOnly ? 1 : 0,
    ChainId: deployment.chainId
}
```

`lighterFutureTradeImpl@431–467` 調用 `utils/lighter-deployments` 的 `resolveLighterReduceOnly@0–34`。該 helper 接收原始 reduce-only、`settingJSON.HL_CLOSE_ALLOW_REVERSE_POSITION` 和 `disableHlCloseReversePosition`，實際結果爲 `Boolean(reduceOnly) && (!Boolean(allowReverseClose) || Boolean(disableReverseClose))`；隨後 `lighterFutureTradeImpl@1326–1335` 把該布爾結果編碼爲請求中的數值 `1/0`。因此 `ReduceOnly` 是允許 reverse-close 時被清除的有效值，不能無條件複製 `a3`。響應碼 `21613` 進入恢復分支（`@2329–2685`）：規範化 symbol，讀取已應用的保證金模式；隔離模式無效時記錄並返回，否則讀取對應腿槓桿、標記市場僅支持 isolated，並帶保證金模式更新槓桿。

隨後調用同一 `generatePlaceOrderParam` 與 `/api/v1/sendTx` 提交流程（`@1569–2380`）；nonce分配、重發回調和本地訂單登記由該模塊管理。

## Ondo Perps

`ondoperpsSpotTrade@0–42` 直接報錯併發 `FS_WARNING`，沒有 Spot fallback。Future 的實現是 `ondoperpsFutureTrade@0–1397`。

它先解析 `stepSize`、`calcPrecision`，SR/FR 且同腿時使用 `raStepSize`/`rbStepSize`（`@48–289`），然後創建本地訂單記錄和 `clientOrderId`。請求 body 爲：

```text
allowReverseClose = Boolean(settingJSON.HL_CLOSE_ALLOW_REVERSE_POSITION)
                  && !pair.disableHlCloseReversePosition
exchangeReduceOnly = Boolean(reduceOnly) && !allowReverseClose
body = {
    clientOrderId,
    market: toOndoMarket(symbol),
    side: side == "BUY" ? "buy" : "sell",
    size: String(quantity),
    reduceOnly: exchangeReduceOnly
}
if ONDOPERPS-BUILDER-CODE:
    body.builderCode = {code: globalCode}
    if ONDOPERPS-BUILDER-FEE-BPS:
        body.builderCode.feeRateBps = parseInt(feeBps)
POST getOndoRestBase() + "/v1/perps/orders/delayed"
```

字段和 delayed endpoint 位於 `ondoperpsFutureTrade@770–914`；`exchangeReduceOnly` 在 `@298–318` 按 `Boolean(reduceOnly) && !(HL_CLOSE_ALLOW_REVERSE_POSITION && !disableHlCloseReversePosition)` 計算，reverse-close 時清除交易所 reduce-only，語義與 HL 的條件開關相同。請求使用 Ondo auth headers；成功要求 HTTP status `>=200 && <300` 且 `response.data.success` 爲真（`@1060–1180`），否則寫 `FS_WARNING`。數量是發送給 helper 的十進制字符串，靜態證據沒有顯示價格、TIF、滑點或撮合方式字段；“delayed”表示所調用接口的名稱，不足以證明最終撮合或成交確認時序。

## Jupiter（`jup`）

`jupSpotTrade` 負責 step/precision、訂單登記和調用 `realJupSpotTrade`；調用點在 `jupSpotTrade@923–956`，返回值爲假時寫警告（`@989–1129`）。實際交易 helper 爲 `realJupSpotTrade@0–1836`。

helper 只接受 `chainIndex == "501"`，否則拋出“only supports Solana”錯誤（`@86–137`）。它從 `dexCoins` 找幣，token 地址取 `address`，quote token 信息由 `getQuoteTokenInfo` 提供；token/quote decimals 通過 `getTokenDecimals` 解析。

```text
if side == BUY:
    amount = parseUnits(
        toDecimalStringByScale(quantity * price, quoteDecimals),
        quoteDecimals
    )
    quote = await jupUltraOrder(input=quoteToken, output=token,
                                amount=amount, ...)
else if side == SELL:
    amount = parseUnits(
        toDecimalStringByScale(quantity, tokenDecimals), tokenDecimals
    )
    quote = await jupUltraOrder(input=token, output=quoteToken,
                                amount=amount, ...)
require quote.transaction or quote.requestId
signed = await remoteSignerRequest(exConfig.RU, exConfig.RS,
                                   "/sign", {from: wallet, txData: quote.transaction})
require signed.data.signedTx is a string
result = await jupUltraExecute(signedTx, quote.requestId)
require result.signature
```

BUY 數量、報價和 transaction/requestId 檢查見 `realJupSpotTrade@247–443`；遠程簽名與 Ultra execute 見 `@557–790`。SELL 的數量、同樣的簽名流程和確認見 `@1043–1499`。成功返回 `fromToken`/`toToken`（`@1013–1042`、`@1786–1815`），失敗返回 undefined 或拋異常。該模塊沒有 reduce-only、TIF 或單獨的價格保護字段；報價服務的內部默認滑點沒有在本 helper 的靜態證據中展開，不能補寫。

## Uniswap V3 與 PancakeSwap V3

兩套 helper 的字節碼組織幾乎相同，分別是 `realUniswapv3SpotTrade@0–2852` 和 `realPancakeswapv3SpotTrade@0–2999`；兩個 trade wrapper 只支持 Spot，均在 `uniswapv3SpotTrade@933–951` / `pancakeswapv3SpotTrade@933–951` 調用對應 helper。兩者都從 `dexCoins` 讀取 token 的 `contractAddress`、`decimals`、quote decimals 與 native coin 信息。

執行順序爲：

```text
chain = coin.chainIndex
provider = getProvider(chain)
quoteToken = getQuoteTokenInfo(chain, coin.quote)
feeTier = coin.v3FeeTier or await probeFeeTier(provider, token, quoteToken)

if side == BUY:
    amountIn = parseUnits(quantity * price, quoteDecimals)
    quote = await getQuote(...)
    amountOutMinimum = floor(
        quote.amountOut * (10000 - 100 * parseFloat(coin.slippage or "0.5"))
        / 10000
    )
    await checkAllowance/approveToken(quoteToken, amountIn)
    tx = {tokenIn: quoteToken, tokenOut: token, fee: feeTier,
          recipient: wallet, amountIn, amountOutMinimum}
else:
    amountIn = parseUnits(quantity, tokenDecimals)
    quote = await getQuote(...)
    amountOutMinimum = quote-based slippage floor
    await checkAllowance/approveToken(token, amountIn)
    tx = {tokenIn: token, tokenOut: quoteToken, fee: feeTier,
          recipient: wallet, amountIn, amountOutMinimum}
```

Uniswap 的 BUY amount/allowance/swap 字段在 `realUniswapv3SpotTrade@480–936`，其中 `slippage` 默認 `0.5` 位於 `@800–824`，交易對象字段爲 `@866–910`；廣播、等待和 receipt 狀態檢查位於 `@913–1105`。SELL 分支從 `@1573` 開始，另一套 allowance、amountOutMinimum 與廣播檢查延續到 `@2178`。成功 receipt `status=1` 後把 `fromToken`、`toToken`、`fee`、`feeCoin` 返回（`@1107–1489`）；失敗會清除 quote allowance 緩存並返回 undefined。

Pancake 的對應偏移爲 BUY `realPancakeswapv3SpotTrade@480–996`，默認滑點讀取 `@800–824`，deadline/交易對象在 `@866–970`；deadline 計算是 `floor(Date.now()/1000) + 1800`（`@903–954`）。BUY receipt 狀態在 `@1030–1165`；SELL 從 `@1633` 開始，deadline 在 `@1950–2102`，狀態檢查在 `@2167–2298`。Pancake 使用 `pcsv3FeeTier` 與 `pcsv3QuoteAllowance` 等獨立緩存字段。

這些模塊沒有 reduce-only、TIF 或 CEX 意義上的訂單狀態；鏈上成功是交易 receipt 的 `status=1`。原生 token 地址、鏈配置和池子是否存在仍由運行時 `chainIndex`、`dexCoins`、quoter 與 provider 決定，靜態報告不把任意地址映射成事實。

## OKX DEX

`okxdexSpotTrade` 是 Spot 包裝器，真實交易在 `realOkxdexSpotTrade@0–5464`。helper 先從 `dexCoins` 查 coin，把 `chainIndex` 寫入 coin，隨後按 `isSolanaChain(chainIndex)` 和 signer 返回的 `ownerEvmAddress`/`ownerSolAddress` 選擇 EVM 或 Solana 分支（`realOkxdexSpotTrade@86–687`；`isSolanaChain@0–23` 只把字符串 `501` 判爲 Solana）。

OKX quote/swap API helper `getSwapTransaction@0–420` 通過 `/api/v6/dex/aggregator/swap` GET，請求字段包括 `chainIndex`、from/to token address、amount、user wallet 和 `slippagePercent`；缺省滑點參數爲 `0.5`。BUY 在 `realOkxdexSpotTrade@687–2894` 取得 quote token、按 quote decimals 將 `quantity*price` 轉整數，並在 EVM 路徑執行 allowance 檢查/批准；SELL 在 `@2895–4254` 按 token decimals 將 quantity 轉整數並執行相同的 allowance 流程。

```text
swapTx = await getSwapTransaction(chain, from, to, amount, wallet,
                                   coin.slippage or 0.5)
if isSolana:
    tx = await buildAndBroadcastSolanaTransaction(swapTx)
    status = await waitForSolanaTransaction(tx.txHash)
else:
    tx = await buildAndBroadcastTransaction(chain, swapTx, ...)
    status = await waitForEvmReceipt(provider, tx.txHash)
if status indicates success:
    return {fromToken, toToken, fee, feeCoin}
return undefined
```

EVM allowance/approve helper 的調用點在 `realOkxdexSpotTrade@3186–3417`，swap API 參數在 `@3417–3512`。Solana 廣播與 RPC fallback 在 `@3512–4000`；EVM 廣播、receipt 和失敗清理在 `@3580–4254`。receipt/RPC 成功後才構造 token 數量結果，隨後可調用 swap API tracking 作爲補充跟蹤（`@4044–4941`、`@4254–4610`）。該模塊沒有 reduce-only、TIF 或 CEX 訂單字段；鏈上最終性取決於運行時 RPC/API 響應，未做聯網驗證。

## Binance Stock（`binance-s`）

`binanceSSpotTrade@0–1787` 在發單前執行市場關閉、報價過期或方向不可交易檢查（`@109–208`），取得 `spotStepSize` 或普通 `stepSize`，並用 `calcPrecision` 處理數量（`@209–305`）。symbol 先按 `logicalSymbol`、source/mapped name 和大寫規則轉換；相關 normalize helper 是 `utils/binance-s:normalizeSymbol@0–17`、`stripSyntheticUsdt` 和 `getBinanceSSourceNameRate`。

它把訂單放入內存/待決表後，調用 `buildBinanceSMarketOrderParams`：

```text
params = {symbol, side, quantity, price, clientOrderId}
params.symbol = normalizeSymbol(params.symbol)
params.quoteAsset = BINANCE_S_QUOTE_ASSET
if side == BUY:
    params.notional = toSafeNumber(quantity * price
                                   * (1 + buyBufferRate), 2)
    params.walletType = BINANCE_S_DEFAULT_WALLET_TYPE
else:
    params.quantity = toSafeNumber(quantity, 12)
POST /sapi/v1/equity/order/place
```

請求對象和 BUY/SELL 單位見 `utils/binance-s:buildBinanceSMarketOrderParams@0–318`；wrapper 調用和 body 參數見 `binanceSSpotTrade@1007–1088`。因此這裏的 BUY `price` 是爲了形成 quote notional，不是發送限價單價格；SELL 的數量是股票/基礎資產數量。靜態 body 中未見 reduce-only、TIF 或滑點字段。

響應只有 `status == "S"` 且有 `orderId` 才接受（`binanceSSpotTrade@1129–1238`）。接受後綁定 order ID，消費已緩衝的 terminal report 並 settle（`@1243–1448`）。響應狀態 `F` 被 `isDefinitiveBinanceSPlaceResponseFailure@0–20` 歸爲 definitive；網絡、空響應或其他未知情況標記 `submissionUnknown` 並禁用自動重試（`binanceSSpotTrade@1452–1765`）。這套 unknown 分流不能等同於訂單已拒絕或已成交。

## Bitget-r（`bitget-r`）

`bitgetRSpotTrade@0–1460` 先從 `getBitgetRSourceNameRate` 與 product metadata 得到 symbol/step，並用 `calcPrecision`、quote precision 和 `spotPrice` 生成下單量（`@58–206`）。參數映射可由 `strategy-utils` 的 `tradeSpot` 確認：它先把傳入價格寫入 pair metadata 的 `spotPrice`，再把 symbol、side、quantity 和該 metadata 轉給 adapter（`tradeSpot@0–5`、`@137–166`）。因此 Bitget-r 中 `a1` 是 side、`a2` 是 quantity、`a3.spotPrice` 是現貨價；BUY 的靜態算式是 `toSafeNumber(normalizedQuantity * spotPrice * 1.0016, quotePrecision)`（`bitgetRSpotTrade@151–249`）。SELL 分支爲 `toSafeNumber(normalizedQuantity * rate, 12)`，其中 `rate` 來自 `getBitgetRSourceNameRate(...)`，`12` 是小數精度位數（`@251–279`）。

訂單先寫入 `addPendingOrder` 和 `db.addOrder`（`@628–824`），然後發送：

```text
apiQty = side == BUY
    ? toSafeNumber(normalizedQuantity * spotPrice * 1.0016, quotePrecision)
    : toSafeNumber(normalizedQuantity * rate, 12)
POST /api/v3/trade/place-reality-order
{
    category: spotMarginType == "cross" ? "MARGIN" : "SPOT",
    symbol,
    side: side.toLowerCase(),
    qty: String(apiQty),
    clientOid
}
```

body 構造在 `bitgetRSpotTrade@890–923`；`category` 只有 `spotMarginType == "cross"` 時爲 `MARGIN`，否則爲 `SPOT`。請求經 `scheduleBitgetRTradeRequest@1025–1039` 調度。成功只接受 `response.data.code == "00000"`（`@1097`），否則拋 Error/寫 `FS_WARNING` 並由回調處理 pending 狀態。未見 reduce-only、TIF 或滑點字段；symbol 的 native/source mapping 來自 helper，不能僅憑該模塊推斷 Bitget-r 的完整產品單位。

## Gate CFD（`gate-cfd`）

`gateCfdFutureTrade@0–997` 只有 Future/CFD 分支。它從 `getGateCfdSourceNameRate` 得到 symbol 和 rate，取得 `calcPrecision` 與 `getGateCfdContractVolume`，再把基礎數量和價格換算爲 CFD lot/價格；`toSafeNumber(..., 10)` 中的 `10` 是保留精度位數，不是額外乘數：

```text
contractVolume = getGateCfdContractVolume(symbol)
normalizedQuantity = calcPrecision(quantity, step)
lotVolume = toSafeNumber(normalizedQuantity * rate / contractVolume, 10)
effectivePrice = parseFloat(futurePrice or spotPrice)
price = toSafeNumber(effectivePrice / rate, 10)
sideCode = side == "BUY" ? 2 : 1
closeLookupSideCode = sideCode == 2 ? 1 : 2
isClose = Boolean(reduceOnly)
opt = isClose ? 1 : 0
```

數量、價格和 side/open 映射見 `gateCfdFutureTrade@97–327`：數量是歸一化 quantity 乘 source rate 再除 contract volume，價格是輸入價格除 source rate（`@126–216`）。open 直接進入提交數組；close 先調用 `findGateCfdClosePositions(symbol, closeLookupSideCode, lotVolume)` 刷新權威倉位（`@364–429`），這裏傳入的是與 open `sideCode` 相反的 1/2 代碼，而不是原始 sideCode；沒有匹配 position 時返回失敗（`@570–727`）。超過可提交範圍時將 lot 拆成多個 chunk，並逐個調用 `submitGateCfdTradeOrder`。

每個 chunk 使用 `t-gcfd-<shortUUID>` 作爲請求 ID，在本地訂單和 pending 記錄中保存 source symbol、source volume、source price、contract volume，以及 `positionId`（`submitGateCfdTradeOrder@362–740`）。請求路徑與 body：

```text
if close:
    POST /api/v4/tradfi/positions/{positionId}/close
    {close_volume: String(sourceVolume)}
else:
    POST /api/v4/tradfi/orders
    {price: String(sourcePrice), side, symbol, volume: String(lotVolume)}
```

路徑/body 構造見 `submitGateCfdTradeOrder@767–1048`，Gate HMAC 簽名及請求頭在 `@903–1048`。響應 HTTP 200 後，close 必須有 `data.data.id`，記錄“close accepted, waiting ws fill”並安排 watchdog；open 記錄 queue ID（`@1082–1417`）。其他響應寫失敗，異常記錄 API path/body 診斷。close watchdog 會等待 WS 成交或恢復查詢；這不是靜態證據能證明的最終成交保證。模塊沒有顯式 TIF 或滑點；price 是換算後的 CFD 請求價格，不應解讀爲普通 Spot 限價字段。

## 可遷移的共同觀察與邊界

1. **數量單位不能跨模塊複用。** Hyperliquid 直接發送 `sz`，Lighter 把數量除 unit 後轉整數，Jupiter/OKX/兩個 V3 helper 使用 token decimals 轉最小單位，Binance Stock 的 BUY/SELL 單位相反，Gate CFD 還經過 source rate 與 contract volume 換算。任何統一數量函數都必須先確定產品與方向單位。
2. **鏈上“成功”與交易所“接單”不是同一事實。** DEX helper 通常等待 receipt/RPC；Ondo 返回 delayed API 的 success；Binance Stock 的 `status=S` 只是訂單接受，後續 buffered report 才能給出終態；Gate CFD close 的 HTTP 200 只是接受，WS fill/watchdog 仍在後面。
3. **靜態證據沒有補出未觀察字段。** HL明確攜帶IOC/滑價，HL/Lighter Future/Ondo Future還帶條件處理後的reduce-only；鏈上swap有各自滑點/minimum-output，Gate CFD有換算後的請求價格，不能概括成所有其他模塊都沒有價格或滑點。helper 內部 API 的默認行爲、動態產品目錄、RPC 最終性、賬戶權限、上游錯誤碼全集和實盤成交時序均未聯網驗證。
4. **地址與鏈配置保持運行時來源。** `contractAddress`、`chainIndex`、`dexCoins`、quote token、fee tier 和 signer 地址來自配置、目錄或 helper；本報告不把某個動態值寫成固定原生地址。
5. **本報告只記錄 Astro v1.9.16。** 它用於和 arbitern 的領域模型、Ports 和 Adapter 邊界對照，不改變 `docs/order-execution.md`、交易運行時或任何生產下單語義。
