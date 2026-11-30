# Astro v1.9.16：服務端特殊 venue 費率展示

本章只記錄 `astro-server/src/utils/services` 中 Hyperliquid、Lighter、Ondo Perps、Gate CrossEx、Kraken Futures 和 Deribit 的費率/標記價展示輔助。它們服務管理端顯示和緩存，不是 WebSocket BBO、賬戶私有流、歷史資金費落賬或下單事實源。普通 CEX 服務見[服務端行情](server-market-data.md)。

## 共同返回與緩存語義

費率先經共享 `formatFundingFee` 轉成百分數顯示：非零數值按可選除數換算、乘 100、保留 3 位並去尾零；零顯示爲 `"0"`，缺失通常顯示 `"--"`。標記價偏離由 `calculateIndexDiff(mark,index)` 計算爲 `((mark-index)*100/index).toFixed(4)` 後轉數值；缺值、非正值或 `NaN` 爲 `"--"`。

多數 CEX 風格 helper 的顯示元組爲：

```text
["fundingPercent/periodHours h/capPercent", indexDiffPercent]
```

服務的緩存是進程內 `Map`，時間判斷爲 `age < TTL`；同一 key 有在途 Promise 時複用它。請求失敗會在緩存中寫入帶時間的 fallback，避免把異常誤當作零費率。下表是本章能從常量和分支直接確認的時間量：

| 服務 | 目錄/全量緩存 | 逐標的緩存 | 限流、退避或共享請求 |
|---|---:|---:|---|
| Gate CrossEx | market map 30,000ms | 6,666ms | 請求間至少 1,100ms；429/限速後退避 20,000ms；有舊 map 時優先返回舊值 |
| Kraken | instruments 300,000ms | 6,666ms | instruments 單飛 |
| Deribit | 無額外目錄 helper | 6,666ms | 每標的請求；失敗寫 fallback |
| Hyperliquid | `metaAndAssetCtxs` 30,000ms（按 dex key） | 6,666ms | meta 請求按 dex key 單飛 |
| Lighter | funding-rates 列表 30,000ms（按 deployment） | 6,666ms | 列表請求單飛 |
| Ondo Perps | contracts 30,000ms | 6,666ms | contracts 請求單飛 |

這些 TTL 是調用驅動的命中窗口，不是後臺固定週期；緩存命中不會發請求。有 `inflight` 狀態的 helper 會複用同一份在途 Promise，Deribit 只有逐標的結果緩存，沒有額外的目錄請求或單飛狀態。

## Gate CrossEx

`gate-crossex-funding` helper 提供三類語義：`resolveGateCrossExFundingUnderlying` 和 `resolveGateCrossExSpotBorrowUnderlying` 從映射中解析底層標的；`isGateCrossExNativeFundingExchange` 判斷原生費率交易所；`isGateCrossExFundingExchange` 接受原生集合或 CrossEx exchange-type map。`mergeGateCrossExFundingData(a,b,...)` 對兩腿的顯示數組取有值的一側，並以 `/` 合併 source 部分；沒有有效顯示值時保留 `"--"`。`splitFundingDisplay` 只接受恰好三個 `/` 段，`hasDisplayValue` 會拒絕空串、`--` 和 `--h`。

`gateCrossexFundingService` 的核心請求是 Gate CrossEx 的簽名 GET：

```text
GET https://api.gateio.ws/api/v4/crossex/market/funding_info
```

請求前通過 `gateCrossExSignedGet` 讀取安全 key、生成秒級 timestamp，並以 Gate CrossEx 的 GET/path/query 簽名規則添加認證頭；報告只證明簽名流程，不包含 key 或簽名值。market map 從簽名接口讀取後緩存 30 秒；單飛 Promise 防重複請求，`waitForFundingInfoSlot` 保證相鄰 funding_info 請求間隔至少 1,100ms。HTTP 429 或可識別限速錯誤設置 20 秒 backoff；舊 market cache 存在時記錄診斷並繼續用舊 map，否則在 backoff 內拋錯。

funding_info 記錄先以 `symbol` trim/uppercase 建 `fundingBySymbol`，再按 `toGateCrossExFutureSymbol` 的規範化符號取值。原記錄字段是 `funding_rate` 和 `funding_interval`；`formatFundingDisplay` 輸出 `formatFundingFee(funding_rate)/<hours>h/--`，其中小時數由 `funding_interval/3600` 得到。服務級錯誤 fallback 固定爲 `["--/--/--", "--"]`。每個 symbol 的格式化結果緩存 6,666ms；symbol 轉換、接口錯誤或不支持的 exchange 走該 fallback，並把錯誤 fallback 寫入緩存。`_expireCachesForTest` 只用於測試令緩存失效。

## Kraken Futures

`krakenService` 使用：

```text
GET https://futures.kraken.com/derivatives/api/v3/instruments
GET https://futures.kraken.com/derivatives/api/v3/tickers/<encoded-symbol>
```

目錄響應必須是 HTTP 200、`result="success"` 且 `instruments` 爲數組，目錄緩存 300,000ms；ticker 的 `result` 同樣必須成功。輸入符號 trim/uppercase 後將 `BTC` 規範成 Kraken 的 `XBT`，最終組裝 `PF_<BASE>USD`。ticker 使用 `fundingRate`、`indexPrice`、`markPrice`；目錄匹配項可提供 `maxRelativeFundingRate`。目錄缺失時最大費率段爲 `--`，週期使用常量 fallback **1 小時**；可用時顯示：

```text
[formatFundingFee(Number(fundingRate) / Number(indexPrice)) + "/1h/" +
 formatFundingFee(maxRelativeFundingRate),
 calculateIndexDiff(markPrice, indexPrice)]
```

`calculateKrakenRelativeFundingRate@0–63` 要求 fundingRate/indexPrice 都有限且 indexPrice>0，然後以 fundingRate/indexPrice 得到相對費率；不能直接把 fundingRate 當比例。每標的結果緩存 6,666ms。符號轉換失敗發生在緩存key建立前，直接返回 `["--/--/--","--"]`；請求失敗會緩存該fallback。

## Deribit

`deribitService` 將 BTC/ETH 等 base 映射爲 Deribit 的 `<BASE>_USDC-PERPETUAL`，並調用：

```text
GET https://www.deribit.com/api/v2/public/ticker?instrument_name=<encoded>
```

響應必須是 HTTP 200 且 `result` 爲對象。使用 ticker 的 `current_funding`、`mark_price`、`index_price`；週期是代碼常量 fallback **8 小時**，沒有目錄上限段，因此顯示結構爲：

```text
[formatFundingFee(current_funding) + "/8h/--",
 calculateIndexDiff(mark_price, index_price)]
```

結果按規範化 instrument key 緩存 6,666ms。空/非法市場符號、HTTP 狀態、缺 result 或請求異常都會寫入 fallback；單次失敗不會清掉其他標的緩存。

## Hyperliquid 與 HL DEX 映射

`hl-dex-map` 的 `normalizeCoin` 會 trim、uppercase 並去掉 `USDT`；`getLegCoin` 對 `SR/FR` 的 `a` 腿取 `raname`、`b` 腿取 `rbname`，其餘取 `name`。`getMappedHlDex` 只接受 source 中 `:` 前的前綴並將其轉小寫，返回 `{dex,source}`；沒有 `:` 或沒有可用映射時返回 null。`getEffectiveHlDex` 僅對 HL/hyperliquid 且對應腿允許的策略類型使用 `HlDex<leg>` 映射，並要求 dex 位於 `SUPPORTED_HL_DEXES`；映射衝突由 `assertNoHlDexMapConflict` 直接拋錯，不能靜默選擇一份。

`hlService.fetchMetaAndAssetCtxs` 對默認 dex POST：

```json
{"type":"metaAndAssetCtxs"}
```

對命名 dex POST：

```json
{"type":"metaAndAssetCtxs","dex":"<dex>"}
```

目標爲 `https://api.hyperliquid.xyz/info`，請求帶共享 timeout 與 AbortSignal。響應必須是長度爲 2 的數組 `[universe, assetCtxs]`；`findHlAssetContext` 跳過 `isDelisted`，按規範化 name（並處理 `dex:coin` 的尾段）尋找與 symbol 對應的 universe/context。meta 快照按 `dex || ""` 緩存 30,000ms並複用在途請求。

隨後以 `${dex || "default"}:${symbol}` 爲 key 緩存 6,666ms，取 context 的 `funding`、`markPx`、`oraclePx`。展示元組固定使用代碼中的 **1h/4** 段：

```text
[formatFundingFee(funding) + "/1h/4",
 calculateIndexDiff(markPx, oraclePx)]
```

無有效context時正常組裝帶固定週期/上限的 `--/1h/4` 與 `--`；外層異常catch的數組常量則是 `["--/--/--","--"]`。請求失敗不會用另一個dex的context代替當前key。

## Lighter

Lighter 的 funding helper 先按 deployment 查 `LIGHTER_API_BASES`；未知 deployment 直接拋 `unsupported Lighter deployment`。已知 deployment 的映射值本身就是 REST 根地址，調用：

```text
GET <LIGHTER_API_BASES[deployment]>/api/v1/funding-rates
```

報告可確認路徑會把 deployment 前綴與 `/api/v1/funding-rates` 拼接，未發現額外 query 參數。響應要求 HTTP `ok`、JSON `code === 200` 且 `funding_rates` 爲數組；`getFundingRates` 按 deployment 緩存整張列表 30,000ms並複用在途請求。`fetchLighterData` 去掉輸入中的 `USDT`，以 `${deployment}:${coinSymbol}` 緩存 6,666ms，然後選 `symbol === coinSymbol && exchange === "lighter"` 的記錄。

選中記錄的 `rate` 以**除數8**交給 `formatFundingFee`，即 `parseFloat((rate/8*100).toFixed(3))`；不是8位小數精度。結果數組有兩項，第二項在數組常量中固定爲 `"--"`，上限段固定 `0.5`：

```text
[formatFundingFee(rate, 8) + "/1h/0.5", "--"]
```

第二項不含 mark/index 數據。列表請求經 allSettled 失敗或沒有匹配記錄時，正常組裝 `["--/1h/0.5","--"]`；外層異常 catch 則緩存 `["--/--/--","--"]`（fetchLighterData@345–494及@495後的數組常量）。

## Ondo Perps

`ondoperpsService` 的 REST 根由 `ONDOPERPS_REST_BASE` 注入，缺省爲 `https://api.ondoperps.xyz`。合約目錄請求爲：

```text
GET <ONDOPERPS_REST_BASE>/v1/perps/contracts
```

目錄響應必須 HTTP `ok`，JSON `success` 爲真且 `result` 爲數組；contracts 緩存 30,000ms並有單飛 Promise。`toOndoMarket` 將輸入去掉 `USDT` 後補成 `<BASE>-USD.P`，從目錄中按 `market` 精確匹配。

每標的結果緩存 6,666ms。費率優先取 truthy 的 `nextFundingRate`，否則取 `fundingRate`；標記價必須同時有正的 `lastPrice` 與 `indexPrice`，偏離計算爲 `((lastPrice-indexPrice)*100/indexPrice).toFixed(4)` 後轉爲數值。元組爲：

```text
[formatFundingFee(rate) + "/1h/" + formatFundingFee("0.01"),
 indexDiffPercent]
```

`formatFundingFee("0.01")` 的顯示結果是 **1**，因此第三段實際爲 `/1h/1`，不是 `/1h/0.01`。目錄請求由 allSettled 包裝，失敗或找不到market時正常返回 `["--/1h/1","--"]`；外層異常catch返回 `["--/--/--","--"]`（fetchOndoperpsData@317–611、@612–750及數組常量）。價格無效只保留第二項`--`，不抹掉已取得的費率。

## 失敗語義與邊界

這些服務把網絡、HTTP、業務狀態、符號轉換、目錄匹配和字段解析錯誤統一降級爲展示 fallback，並在各自緩存中帶時間保存；只有明確的 deployment、unsupported exchange 或 HL 映射衝突屬於同步拋錯。緩存、fallback 和顯示元組都不能被提升爲交易可用性證明，也不能替代 BBO、賬戶餘額、持倉或成交事實。

複覈證據：

* `/tmp/astro-spec-full/astro-server__src__utils__services__gateCrossexFundingService.constants.readable.txt`
* `/tmp/astro-spec-full/astro-server__src__utils__services__krakenService.constants.readable.txt`
* `/tmp/astro-spec-full/astro-server__src__utils__services__deribitService.constants.readable.txt`
* `/tmp/astro-spec-full/astro-server__src__utils__services__hlService.constants.readable.txt`
* `/tmp/astro-spec-full/astro-server__src__utils__services__lighterService.constants.readable.txt`
* `/tmp/astro-spec-full/astro-server__src__utils__services__ondoperpsService.constants.readable.txt`
* `/tmp/astro-spec-full/astro-server__src__utils__gate-crossex-funding.constants.readable.txt`
* `/tmp/astro-spec-full/astro-server__src__utils__hl-dex-map.constants.readable.txt`
