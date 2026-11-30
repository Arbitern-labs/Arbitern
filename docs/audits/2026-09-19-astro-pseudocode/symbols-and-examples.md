# 幣對解析、單位與完整組合示例

返回[總入口](README.md)。這裏按會改變代碼路徑的幣對類別展開，而不是列出一個會隨上市/下市變化的全幣種清單。例子中的數量和價格均爲說明算法的假設值，不是行情、配置建議或已驗證可交易產品。

## 1. 邏輯幣名、市場幣名、交易所 instrument 是三層

```text
legCoin(pair,leg):
    if type in {SR,FR}: return leg==A ? raname : rbname
    return name

legIsSpot(pair,leg):
    return leg==A ? type in {SF,SR} : type==FS

legMarketSymbol(pair,leg):
    override = trim(leg==A ? aMarketSymbol : bMarketSymbol).toUpperCase()
    if override非空: return override
    return getSourceNameRate(legExchange, Spot?"S":"F",legCoin).name

futureMarketSymbolForTrade(pair,ex,coin):
    按A、B順序找非Spot腿
    第一條同時滿足 legExchange==ex 且 legCoin==coin 的腿：
        return legMarketSymbol(pair,leg)
    return coin
```

依據：`utils/market-symbols::getLegCoin @0–76`、`isLegSpot @0–40`、`getLegMarketSymbol @0–110`、`getFutureMarketSymbolForTrade @0–185`。同所同邏輯幣但不同交割腿時，顯式 `options.marketSymbol` 很重要：查找回退只返回第一條匹配腿。

```text
tradeFuture(ex, logicalCoin, side, qty, close, options):
    market=options.marketSymbol or futureMarketSymbolForTrade(...)
    if market != logicalCoin:
        nativeOptions={...options,logicalSymbol:logicalCoin,marketSymbol:market}
    else:
        nativeOptions=options

    Gate CrossEx、Binance、Bybit、Bitget、Gate、OKX：
        下傳market和nativeOptions
    KuCoin、Aster、Backpack、HL、HTX、Lighter、MEXC、OndoPerps：
        下傳原coin和options，具體映射留在venue模塊
    Gate CFD：
        用當前方向盤口補futurePrice，再下傳原coin和options
```

依據：`strategy-utils::tradeFuture @0–624`。**上層支持配置 marketSymbol，不代表每個交易所分支都消費相同的 override。** Spot 分發只先寫 `options.spotPrice=price`，隨後把原幣名交給各 venue，不具有同樣的統一 Future 改寫步驟。

## 2. 映射倍率不是顯示倍率，也不是合約乘數

`utils/map-config` 用 `(exchange, S/F, coin)` 定位 `COINS_MAP`；配置中的 `source` 是源市場幣名，`mapped` 是策略邏輯幣名，`rate` 跟隨映射返回。通常返回幣名附加 `USDT`；Binance-s 使用自己的不附加規則；無配置時走默認名稱與默認倍率。

```text
默認source名：
    bitgetr Spot → "R" + logicalCoin
    binances Spot → normalizeBinanceS(logicalCoin)
    其他 → 原coin

默認反向mapped名：
    bitgetr Spot且前綴R → 去掉R
    binances Spot → normalizeBinanceS(nativeCoin) + "USDT"
    其他 → 原coin

getMarketSymbolRate(ex, logicalCoin, explicitMarket):
    expected=getSourceNameRate(ex,"F",logicalCoin)
    return normalize(explicitMarket)==expected.name ? expected.rate : 1
```

依據：`utils/map-config::defaultSourceName @0–48`、`defaultMappedName @0–97`、`getSourceNameRate @281–535`；`utils/market-symbols::getMarketSymbolRate @0–51`。

三種倍率必須分清：

| 值 | 改變什麼 | 不應拿來代替什麼 |
|---|---|---|
| 映射 `rate` | 邏輯幣與交易所原始幣名/單位之間的換算 | 不能拿前端顯示倍率代替 |
| 產品單位 `futureUnit/contractSize/quanto_multiplier` 等 | 基礎幣量與原生張數/整數單位/lot 的換算 | 不能假定各交易所字段語義相同 |
| SR/FR `rateMultiply` | UI 比值顯示/輸入單位 | 不是下單數量倍數 |

例如某 Binance Future 映射若把邏輯幣數量 20,000 轉成原生千倍幣數量 20，則該下單方向所需 `rate=0.001`。這只是代入 `binanceFutureTrade @1303–1305` 的 `quantity=normalizedQty*rate` 做單位說明，不證明本地配置一定存在該千倍幣映射。不能僅看幣名前綴 `1000` 就在所有 venue 自動乘除 1000。

## 3. BTC/ETH/BNB 的 Binance Spot 特殊報價資產

`getSourceNameRate @17–279` 明確讀取六個開關：`bnBTCU/bnBTCUSD1`、`bnETHU/bnETHUSD1`、`bnBNBU/bnBNBUSD1`。

```text
僅當 exchange==binance 且 product==S：
    bnBTCU    且 coin==BTCUSDT → BTCU
    bnBTCUSD1 且 coin==BTCUSDT → BTCUSD1
    ETH、BNB同理
```

開關按 U 再 USD1 的順序讀取，前一個已改寫幣名後，後一個就不再命中原 `BTCUSDT`。反向 `getMappedNameRate` 把這些原始名還原爲邏輯 `*USDT`。這解釋了“界面同爲 BTC，但兩個賬戶原始報價資產可能不同”；合約腿不能直接套用這組 Spot 特例。

## 4. 永續與交割不能只按 BTC 合併

這個版本 `isDeliveryMarketSymbol` 的**實際正則**如下，按發佈包照錄，不用交易所現在的通用命名猜測替換：

| venue | 正則 | 說明 |
|---|---|---|
| Binance | `^[A-Z0-9]+USDT_\d{6}$` | 保留六位交割日期 |
| Bybit | `^[A-Z0-9]+USDT-\d{1,2}[A-Z]{3}\d{2}$` | 保留日/月縮寫/年 |
| OKX | `^[A-Z0-9]+-USD_UM-\d{6}$` | 這裏判斷的是該特定 `USD_UM` 名稱 |
| Gate | `^[A-Z0-9]+_USDT_\d{8}$` | 保留八位交割日期 |
| 其他 | false | 此共享判定沒有分支；不代表現實平臺不提供交割 |

```text
toOkxFutureInstId(symbol):
    s=upper(symbol)
    if "-" in s: return s
    return replace(s,"USDT","-USDT-SWAP")

toGateFutureContract(symbol):
    s=upper(symbol)
    if /_USDT_\d{8}$/.test(s) or /_USDT$/.test(s): return s
    return replace(s,/USDT$/,"_USDT")

getFuturePositionKey(ex,marketSymbol,logicalCoin):
    if marketSymbol爲空: return logicalCoin
    return isDeliveryMarketSymbol(ex,marketSymbol) ? marketSymbol : logicalCoin
```

依據：`utils/future-instrument-id::toOkxFutureInstId @0–61`、`toGateFutureContract @0–88`；`utils/market-symbols::isDeliveryMarketSymbol @0–109`、`getFuturePositionKey @0–29`。日期正則識別成功不等於該合約仍在線，產品檢查還有 `getMarketDeliveryTime/checkPairAvailable`。

## 5. 穩定幣虛擬腿

SR/FR 的 `usdcNoTrade` 並不是任意穩定幣都不交易：

```text
if type in {SR,FR} and venue==binance
   and logicalCoin==USDCUSDT and usdcNoTrade:
    進入該策略虛擬腿的行情/餘額檢查例外
    Binance對應交易模塊進入不發送實際訂單的分支
else:
    正常路由和下單
```

依據：SR/FR `isNoTrade @0–67`；`binanceFutureTrade @67–116, @1130–1194`。這類卡片的兩個交易函數調用不等於兩筆真實訂單。不能推廣成 `USDT/USDC≈1` 的全部交易所公共規則。

## 6. 八個具體組合的執行展開

以下配置記號使用策略內部的幣名（如 `BTCUSDT`），不是可直接提交的 SDK `add` JSON；SDK 文檔中的 `name` 示例可爲 `ETH`。以下均假定初始化、時效、狀態、pending、限頻與對應方向准入已通過。每次調用後的訂單狀態仍由 venue 回調與查詢處理，不把“調用成功”寫成成交。

### 例 A：SF，Binance BTC Spot → OKX BTC Swap

```text
配置：type=SF, name=BTCUSDT, buyEx=binance, sellEx=okx
開：Dopen>開閾值
    q=SF.open定量結果
    BinanceSpot(BTCUSDT,BUY,q)       → Spot/槓桿賬戶分支的MARKET
    OKXFuture(BTC-USDT-SWAP,SELL,q)  → 開空，q按合約單位轉換
平：Dclose<平閾值
    BinanceSpot(...,SELL,qA)
    OKXFuture(...,BUY,qB,close=true) → 平空；尾倉時qA/qB可能不同
```

實際 `BTCUSDT` 可受 Binance 特殊報價開關改變；OKX 原生 `sz` 不可直接等同邏輯 BTC 數量。細節見[主要 CEX](venues-core-cex.md)。

### 例 B：FF，Binance 永續 → Bybit 同幣交割

```text
配置：type=FF, name=BTCUSDT
      A=binance，B=bybit，bMarketSymbol=某個符合格式且在線的交割symbol
開：F(A,BUY,q,close=false) + F(B,SELL,q,close=false)
    B保留自己的marketSymbol，不能自動改回永續BTCUSDT
平：F(A,SELL,q,close=true) + F(B,BUY,q,close=true)
    交割倉位按完整marketSymbol定位
若transferShortAtoB=true：
    開信號改爲 A BUY平空 + B SELL開空；FF.close直接返回0
```

### 例 C：FS，Binance ETH Future → OKX ETH Margin Spot

```text
配置：type=FS,name=ETHUSDT,buyEx=binance,sellEx=okx,
      spotMarginType!=spot
開信號成立後：
    q通過A合約資金檢查
    require okxSpotMarginCanSell中有ETHUSDT
    require 可借賣額度>=q
    BinanceFuture(BUY,q,close=false)
    OKXSpot(SELL,q,槓桿參數)
平：BinanceFuture(SELL,qA,close=true) + OKXSpot(BUY,qB,槓桿參數)
```

借還款語義由 OKX spot 的 `tdMode/ccy` 等原始字段及賬戶模式決定，不能在僞代碼中增寫一個通用“先借幣再賣”網絡調用。

### 例 D：SR，Gate BTC Spot → Binance ETH Future

```text
配置：type=SR,raname=BTCUSDT,rbname=ETHUSDT,A=gate,B=binance
開：A.ask/B.bid < openPosition
    假設兩腿均空，A.ask=60000，B.bid=3000
    若ratio_open_qty算出的value=120.618：
        qa=0.0020103 BTC；qb=0.040206 ETH
    GateSpot(BUY,qa) → 按市價買單quote金額生成請求
    BinanceFuture(SELL,qb,close=false)
平：A.bid/B.ask > closePosition
    分別算qa/qb，Gate賣BTC，Binance買ETH平空
```

示例值是 venue 精度處理之前的數量；不能把上面小數原樣當最終可下單量。

### 例 E：FR，OKX BTC Future → Bybit ETH Future

```text
配置：type=FR,raname=BTCUSDT,rbname=ETHUSDT,A=okx,B=bybit
假設已有A成本金額500、B成本金額480：delta=20
若本輪value=120.618：
    qa=120.618/A.ask
    qb=140.618/B.bid
開：OKX BUY開多qa + Bybit SELL開空qb
平：OKX SELL平多qa' + Bybit BUY平空qb'
    qa'/qb'由closeTrade持倉比例、金額與尾倉分支重新計算
```

### 例 F：SF，普通幣 Spot → 對應千倍幣 Future

```text
邏輯name=某幣USDT
Spot source=普通幣USDT
Future source=千倍幣USDT，配置rate使兩腿歸一化單位相同
Dopen/Dclose用歸一化後的價格
共同q=邏輯幣數量
Spot按其映射提交；Future按q*該venue映射rate及產品單位提交
```

幣名前綴和用戶顯示倍率都不是獨立換算依據。沒有讀取到對應映射時，不能宣稱兩個 symbol 已經等價。

### 例 G：SR/FR，風險資產 → Binance USDC 虛擬腿

```text
B=binance，rbname=USDCUSDT，usdcNoTrade=true
開/平仍走比值信號和該模式數量函數
A按真實產品下單
B命中專門的NoTrade路徑，不向交易所發送真實訂單
```

### 例 H：SF，Jupiter token → Hyperliquid 對應合約

```text
A=jup Spot；B=hl Future；映射/市場檢查必須先成功
開：Jupiter用quote token購買目標token
    Hyperliquid按映射後的合約coin賣出開空
平：Jupiter用token換回quote
    Hyperliquid買入平空
若啓用SF abFirst=a/b：
    正常AB分支先執行指定腿，再由下一次策略計算補另一腿
```

鏈上 token 由 chain/address/decimals 標識，不能僅按同名 ticker 認定相同資產。Binance-s / Bitget-r / Gate CFD 的組合也服從產品路由矩陣，但數量分別可能是股票數量、quote amount 或 CFD lot，見[特殊產品](venues-dex-stock.md)。

## 7. 本次沒有假裝枚舉的內容

- 未讀取真實賬戶和動態幣種配置，不能列出用戶當前每一張卡片的最終 symbol、step、餘額或借幣額度。
- 市場路由存在不證明某幣此刻在線；本文依據發佈包靜態邏輯，不把當前交易所網站的能力回填到舊版本。
- 真實配置若有第六類模式，需要對應版本/名稱才能繼續定位；本版本五類的細分已經分別列出。
