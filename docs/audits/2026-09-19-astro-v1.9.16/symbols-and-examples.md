# 幣對解析、單位與完整組合示例（Astro v1.9.16）

返回[本批報告入口](README.md)。本文件只記錄 v1.9.16 發佈包中可以由靜態字節碼、前端 bundle 與本地化資源覈驗的規則。例子中的數量、價格和 symbol 是說明算法的假設值，不是行情、賬戶配置或可交易性承諾。

**證據約定。** 後端引用的 `@0–N` 是 `dump.py` 生成的 readable V8 bytecode 指令 offset，不是 JavaScript 字符位置；前端 bundle 的位置明確標爲 UTF-8 文件字節 offset。發佈包路徑爲 `SourceCode/astro/releases/v1.9.16/extracted/`。本批 manifest 列出 155 個源模塊，原始 dump 均帶 `rejected false`；沒有啓動應用、訪問賬戶或聯網下單。

## 1. v1.9.16 有六種模式，SS 是獨立的同幣雙現貨

前端管理 bundle `astro-admin/dist/assets/index-7UXlNyu3.js` 的 `Td` 數組（UTF-8 字節 `494641`）明確列出：

```text
SF = S/F       FF = F/F       FS = F/S
SR = S/R       FR = F/R       SS = S/S
```

類型徽章渲染使用同一個六元素數組（字節 `627922` 附近）。添加表單的顯式單選按鈕從 `l.jsx(Xt.Button,{value:"SF"`（字節 `716434`）開始，也同時有 SF、FF、SR、FR、SS；SS 的兩個獨立字段 `aSpotMarginType` 與 `bSpotMarginType` 分別出現在字節 `717063`、`717206` 附近，且該分支把槓桿設爲 `1`。英文資源 `en-B-ZVNBpi.js` 字節 `7198` 給出六個 `typeLabel`，中文資源 `zh-TW-CMf_Sbg-.js` 字節 `7132` 給出 `SF=現期`、`SS=現現`、`FF=期期`、`FS=期現`、`SR=現匯`、`FR=期匯`。

後端 `utils/market-symbols` 在 `isLegSpot @0–54` 中按腿判斷：A 爲 SF/SR/SS 時現貨，B 爲 FS/SS 時現貨；因此 SS 不是 SR 的別名。`getLegSpotMarginType @0–91` 只對 SS 讀取對應腿的 `aSpotMarginType` 或 `bSpotMarginType`，其他類型讀取共享 `spotMarginType`；值不在允許列表時回退 `spot`。添加表單和後端的分支相互印證了 SS 的兩側現貨語義。

```text
legIsSpot(pair, leg):
    if leg == A: return type in {SF, SR, SS}
    return type in {FS, SS}

legSpotMarginType(pair, leg):
    if type == SS:
        raw = leg == A ? aSpotMarginType : bSpotMarginType
    else:
        raw = spotMarginType
    return raw in allowedValues ? raw : "spot"
```

## 2. 邏輯幣名、市場幣名、行情 symbol 與交易所 instrument 是四個層次

`utils/market-symbols` 的當前函數範圍如下：

- `getLegCoin @0–76`：SR/FR 用 `raname`（A）和 `rbname`（B）；SF/FF/FS/SS 用共享 `name`。
- `getLegExchange @0–37`：A 取 `buyEx`，B 取 `sellEx`。
- `getLegMarketDataExchange @0–18`：先通過 `getGateCrossExMarketDataExchange` 處理 Gate CrossEx，再返回行情側交易所。
- `normalizeMarketSymbol @0–42`：`String(...).trim().toUpperCase()`，空值變爲 null。
- `getLogicalMarketSymbol @0–32`：通過 `getMappedNameRate(exchange, spot ? "S" : "F", coin).name` 把原生名反向映射爲邏輯名。
- `getLegMarketSymbol @0–172` 與 `getLegMarketDataSymbol @0–172`：優先使用 `aMarketSymbol`/`bMarketSymbol`；沒有顯式覆蓋時，按該腿 exchange、spot/future、leg coin 調 `getSourceNameRate`。兩者只有調用上下文不同（交易還是行情），不能把一處覆蓋值默認爲另一處覆蓋值。
- `getFutureMarketSymbolForTrade @0–185`：按 A、B 順序遍歷，只找非現貨腿；同時滿足該腿 exchange 和邏輯 coin 時返回該腿解析出的 market symbol，否則回退傳入 coin。

```text
legCoin(pair, leg):
    if pair.type in {SR, FR}:
        return leg == A ? pair.raname : pair.rbname
    return pair.name

legMarketSymbol(pair, leg):
    override = normalizeMarketSymbol(leg == A ? pair.aMarketSymbol
                                               : pair.bMarketSymbol)
    if override != null: return override
    return getSourceNameRate(legExchange(pair,leg),
                             legIsSpot(pair,leg) ? "S" : "F",
                             legCoin(pair,leg)).name

futureMarketSymbolForTrade(pair, exchange, coin):
    for leg in [A, B]:
        if !legIsSpot(pair,leg)
           and getLegExchange(pair,leg) == exchange
           and getLegCoin(pair,leg) == coin:
            return getLegMarketSymbol(pair,leg)
    return coin
```

同一交易所、同一邏輯幣同時出現在多條合約腿時，查找按 A、B 順序返回第一條；需要指定另一條交割合約時必須使用對應 `marketSymbol` 覆蓋。這個查找回退行爲來自 `getFutureMarketSymbolForTrade`，不是前端顯示排序。

`strategy-utils` 的 `tradeFuture @0–795`（該函數在 readable 文件的模塊行 `2676` 開始）先檢查 `options.marketSymbol`；沒有時調用 `getFutureMarketSymbolForTrade`，若結果不同於邏輯 coin，則複製 options 並寫入 `logicalSymbol` 與 `marketSymbol`。之後按交易所分發給 Gate CrossEx、Binance、Bybit、Bitget、KuCoin、Gate、CFD、OKX 等分支；各 venue 是否消費該覆蓋值仍由各自 trade 模塊決定。`tradeSpot @0–635` 只把價格寫入 `options.spotPrice` 後分發，不做同樣的統一 future symbol 改寫。

## 3. 映射 `rate`、產品單位與 SR/FR 顯示倍率不能混用

`utils/map-config` 的 `getSourceNameRate @0–309` 與 `getMappedNameRate @0–509` 共同維護 `COINS_MAP` 查找、緩存和默認名。可覈驗的規則是：

```text
getSourceNameRate(exchange, product, logicalCoin):
    if product == "S":
        flag = getBinanceFlagSpotMarket(exchange, logicalCoin)
        if flag: logicalCoin = flag.source
    找 COINS_MAP 中 exchange/product/logicalCoin 的 mapped 項
    if 無映射: return {name: defaultSourceName(exchange,product,logicalCoin)}
    if exchange == "binances" and product == "S":
        name = entry.source                 # 不附加 USDT
    else:
        name = entry.source + "USDT"
    return {name, rate: entry.rate}

getMappedNameRate(exchange, product, nativeCoin):
    先處理 Binance Spot 的 bnBTCU/bnBTCUSD1、bnETHU/bnETHUSD1、
    bnBNBU/bnBNBUSD1 反向別名，再查 COINS_MAP 的 mapped 名；
    映射命中時返回 {name: entry.mapped + "USDT", rate: entry.rate}。
```

無映射時 readable 的 `defaultSourceName/defaultMappedName` 分別在 `@243–267`、`@268–312` 附近：普通交易所回退原 coin，`bitgetr` Spot 有 `R` 前綴規則，`binances` Spot 走 `normalizeBinanceS` 特殊規則。這裏的 `rate` 是邏輯幣名與原生幣名/單位的映射倍率，不是合約乘數，也不是 UI 倍數。

`getMarketSymbolRate @0–51` 先取 future 的 `getSourceNameRate(...).name` 與 `.rate`，再比較規範化的顯式 market symbol；只有顯式值與期望 source name 相同才返回映射 rate，否則返回 `1`。因此“配置了一個不同交割合約 symbol”不能自動繼承另一個產品的 rate。

```text
getMarketSymbolRate(ex, logicalCoin, explicitMarket):
    expected = getSourceNameRate(ex, "F", logicalCoin)
    return normalize(explicitMarket) == expected.name
           ? expected.rate
           : 1
```

產品本身還會把數量換成原生 lot/張數。例如 `getCoinInstrument @11244–13090` 按交易所和 spot/future 分支讀取 step、maxQty、filters、contract multiplier 等字段；Binance 分支明確區分 `spot`（約 `@120–365`）與 `future`（約 `@367–646`）。這些字段是產品單位契約，不能用 `rate` 或前端顯示倍率替代。

## 4. Binance Spot 的 BTC/ETH/BNB 報價資產開關

`getSourceNameRate @17–279` 在現貨路徑調用 `getBinanceFlagSpotMarket`；`getMappedNameRate @17–281` 逐項處理以下全局開關（readable 中的常量字符串可覈驗）：

```text
僅 exchange == "binance" 且 product == "S" 時：
    bnBTCU    && coin == BTCUSDT   -> BTCU
    bnBTCUSD1 && coin == BTCUSDT   -> BTCUSD1
    bnETHU    && coin == ETHUSDT   -> ETHU
    bnETHUSD1 && coin == ETHUSDT   -> ETHUSD1
    bnBNBU    && coin == BNBUSDT   -> BNBU
    bnBNBUSD1 && coin == BNBUSDT   -> BNBUSD1
```

代碼按上述順序檢查；前一個開關一旦改寫輸入名，後一個以原始 `*USDT` 比較的分支不會再次命中。反向函數把這些原生報價名還原成邏輯 `*USDT`。該特殊處理只在 Binance Spot 分支出現，不能推廣到 future 或其他交易所。

## 5. 交割合約：symbol 識別、原生轉換與倉位鍵

v1.9.16 `isDeliveryMarketSymbol @0–109` 先規範化空值，再只爲四個 exchange 執行正則判斷；`getFuturePositionKey @0–29` 在識別爲交割合約時返回完整 market symbol，否則返回邏輯 coin。

| venue | 發佈包中的實際正則 | 識別含義 |
|---|---|---|
| Binance | `^[A-Z0-9]+USDT_\\d{6}$` | `USDT_` 後六位日期 |
| Bybit | `^[A-Z0-9]+USDT-\\d{1,2}[A-Z]{3}\\d{2}$` | 日、英文月份、兩位年 |
| OKX | `^[A-Z0-9]+-USD_UM-\\d{6}$` | 特定 `USD_UM` 六位日期名稱 |
| Gate | `^[A-Z0-9]+_USDT_\\d{8}$` | `USDT_` 後八位日期 |
| 其他 | `false` | 共享判定沒有其他 venue 分支 |

`utils/future-instrument-id` 的 `toOkxFutureInstId @0–61`：空值轉空字符串、轉大寫；已有 `-` 原樣返回；否則把 `USDT` 替換爲 `-USDT-SWAP`。`fromOkxFutureInstId @0–61` 只把 `-USDT-SWAP` 形式替換回 `USDT`。`toGateFutureContract @0–88`：大寫後，匹配 `/_USDT_\\d{8}$/` 或 `/_USDT$/` 時原樣返回，否則把結尾 `USDT` 替爲 `_USDT`。

```text
getFuturePositionKey(exchange, marketSymbol, logicalCoin):
    symbol = normalizeMarketSymbol(marketSymbol)
    if !symbol: return logicalCoin
    return isDeliveryMarketSymbol(exchange, symbol) ? symbol : logicalCoin
```

交割格式識別成功不等於產品在線。`getMarketDeliveryTime @0–351` 只從 Binance、Bybit、Bitget、Gate、OKX 的已加載 instrument 集中尋找 `deliveryDate/deliveryTime/expire_time/expTime`，校驗有限時間範圍後返回毫秒時間；找不到返回 0。`checkPairAvailable @0–1267` 還要逐腿通過具體 venue 的 instrument checker。

## 6. 六類模式的可執行性檢查與單位取值

`utils/coin-instruments::checkPairAvailable @0–1267` 對六種 type 有連續顯式分支。每條分支都通過 `getLegMarketSymbol` 解析覆蓋值，然後把 exchange、symbol、spot/future 標誌交給 `pushCheck @0–306`；`pushCheck` 在 `@13–103` 生成 `S/F` source name 並構造 `exchange-coin-SPOT/FUTURE` 可用性鍵，隨後調用具體 checker 或 `checkRequests`。分支範圍：

| type | readable offset | A | B |
|---|---:|---|---|
| SS | `@135–220` | spot，顯式 `aMarketSymbol` | spot，顯式 `bMarketSymbol` |
| SF | `@222–307` | spot | future |
| FS | `@309–394` | future | spot |
| FF | `@396–481` | future | future |
| SR | `@483–568` | spot，`raname` | rate/future，`rbname` |
| FR | `@570–654` | future，`raname` | rate/future，`rbname` |

對 SR/FR，`getLegCoin` 的異幣名生效；對 SS，仍使用一個 `name`，但兩腿有各自 market symbol 覆蓋和各自 margin type。`checkPairAvailable` 會在所有請求 `Promise.allSettled` 後按 fulfilled 結果更新可用狀態，失敗腿不能被另一個 fulfilled 結果掩蓋。

`getCoinInstrument @11244–13090` 的 venue 級邏輯不是一個通用的“數量都以 coin 爲單位”函數：

- Binance Spot 查 `spot.symbol` 的 `TRADING` 狀態、`LOT_SIZE`/`MARKET_LOT_SIZE` 等 filters；Binance Future 允許 `TRADING`，也顯式兼容 `PRE_SETTLE`，讀取相應 filters。
- Bybit Spot 用 `lotSizeFilter.basePrecision` 和 market/order max qty；Bybit Future 用 `lotSizeFilter.qtyStep` 和 max market/order qty。
- Bitget Spot 讀取 `quantityPrecision`；Bitget Future 讀取 `sizeMultiplier` 與 `offTime`。
- 其餘 venue 也有單獨的 `check*Coin` 與 `*InstrumentsInfo` 函數（模塊導出從 `checkAsterSpotCoin @958` 到 `checkMexcFutureCoin @5713` 等），不能把 Binance 字段名套到所有 venue。

## 7. 穩定幣虛擬腿仍是窄範圍例外

本批後端 dump 中 SR/FR 的 NoTrade 邏輯仍只應按其專門分支理解：`type in {SR,FR}`、Binance、邏輯幣 `USDCUSDT`、並且 `usdcNoTrade` 開關同時命中時，進入虛擬腿的行情/餘額檢查例外；對應 Binance trade 模塊纔會走不發送真實訂單的分支。該條件不能推廣成所有穩定幣、所有交易所或 SS 規則。靜態報告只保留這一窄條件；沒有賬戶運行驗證，不能推斷當前配置是否開啓。

## 8. 具體組合的執行展開

以下配置使用策略內部字段。每個例子都假定初始化、行情時效、狀態、pending、限頻和方向准入已經通過；調用返回不等於成交。

### 例 A：SS，Binance Spot → OKX Margin Spot，同幣雙現貨

```text
配置：type=SS, name=ETHUSDT, buyEx=binance, sellEx=okx
      aSpotMarginType=spot, bSpotMarginType=isolated（僅示例，取值需由 checker 允許）
開信號成立：
    解析 A 的 aMarketSymbol 或 Binance Spot source symbol
    解析 B 的 bMarketSymbol 或 OKX Spot source symbol
    BinanceSpot(ETHUSDT, BUY, qa)
    OKXSpot(ETHUSDT, SELL, qb, bSpotMarginType)
平信號成立：
    BinanceSpot(ETHUSDT, SELL, qa')
    OKXSpot(ETHUSDT, BUY, qb', bSpotMarginType)
```

SS 兩腿共享邏輯 `name`，但不共享 market symbol 或 margin 字段。後端 `getLegSpotMarginType @0–91` 的 SS 專門分支是該結論的依據。

### 例 B：SF，Binance BTC Spot → OKX BTC Swap

```text
配置：type=SF, name=BTCUSDT, buyEx=binance, sellEx=okx
開：BinanceSpot(BTCUSDT, BUY, qA)
    OKXFuture(BTC-USDT-SWAP, SELL, qB, close=false)
平：BinanceSpot(BTCUSDT, SELL, qA')
    OKXFuture(BTC-USDT-SWAP, BUY, qB', close=true)
```

實際 Binance Spot symbol 可被 BTC 報價開關改寫；OKX 原生 `sz`、step 與合約單位不能直接等同邏輯 BTC 數量。SF 的可用性分支是 `checkPairAvailable @222–307`。

### 例 C：FF，Binance 永續 → Bybit 同幣交割

```text
配置：type=FF, name=BTCUSDT,
      buyEx=binance, sellEx=bybit,
      bMarketSymbol=BTCUSDT-25DEC26
開：BinanceFuture(BTCUSDT, BUY, qA)
    BybitFuture(BTCUSDT-25DEC26, SELL, qB)
平：BinanceFuture(BTCUSDT, SELL, qA', close=true)
    BybitFuture(BTCUSDT-25DEC26, BUY, qB', close=true)
```

示例交割名只用於說明格式，是否在線由 instrument checker 決定。交割腿的倉位鍵保留完整 symbol，不能把它按 `BTCUSDT` 與永續倉位合併。FF 分支爲 `@396–481`。

### 例 D：FS，Binance ETH Future → OKX Margin Spot

```text
配置：type=FS, name=ETHUSDT, buyEx=binance, sellEx=okx,
      spotMarginType=isolated
開：BinanceFuture(ETHUSDT, BUY, qA, close=false)
    OKXSpot(ETHUSDT, SELL, qB, margin=spotMarginType)
平：BinanceFuture(ETHUSDT, SELL, qA', close=true)
    OKXSpot(ETHUSDT, BUY, qB', margin=spotMarginType)
```

FS 的 A 是 future、B 是 spot；`checkPairAvailable @309–394` 將兩腿分別以 false/true 的 spot 標誌檢查。借幣、`tdMode`、`ccy` 等仍由 OKX 具體 adapter/賬戶模式決定，不能憑模式名追加一個通用借幣網絡調用。

### 例 E：SR，Gate BTC Spot → Binance ETH Future

```text
配置：type=SR, raname=BTCUSDT, rbname=ETHUSDT,
      buyEx=gate, sellEx=binance
開：GateSpot(BTCUSDT, BUY, qa)
    BinanceFuture(ETHUSDT, SELL, qb)
平：GateSpot(BTCUSDT, SELL, qa')
    BinanceFuture(ETHUSDT, BUY, qb', close=true)
```

SR 使用異幣名，並以比值/成本金額計算兩腿數量；不能將 `name`、同幣數量相等或 SF 的單一最小量假設帶入。對應靜態分支爲 `checkPairAvailable @483–568`。

### 例 F：默認比例 FR，OKX BTC Future → Bybit ETH Future

```text
配置：type=FR, raname=BTCUSDT, rbname=ETHUSDT,
      buyEx=okx, sellEx=bybit
若已有成本金額 A=500、B=480：delta=20
若本輪 value=120.618：
    qa = 120.618 / A.ask
    qb = (120.618 + 20) / B.bid       # 按實際方向與函數分支修正
開：OKXFuture(BTCUSDT, BUY, qa)
    BybitFuture(ETHUSDT, SELL, qb)
平：OKXFuture(BTCUSDT, SELL, qa', close=true)
    BybitFuture(ETHUSDT, BUY, qb', close=true)
```

具體 `qa/qb` 仍受 `properCount`、最小量、持倉比例和 venue unit 轉換限制；`getLegCoin @0–76` 與 FR 可用性分支 `@570–654` 是異幣語義證據。

### 例 G：普通幣 Spot → 千倍幣 Future

```text
邏輯 name = 某幣USDT
A source = 普通幣USDT（Spot）
B source = 千倍幣USDT（Future）
```

只有實際 `COINS_MAP` 的 source/mapped/rate 與產品 instrument 單位共同驗證後，才能把兩腿換算爲同一策略量。不能僅憑幣名前綴 `1000`、前端顯示倍數或“同 ticker”自動乘除 1000；`getMarketSymbolRate @0–51` 在顯式 symbol 與期望 source 不相同時甚至會返回 1。

### 例 H：SR/FR 風險資產 → Binance USDC 虛擬腿

```text
B = binance，rbname = USDCUSDT，usdcNoTrade = true
A 按真實產品下單
B 命中專門 NoTrade 分支，不向交易所發送真實訂單
```

開清條件和比值計算仍屬於策略路徑；只有窄條件命中時 B 纔是虛擬腿。該例不能擴展爲 SS 或任意 `USDT/USDC` 組合。

## 9. 靜態覈驗邊界

- 沒有讀取真實賬戶、運行時策略配置或當前交易所 instrument 響應，因此沒有聲稱某個示例當前在線、可借餘額足夠、step/餘額滿足下單。
- 前端 `typeLabel` 與添加表單證明六類入口和字段存在；後端 `checkPairAvailable`、`market-symbols`、`coin-instruments` 證明解析和產品檢查路徑存在。它們不單獨證明每個 venue 的最終 trade adapter 都接受每個 override。
- 交割日期正則、`getMarketDeliveryTime` 和 instrument status 是三層不同判斷：格式像交割、知道到期時間、當前可執行不能互相替代。
- 未把 bytecode instruction offset 當成前端 JS 字符索引；前端位置均明確按 UTF-8 字節記錄。
