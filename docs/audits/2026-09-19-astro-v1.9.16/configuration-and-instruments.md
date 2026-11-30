# Astro v1.9.16：策略配置、幣對映射與交易規則

返回[總入口](README.md)。

本文只記錄 v1.9.16 發佈包中配置、幣對解析、instrument 元數據、數量刷新及 REST 輔助函數的靜態行爲。證據來自 `astro-core/src/utils/strategy-config.jsc`、`update-coin-pair.jsc`、`coin-instruments.jsc`、`map-config.jsc`、`market-symbols.jsc`、`exchanges.jsc`、`rest-api.jsc` 與 `service.jsc` 的 V8 反彙編及 readable dump；函數後的 `@` 數字是反彙編函數內部偏移，不是源碼行號。

沒有啓動 Astro、連接交易賬戶或訪問這些上游端點。URL 表示代碼中硬編碼或拼接出的請求目標，不表示該目錄、幣種、賬戶權限或交易狀態在調查時可用。

## 處理鏈

發佈包把配置和執行規則拆成幾個共享模塊，策略模塊再調用它們：

```text
safe strategy/config input
        │
        ▼
strategy-config.normalizePairItem / parseStrategy
        │  type, leg, margin, symbol, ratio and conflict checks
        ▼
map-config + market-symbols
        │  source name, mapped name, rate, HL DEX, trade/data symbol
        ▼
coin-instruments.initCoinInstruments / getCoinInstrument
        │  step, minimum quantity and order maximum per leg
        ▼
service.calcMinMaxQty
        │  strategy notionals, price/rate conversion and per-leg fields
        ▼
strategy-SF/FF/FS/SR/FR/SS + applyInstrumentMinQty
```

`strategyConfig` 是進程內對象。解析會把輸入對象規範化並補字段；隨後 instrument 初始化只爲活動且未刪除配置中實際引用的交易所和產品加載目錄。配置、映射和 instrument 的生命週期因此不是一個“全市場先加載，再按需查詢”的靜態表。

## 配置模型與規範化

### 類型和標的

`normalizePairItem@0–5357` 要求每項是對象且 `id` truthy，允許的類型是 `SF`、`FF`、`FS`、`SR`、`FR`、`SS`。`name` 轉爲大寫並去首尾空格；`aMarketSymbol`、`bMarketSymbol` 若存在則轉字符串、大寫、去空格，否則寫爲 `null`。`aHlDex`、`bHlDex` 經過 `normalizeHlDex`。`openPosition`、`closePosition`、`maxTradeUSDT` 用 `parseFloat`，空、`null` 或未提供的 `stopLoss` 變爲 `NaN`，非空值用 `parseFloat`；非空 `name` 自動補 `USDT` 後綴。

六類的標的字段含義不同：

| 類型 | A/B 交易產品 | 標的字段 | 數量/方向相關校驗 |
|---|---|---|---|
| `SF` | Spot / Future | 共享 `name` | `openPosition > closePosition` |
| `FF` | Future / Future | 共享 `name`，可由兩腿 future symbol 覆蓋 | `openPosition > closePosition` |
| `FS` | Future / Spot | 共享 `name` | `openPosition > closePosition` |
| `SS` | Spot / Spot | 共享 `name` | `openPosition > closePosition`；兩腿各自 margin 可獨立配置 |
| `SR` | Spot / Future | `raname`、`rbname`，由 `name` 按 `-` 分割 | `openPosition < closePosition`；`stopLoss` 可缺省；有限值若 ≤ 0 則拒絕 |
| `FR` | Future / Future | `raname`、`rbname`，由 `name` 按 `-` 分割 | `openPosition < closePosition`；`stopLoss` 可缺省；有限值若 ≤ 0 則拒絕 |

`SR`/`FR` 會把分割出的兩側名稱再次大寫、去空格並補 `USDT`，兩邊都必須非空。共享名稱只用於普通類型；後續 `getLegCoin` 對 `SR`/`FR` 的 A/B 分別讀取 `raname`/`rbname`。

`aMarketSymbol` 和 `bMarketSymbol` 只允許在對應 Future 腿上使用。對 OKX future 交易所，顯式 symbol 會經過 `fromOkxFutureInstId` 轉成內部可用表示。Gate CrossEx 會在兩腿涉及該產品時調用 `assertGateCrossExMarket`；這類 symbol、spot margin 和產品組合約束是在配置解析階段拋錯的。

### 交易所、現貨和 HL DEX 門禁

解析器根據腿的 Spot/Future 性質檢查產品能力。配置中 A 爲 Spot 時，`buyEx` 必須屬於支持現貨的集合；B 爲 Spot 時，`sellEx` 必須屬於支持現貨的集合。`aHlDex` 只能出現在 Hyperliquid Future A，`bHlDex` 只能出現在 Hyperliquid Future B；其它腿或其它交易所會拋錯。

`SS` 的 `aSpotMarginType`、`bSpotMarginType` 分別規範化爲 `spot`、`cross` 或 `isolated`，並逐腿調用 `assertSpotMarginType`。非 `SS` 類型使用共享 `spotMarginType`，非 Spot 類型會清掉這些現貨 margin 字段。可見的特殊門禁包括：

* Gate CrossEx 必須使用 `spot`，否則報 “CrossEx margin trading is not enabled”。
* `bitgetr` 不允許 `isolated` 現貨 margin。
* 其它產品按每個交易所的支持集合檢查，不支持的模式或類型直接拋出，而不是改成最接近的默認值。

`map-config.isInvalidMapEntry` 還會拒絕不支持的映射：`gc-kraken`、`gc-hl`、`gc-lighter` 只接受 Future，`bitgetr` 與 `binances` 只接受 Spot。無效 map 項會被記錄並忽略；同一 exchange/type 下的 source 或 mapped 名稱重複則拋錯。

### FR 比例、閾值和模式字段

`positionValueRatio` 只有 FR 使用。`getRequestedPositionValueRatio` 接受有限的 `[0.1, 10]`，非法值回退爲 `1`；`updateCoinPair` 把有效的 `1` 存成 `null`，其它有效值保留。`normalizePairItem` 還要求：

* FR 比例不爲 1 時，`maxNotional` 與 `maxTradeUSDT` 至少覆蓋 `minNotional × max(ratio, 1 / ratio)`。
* FR 不允許 `stepOpen`、`stepClose` 或 `usdcNoTrade`。
* SF/FF/FS/SS 要求開倉閾值嚴格大於平倉閾值；SR/FR 要求嚴格小於。
* `status` 只有布爾值才直接保留，否則默認爲 `true`；`disableOpen`、`disableClose` 非布爾時默認爲 `false`。
* `leverage` 默認字符串 `"1"`。`independentLeverageSide` 和 `independentLeverage` 必須同時提供；side 轉小寫、value 去空格，且只能用於 Future 腿，value 必須是正整數字符串。
* `stepOpen` 與 `stepClose` 只對 SF/FF/FS/SS 生效；每個數組長度爲 1–500，position 必須可解析，limit 必須爲正整數。其它值清爲 `null`。
* `boostMode`、`slowMode` 只接受布爾或 `null`，同時爲 truthy 時兩者都清除；`abFirst` 只接受 `a`/`b`，`fullToDisableOpen` 只接受 `true`/`null`。
* FF 的 `transferShortAtoB`、`transferLongBtoA` 只接受布爾值；兩個同時爲真時一起清除，非 FF 類型一律清除。
* `priceAlert` 必須解析爲至少 `0.0001`，`greaterPriceAlert`/`lessPriceAlert` 非數字清爲 `null`；`priceAlertOnlyRise` 只保留 `true`。`startTime` 用 `parseInt`，缺省爲 `0`。

### 同交易所 Future 組合

當 FF/FR 兩腿是同一交易所時，解析器還要求可區分的市場：Hyperliquid 必須有不同的 A/B DEX 市場；其它交易所至少需要一個顯式 delivery symbol，且 A/B market symbol 不能相同。該檢查用於防止兩個邏輯腿解析到同一個合約，並不是對價格或盤口可交易性的證明。

## 解析生命週期與衝突

`parseStrategy` 對空數組返回 `{ idMap: new Map() }`。非空時逐項執行：

1. 用 `id` 檢查重複，重複立即拋出 `Coin pair ID CONFLICT!`。
2. 調用 `normalizePairItem`，因此上述產品、margin、symbol、ratio、閾值和字段校驗都發生在進入 map 前。
3. 把規範化對象放入 `idMap`。
4. 按普通 `name` 建立同名數組；SR/FR 另外按 `raname`、`rbname` 建立兩側數組。
5. 使用 `getPairConflictKey` 檢查完整重複。key 順序是 `name + raname + rbname + type + buyEx + sellEx + aMarketSymbol + bMarketSymbol + aHlDex + bHlDex`；缺失可選值使用空字符串。匹配 key 會拋重複衝突。

同名分組不是衝突本身；衝突 key 還包含類型、交易所、顯式市場和 HL DEX。由此，名稱相同但類型或市場不同的配置可以共存，而規範化後完整身份相同的配置不能共存。

完整性校驗失敗分支的 111ms 定時器見[共享服務](shared-services.md)，不屬於正常配置或 instrument 刷新。

## `updateCoinPair` 與數量刷新

### 更新語義

`updateCoinPair` 將新配置合併到現有 pair：

* 只有 `adjustParams.ts` truthy 時複製 `adjustParams`，否則寫 `null`。
* `minNotional` 或 `maxNotional` 任一變化時清除 `minQty`、`maxQty` 以及 `ra/rb` 兩側的緩存數量，迫使下一次 instrument/price 計算重新生成。
* 複製並解析 `openPosition`、`closePosition`、`maxTradeUSDT`、`startTime`、`stopLoss`、狀態、開平禁用標誌、margin 字段、價格提醒、模式、階梯數組和 leverage。
* 缺省 `minNotional` 爲 `12`，缺省 `maxNotional` 爲 `100`；缺省 leverage 優先沿用舊值，再回退到 `"1"`。
* `stepOpen`/`stepClose` 只有數組且長度 1–500 才保留；其它值爲 `null`。`positionValueRatio` 經過同一 `[0.1,10]` 規則，比例 1 存爲 `null`。
* SR/FR 的 `regressionValue` 只保留有限正數；`rateMultiply` 缺省 `1`。兩個 transfer flag 只保留布爾值，並且互斥。
* `disableOpen`、`disableClose` 與 `status` 只保留布爾值；非布爾狀態默認爲啓用。
* 當 `maxTradeUSDT` 低於當前最低門檻時，清除 `reachLimitNotify`；普通類型重新檢查開平順序，錯誤時把 status 設爲 false。

如果 pair 的 A、B 兩腿都可用，更新過程調用注入的 `calcMinMaxQty`；只有一腿可用時不強行計算。該分支說明配置更新和 instrument 可用性是兩個階段，更新成功不代表數量已準備好。

### `calcMinMaxQty`

`service.calcMinMaxQty@0–1769` 在 Lighter pair 被暫停時返回。`adjustParams` 僅當 `!done && ts && Date.now() > parseInt(ts)` 才消費；open/close/min/max 各自 truthy 才覆蓋，因此數值 0 不覆蓋。消費後設 `done=true`，清掉 `minQty/maxQty`。

1. `parseFloat(minNotional)||12`、`parseFloat(maxNotional)||100`。HTX 任一 Spot 腿把 min 至少抬到 12；任一 HL 腿把 min 至少抬到 13，並把 max 至少抬到 min。
2. SR/FR 若共享 `name` 非空則拋錯。按每腿 S/F、source mapping 和顯式 market symbol 得到實際 instrument symbol 及換算率 `rA/rB`；顯式市場使用 `getMarketSymbolRate`，其餘使用 source rate。
3. 每腿解構 **`[step, maxOrder, minNotional, minQty]`**；返回數組可只有兩項。第 3 項是金額，第 4 項纔是幣數量，不能當作三元組。
4. `stepA=parseFloat(stepAraw)/rA`、`maxA=parseFloat(maxAraw)/rA`、`minA=(parseFloat(minQtyAraw)||0)/rA`，B 同理。金額下限 `n=max(parseFloat(nA||0)||0,parseFloat(nB||0)||0)` 不除以 mapping rate；僅當 `n>當前minNotional` 才把 min 寫爲字符串 `n+""`，並在 max<n 時抬高 max。
5. SR/FR 保存獨立 `ra/rbStepSize`、`ra/rbOrderMaxSize`、`ra/rbMinSize`。SF 保存 A 的 `spotStepSize`；FS 保存 B；SS 保存兩側 `a/bSpotStepSize`。普通四類再合併 `stepSize=max(stepA,stepB)`、`orderMaxSize=min(maxA,maxB)`、`minSize=max(minA,minB)`。

這裏**不讀取盤口價格，也不生成最終 `minQty/maxQty`**；名義金額除價格、按步長取整及 `applyInstrumentMinQty` 屬於後續策略數量刷新，見[模式與數量](modes.md)。這一區分決定熱更新後何時重新獲得可下單量。

### `applyInstrumentMinQty`

`applyInstrumentMinQty@0–173` 的參數依次是數量、步長和 instrument 最小數量。數量或最小數量非有限/非正時，保留原數量；已有數量加 `1e-12` 已達到最小數量時直接返回。步長無效或非正時返回最小數量。否則它通過共享 precision/安全數值舍入，把數量抬到兼容步長的值，再加極小 epsilon 檢查，最終保證結果不低於最小數量，精度上限爲 12 位。該 helper 是所有舊類型共享的函數，SS 也使用同一條最小數量修正路徑。

## source/mapped name 與市場 symbol

### `map-config`

`map-config` 在模塊初始化時載入配置中的 map 數組，並維護：

* `COINS_MAP`：原始映射項，帶 exchange、type、source、mapped、rate；
* source/mapped name cache；
* source 與 mapped 的反向集合，用來檢測重複；
* Binance flag Spot 及 Bitget-r/binances 的產品特殊命名。

`normalizeMapCoinName` 會轉字符串、大寫、去空格，並刪除非字母數字字符。`populateMapFromArray` 每次重建前清空舊數組和 cache；非數組或空數組不產生條目。無效的 exchange/type 組合會警告並忽略；同一 exchange/type 的 source 或 mapped 名稱重複會拋錯；rate 用 `parseFloat` 保存。

`getSourceNameRate` 在 type 爲 `S` 時可使用交易所和原始名稱查 map；無 map 時返回默認 name。`getMappedNameRate` 對應 mapped 方向。Bitget-r 的 `R...` 命名與 Binance Stock 的 USDT 後綴由 `defaultSourceName`/`defaultMappedName` 補全，不應被當作普通交易所的通用符號替換規則。

### `market-symbols`

該模塊把 pair 語義翻譯爲交易、行情和持倉所需的不同身份：

* `isLegSpot(pair, leg)`：A 的 Spot 爲 SF/SR/SS，B 的 Spot 爲 FS/SS；其它組合爲 Future。
* `getLegExchange` 返回 A=`buyEx`、B=`sellEx`；`getLegMarketDataExchange` 可把交易身份映射到行情來源身份。
* `getLegCoin` 對 SR/FR 取 `raname`/`rbname`，普通類型取 `name`。
* `getLegMarketSymbol` 優先讀取 A/B 顯式 future symbol，否則使用邏輯 `name`；Spot 不消費 future-only market symbol。
* `getLegMarketDataSymbol` 與交易 symbol 分開處理，HL DEX 通過 `normalizeHlDex`、`canonicalHlDex` 和 `addHlDexPrefix` 規範化。缺省 DEX 是 `default`，`xyz:` 等前綴被拆開後與映射的 DEX 比較；選擇的 DEX 和映射 symbol 衝突時拋錯。
* `getFutureLiqCoin`、`getFuturePriceCoin` 和 `getFuturePositionKey` 從 HL 原生或帶 DEX 前綴的 Future 名稱推導清算、計價和持倉 key。
* `getFutureMarketSymbolForTrade` 可以在候選市場中選擇實際交易 symbol；這不是對配置的全局重寫，配置中的邏輯 symbol、行情 symbol 與最終交易 symbol 仍是不同概念。

對跨交易所或異構產品，數量計算應先取得 source/mapped rate，再調用 instrument；直接把 `name` 當成所有產品的原生 symbol 會丟失 map、HL DEX、OKX future 和 SR/FR 的特殊語義。

## instrument 元數據端點

`coin-instruments` 維護按交易所和產品拆分的緩存。下表列出 readable dump 中可確認的主要批量端點及單幣檢查的對應產品；部署相關或特殊 DEX 只列出可見事實。

| 交易所/產品 | 批量目錄或檢查端點 | 主要讀取的規則 |
|---|---|---|
| Aster Spot | `https://sapi.asterdex.com/api/v3/exchangeInfo` | `symbols`、狀態和 filters |
| Aster Future | `https://fapi.asterdex.com/fapi/v3/exchangeInfo` | Future `symbols`、狀態和 filters |
| Binance Spot | `https://api.binance.com/api/v3/exchangeInfo?showPermissionSets=false&permissions=SPOT&symbolStatus=TRADING` | Spot symbols、TRADING 狀態、LOT_SIZE/MARKET_LOT_SIZE 等 filters |
| Binance Future | `https://fapi.binance.com/fapi/v1/exchangeInfo` | Future symbols；`TRADING` 與 `PRE_SETTLE` 可進入檢查 |
| Binance S Spot | 通過 `loadSafeKeys` 後調用 `getBinanceSExchangeInfo` | 需要 Binance API key；否則初始化報無 key |
| Bybit Spot | `https://api.bybit.com/v5/market/instruments-info?category=spot&limit=1000` | `lotSizeFilter`, `basePrecision`, 最大市價/限價量 |
| Bybit Linear | `https://api.bybit.com/v5/market/instruments-info?category=linear&limit=1000`，必要時追加 `status=PreLaunch` | `lotSizeFilter.qtyStep`、最大下單量、狀態；還可按 leverage 檢查 |
| Bitget Spot | `https://api.bitget.com/api/v2/spot/public/symbols` | `quantityPrecision`、在線狀態、最小/最大量 |
| Bitget-r Spot | `https://api.bitget.com/api/v3/market/instruments?category=SPOT` | `quantityPrecision`、`minOrderQty`、最大量和 `isReality` |
| Bitget Future | `https://api.bitget.com/api/v2/mix/market/contracts?productType=usdt-futures` | `sizeMultiplier`、狀態、最大市價/限價量 |
| KuCoin Spot | `https://api.kucoin.com/api/v2/symbols` | `baseIncrement`、`baseMaxSize`、交易啓用狀態 |
| KuCoin Future | `https://api-futures.kucoin.com/api/v1/contracts/active` | `multiplier`、最大量、Open 狀態 |
| Gate Spot | `https://api.gateio.ws/api/v4/spot/currency_pairs` | `min_base_amount`、tradable 狀態及精度 |
| Gate Perpetual | `https://api.gateio.ws/api/v4/futures/usdt/contracts` | `quanto_multiplier`、合約單位和最大量；請求附帶 `GATE_FUTURE_DECIMAL_HEADERS` |
| Gate Delivery | `https://api.gateio.ws/api/v4/delivery/usdt/contracts` | 交割合約單位、狀態和最大量 |
| OKX Spot | `https://www.okx.com/api/v5/public/instruments?instType=SPOT` | `lotSz`、`minSz`、狀態 |
| OKX Future | `https://www.okx.com/api/v5/public/instruments?instType=SWAP` 或 `instType=FUTURES` | `lotSz`、`minSz`、合約張數/狀態 |
| Backpack | `/api/v1/markets`/對應 markets cache | Spot/Future 市場規則由緩存分產品篩選；靜態 dump 未證明每個市場字段完整 |
| HTX Spot | `https://api.huobi.pro/v2/settings/common/symbols` | Spot precision、最小量和在線狀態 |
| HTX Future | `https://api.hbdm.com/linear-swap-api/v1/swap_contract_info?contract_type=swap&business_type=swap` | 合約 size/precision 與狀態 |
| MEXC Spot | `https://api.mexc.com/api/v3/exchangeInfo?symbol=...` | Spot filters、`isSpotTradingAllowed` |
| MEXC Future | `https://api.mexc.com/api/v1/contract/detail` | `apiAllowed`、合約單位、數量約束 |
| Hyperliquid | `https://api.hyperliquid.xyz/info` | Spot token 元數據及 Future universe 的 `szDecimals`；HL DEX/原生市場通過 coin 映射解析 |
| Lighter / rh-lighter | 部署表提供的 `apiBase`；單幣檢查使用 `/api/v1/orderBookDetails`，Future 元數據走部署緩存 | 市場 ID、step/size 和部署隔離；具體主機由 deployment 決定 |
| Ondo Perps | deployment/模塊提供的市場目錄與規則 | Future 市場規則；靜態證據未把其當成普通 CEX Spot |
| Gate CFD | `/api/v4/tradfi/symbols/detail` 及 CFD instrument cache | CFD 合約 volume/size 特殊規則 |
| Gate CrossEx | `/api/v4/crossex/rule/symbols` | `lot_size`、`min_size`、最大 market/limit size、`min_notional`；讀取合併後的 CrossEx live cache |

部分單幣 `check*Coin` 會優先讀緩存；傳入 `useCache` 且命中時不請求網絡。未命中或禁用緩存時請求對應端點，HTTP/返回 code/狀態/必要字段失敗會拋錯或返回失敗結果，不能用“目錄爲空”代表有效的零規則。

## instrument 緩存、初始化與返回值

### `initCoinInstruments`

`initCoinInstruments` 接收交易所集合及可選 `{ cacheOnly }`。`cacheOnly` 且共享緩存已覆蓋當前配置時記錄 cache hit 並跳過網絡。正常初始化先清空 `INIT_COIN_INSTRUMENTS_LAST_ERROR`，遍歷未刪除的 `strategyConfig.idMap`，只爲實際被 A/B 腿引用的 exchange/type 置位：Binance、Bybit、Bitget、Bitget-r、Binance S、KuCoin、Gate、Bitget CFD、Gate CFD、OKX、Aster、Backpack、HL、HTX、Lighter、rh-lighter、MEXC、Ondo 等。

初始化按產品緩存寫入 Spot/Future 目錄。Gate CrossEx 會把當前配置涉及的 canonical symbol 合併到 CrossEx cache。Lighter 或 rh-lighter 目錄異常會設置相應 paused 標誌；普通錯誤寫入 `INIT_COIN_INSTRUMENTS_LAST_ERROR` 並返回失敗。`probeBulkCacheCovers`/`checkAllCoinsAvailable` 逐腿檢查 source name、mapped name 和 market symbol 是否覆蓋，而不是隻檢查某交易所對象是否非空。

Gate perpetual 還有 `ensureGatePerpetualInstruments` 單飛邏輯：已有 promise 時複用，成功和失敗都設 `nextFetchAt=now+10000`；窗口內有舊目錄則返回舊目錄，無目錄則拋上次錯誤/cooldown。即使 forceRefresh 也不繞過這個窗口，finally 清理 promise。`shouldCheckCoin` 按 key 要求距上次檢查嚴格大於 6666ms，先記時間再檢查。Gate CrossEx 的讀取優先走規範化 symbol 和合並的 live state。

### `getCoinInstrument`

`getCoinInstrument@0–5951` 的統一位置契約是 `[step, maxOrder, minNotional?, minQty?]`。未返回的金額/數量下限由 `calcMinMaxQty` 視爲 0。以下 `∞` 表示樣本實際返回 `Infinity`，不是交易所無限額；`precision(n)` 是共享 `formatPrecisionToStepSize`。

| 產品 | step | maxOrder | 後續項 / 關鍵准入；函數偏移 |
|---|---|---|---|
| Binance S/F | `max(parseFloat(LOT_SIZE.stepSize),parseFloat(MARKET_LOT_SIZE.stepSize))`，返回被選中原字段 | `MARKET_LOT_SIZE.maxQty || LOT_SIZE.maxQty || ∞` | 僅兩項；Spot TRADING，Future TRADING/PRE_SETTLE；@114–645 |
| Bybit S | `lotSizeFilter.basePrecision` | `maxMarketOrderQty || maxOrderQty || ∞` | 僅兩項；@646–773 |
| Bybit F | `lotSizeFilter.qtyStep` | `maxMktOrderQty || maxOrderQty || ∞` | 僅兩項；@774–894 |
| Bitget S | `precision(quantityPrecision)` | ∞ | online；@895–1017 |
| Bitget F | `sizeMultiplier` | `maxMarketOrderQty || ∞` | `offTime === "-1"` 或 `now - parseInt(offTime) < 0`；@1020–1178 |
| Bitget-r S | precision(quantityPrecision)，字段 undefined 時改用 minOrderQty | 正有限 `parseFloat(maxMarketOrderQty || maxOrderQty)`，否則 ∞ | 第3項 `minOrderAmount || 0`；online 且 isReality=yes；@1179–1415 |
| Binance Stock S | 見下方 helper | 見下方 helper | 第3項 minNotional 正有限則原值，否則1；@1416–1523 |
| KuCoin S | baseIncrement | baseMaxSize 或 ∞ | enableTrading===true；@1524–1640 |
| KuCoin F | multiplier | **maxOrderQty 原值**或 ∞ | multiplier、lastTradePrice truthy 且 status=Open；此返回分支未乘 multiplier；@1641–1805 |
| Gate S | **min_base_amount** | max_base_amount 或 ∞ | tradable；不是 amount_precision；@1806–1970 |
| Gate F/Delivery | `quanto_multiplier × (正有限order_size_min，否則1)` | `quanto_multiplier × 正有限market_order_size_max`，否則用正有限order_size_max，否則∞ | in_delisting===false；@1971–2174；helper @0–106/@0–157 |
| Bitget CFD F | `toSafeNumber(max(stepVolume,minVolume)×contractSize,10)` | `toSafeNumber(maxVolume×contractSize,10)` | 合約參數正有限且 enable 允許；`bitget-cfd.getBitgetCfdInstrumentValues@0–248` |
| Gate CFD F | `(正有限(step_order_volume||min_order_volume)，否則0.01)×contractVolume` | 正有限max_order_volume×contractVolume，否則∞ | String(trade_mode||"")=="4"；@2210–2572 |
| OKX S | lotSz | ∞ | 僅兩項；@2573–2697 |
| OKX F | lotSz×ctVal | maxMktSz×ctVal 或 ∞ | 兩個輸入 truthy；@2698–2979 |
| Aster S/F | 與 Binance filters 選擇相同 | MARKET_LOT_SIZE.maxQty 或 LOT_SIZE.maxQty 或∞ | TRADING；@2980–3725 |
| Backpack S/F | filters.quantity.stepSize | ∞ | orderBookState=Open；分別 `_USDC`/`_USDC_PERP`；@3726–4016 |
| HL S/F | precision(szDecimals) | ∞ | decimals允許0；@4017–4321 |
| HTX S | precision(tap) | ∞ | 條件爲 tap 或 te truthy；@4322–4525 |
| HTX F | contract_size | ∞ | contract_status===1；@4526–4709 |
| Lighter/rh-lighter S/F | precision(size_decimals) | ∞ | decimals允許0且status=active；部署緩存獨立；@4710–5221 |
| MEXC S | precision(baseAssetPrecision) | ∞ | precision允許0；@5222–5399 |
| MEXC F | contractSize | maxVol×contractSize | @5400–5574 |
| Ondo F | baseIncrement | ∞ | @5575–5695 |
| Gate CrossEx | 正有限lot_size，否則正有限min_size | 正有限(max_market_size或max_limit_size)，否則∞ | 第3項正有限min_notional否則0；第4項正有限min_size否則0；state=live；helper @0–285 |

Binance Stock helper 先檢查 instrument enabled 和正有限 rate，step 優先正有限stepSize，再minQty，fractionable===true 時最後回退 **0.001**；仍無合法step返回null。返回 step/rate、正有限maxQty/rate或∞、正有限minNotional或1。調用方如何再應用市場 mapping 以實際 rate 路徑爲準，不自行省去一次除法。DEX Spot 的 step 來自固定數組常量且 max=∞，實際可執行數量由 quote/decimal 分支約束，見[DEX下單](venues-dex-stock.md)。

沒有有效分支時拋 `CheckCoinFailed - exchange - SPOT/FUTURE - symbol`。單幣檢查與本表的同步緩存讀取是不同函數；不得把檢查函數出現的所有字段都假定成這裏的返回值。

## REST API 輔助層

`rest-api` 同時服務賬戶、訂單查詢/撤單、listen key、槓桿設置、DEX quote 和通知。它不是 instrument 目錄的事實源，但配置、交易和賬戶模塊都依賴它的交易所身份及簽名語義。

### 簽名和通用響應門禁

可見實現包括：

* `bybitHttpSignature` 使用 HMAC-SHA256 hex；私有請求帶 API key、timestamp、recv-window 和 sign，並按 Bybit 的 query/body 規則構造待簽名字符串。
* `gateSign` 使用 SHA-512 hash 與 HMAC-SHA512，簽名內容含 method、path、query、body 和時間；Gate 的私有調用再寫入 KEY、Timestamp、SIGN。
* Binance/Aster 使用各自 listen-key、API-key、HMAC 或 v3 signer。Spot listen key 走 Aster `sapi` 或 Binance `api/v3/userDataStream`；Future/Portfolio 走 Aster `fapi`、Binance `papi/v1/listenKey`。
* Bitget Spot/Future 使用 HMAC-SHA256 base64，併發送 `ACCESS-KEY`、`ACCESS-SIGN`、`ACCESS-PASSPHRASE`、`ACCESS-TIMESTAMP`；統一賬戶選擇 v3 賬戶路徑，普通賬戶選擇 v2 mix/spot 路徑。
* KuCoin、Backpack、OKX、HTX、Gate、Aster 各有獨立簽名函數和響應 code 判斷；模塊不會把一個交易所的簽名頭或 code 規則泛化到另一個交易所。

解析響應時，Bybit 需要 HTTP 成功且 `retCode === 0`，Bitget 常見成功 code 爲 `00000`，KuCoin 常見成功 code 爲 `200000`；失敗路徑返回錯誤/undefined 或拋出帶上下文的錯誤。靜態報告不能證明所有異常分支都具有統一重試策略。

### 賬戶、訂單和槓桿請求

`rest-api` 暴露的私有操作按產品拆分，包括 Bybit wallet/position、Bitget Spot/Future wallet/position/ADL、OKX Spot wallet/Future position、Gate Spot wallet/Future position、Binance Spot/Future wallet/position、Aster wallet/position/rank、KuCoin bullet 與 wallet/position、HTX order match/position，以及對應的 order check/cancel。

訂單查詢按產品和現貨 margin 分支選擇端點。以 Bitget 爲例，現貨跨 margin 使用 v3 order-info，isolated 使用 v2 Spot orderInfo；Future 使用 v2 mix order detail 並攜帶 `productType=USDT-FUTURES`、symbol 和 client OID；Bitget-r 單獨調用其 v3 order 路徑。解析結果會取狀態、side、avgPrice、累積成交量和 fee；未知或錯誤響應不僞裝成完整終態。

槓桿設置函數覆蓋 Bitget、Bybit、Binance、KuCoin、Gate、OKX、Aster、MEXC，並按各產品的 symbol、margin coin、cross/isolated 或賬戶模式構造請求。KuCoin 的流程先處理 CROSS_MODE，再設置 cross leverage；它不是配置解析階段的 instrument 校驗替代品。

### DEX quote 與敏感數據邊界

OKX DEX 的 `okxdexQuote`、token basic/all-tokens 和 decimals helper 使用鏈 ID、token address、decimal 轉 atomic quantity，再讀取 quote；它與 `getCoinInstrument` 的 CEX 三元組語義不同。HL order check 及其它訂單函數只返回訂單/成交字段，不應把簽名串、私鑰或 API secret 寫入審計日誌。

## 靜態結論和邊界

這組模塊實際固定了幾個容易被錯誤移植的行爲：

1. 先規範化並校驗 pair，再按有效配置選擇 instrument 目錄；配置名、source/mapped 名、行情 symbol、交易 symbol 和持倉 key 不是同一個字段。
2. `SR`/`FR` 的兩側數量字段與普通四類不同，FR 比例還會改變最低有效名義金額；不能把它們降級成共享 `name` 的 FF。
3. 最小 quantity 來自共享 `applyInstrumentMinQty` 與交易所 instrument minimum，不是隻由 `minNotional / price` 決定。
4. 目錄 cache 是按交易所/產品和活動配置懶加載的；緩存命中、部署隔離、Gate 單飛刷新和 Lighter paused 狀態都會改變失敗語義。
5. REST 簽名、響應 code、margin 路徑和訂單查詢身份按交易所分支實現；不能用一個通用 GET/POST 包裝器替代這些契約。

本章沒有驗證實時目錄的完整性、幣種是否可下單、賬戶權限、借幣/保證金餘額、合約到期狀態、網絡重試時序或訂單最終成交。需要把這些行爲移植到 arbitern 時，應以本倉庫現有 Domain/Ports/Engine/Adapters 邊界重新表達；本文只提供 v1.9.16 的可觀察參考，不改變倉庫的交易執行合同。

## 複覈入口

主要證據文件：

* `/tmp/astro-v1.9.16-report/utils__strategy-config.constants.readable.txt`
* `/tmp/astro-v1.9.16-report/utils__update-coin-pair.constants.readable.txt`
* `/tmp/astro-v1.9.16-report/utils__coin-instruments.constants.readable.txt`
* `/tmp/astro-v1.9.16-report/utils__map-config.constants.readable.txt`
* `/tmp/astro-v1.9.16-report/utils__market-symbols.constants.readable.txt`
* `/tmp/astro-v1.9.16-report/utils__exchanges.constants.readable.txt`
* `/tmp/astro-v1.9.16-report/utils__rest-api.constants.readable.txt`
* `/tmp/astro-spec-full/astro-core__src__service.constants.txt`（`calcMinMaxQty`）

完整樣本、反彙編方法與邊界見[證據和複覈](evidence.md)。
