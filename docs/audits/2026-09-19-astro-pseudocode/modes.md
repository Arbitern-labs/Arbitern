# 配對模式僞代碼

返回[總入口](README.md)。這裏的僞代碼是字節碼控制流的語義翻譯，省略日誌和 JS 迭代器展開；`原函數(...)` 表示保留該函數的職責，不能理解爲另造算法。交易所下單參數在三個 venue 文件中展開。

## 1. 閱讀記號與共同輸入

```text
A = buyEx 腿；B = sellEx 腿
S(ex, coin, side, qty, price, options) = strategy-utils.tradeSpot(...)
F(ex, coin, side, qty, close, options) = strategy-utils.tradeFuture(...)
# close 表達策略層平倉意圖；由交易所翻譯成 reduceOnly/posSide/offset 等
# 兩次 S/F 調用不表示 await 前一筆成交，也不保證原子成交

SF/FF/FS: coinA = coinB = name
SR/FR:    coinA = raname; coinB = rbname
openPriceA = A.ask; openPriceB = B.bid
closePriceA = A.bid; closePriceB = B.ask
openDepthA/B、closeDepthA/B = 上述同方向的一檔數量
```

盤口價格/數量已走市場映射和單位歸一化；取價函數要求 ask > bid + epsilon、兩側非空且價格對應數量有效，否則返回空或拋錯。見 `strategy-utils::getOrderBookPrice @0–273`。

## 2. 每次計算的門禁與信號

以下主幹以 FR 的實際順序爲基準；其他模式的信號/許可計算排列略有差異，SF 子分支另列。五種模式都有顯式再平衡。

```text
on_strategy_event(pair):
    if 啓動初始等待未結束: return       # strategy::calculate 最初 1200ms
    if 本卡計算節流未到: return         # FR calculateFR 可見 20ms
    if 賬戶/盤口未初始化 or !areBooksFresh(...) or 交易通道不可用: return
    讀取當前倉位、均價、賬戶 MMR、爆倉距離
    forceReduce = 賬戶風險強減條件成立

    if shouldReBalance:
        消費標誌；執行顯式再平衡（第8節）；return

    if !forceReduce and (now < startTime or !status): return
    if pending訂單需要等待/恢復:
        執行第9節恢復分支；return（強減的專門分支除外）

    更新本次階梯閾值、持倉額度、最小/最大塊
    if forceReduce:
        調用本模式 close 函數
        按其返回值記錄強減與禁開狀態
        return
    if LAST_TRADE[id].stopTrade: return

    if type in {SF, FF, FS}:
        openMetric  = 2*(B.bid-A.ask)/(B.bid+A.ask)
        closeMetric = 2*(B.ask-A.bid)/(B.ask+A.bid)
        openSignal  = openMetric > effectiveOpenPosition
        closeSignal = closeMetric < effectiveClosePosition
        stopSignal  = (stopLoss === 0 or truthy(stopLoss)) and closeMetric > stopLoss
    else:
        openMetric  = A.ask/B.bid
        closeMetric = A.bid/B.ask
        openSignal  = openMetric < effectiveOpenPosition
        closeSignal = closeMetric > effectiveClosePosition
        stopSignal  = isFinite(stopLoss) and closeMetric < stopLoss

    SF 若處在 AB 第二腿：改寫方向信號和許可（第3節）
    if 三種信號均不成立: return
    if !stopSignal and !pointCacheTime(): return
    allowOpen  = !disableOpen  and isSamePoint(openMetric, 開倉側)
    allowClose = !disableClose and isSamePoint(closeMetric, 平倉側)
    SF AB 第二腿可覆蓋 allowOpen/allowClose
    if 任一需要的交易所限頻器不允許 or Lighter共享限頻器不允許: return

    if stopSignal and 非SF的AB補齊分支:
        disableOpen = true
        調用本模式 close；return
    if openSignal and allowOpen and closeSignal and allowClose:
        報開平衝突；return
    普通價差模式另檢查閾值間距衝突
    if openSignal and allowOpen:
        if !vipBuy or checkHoldLimit or MMR禁開 or 爆倉距離禁開: return
        執行本模式 open
    else if closeSignal and allowClose:
        執行本模式 close
    依據執行函數返回值記錄本輪時間/限頻狀態
```

普通價差的間距檢查：`openPosition-closePosition <= 0.002001` 時阻止普通執行；`IGNORE_CONDITION_DIFF_CONFLICT` 或兩值都 ≥9.9 / 都 ≤−9.9 時豁免。止損判斷在這之後的正常開平之前優先執行，不能把間距檢查挪到整個函數入口。

機會等待：標準 111ms；慢速 SF/FF 288ms、其他 222ms；搶單直接通過。緩存過期爲 SF/FF 慢速 20s、其他 60s。通過後寫 `ts=now-delay`，不是“每次交易後必須等這麼久”。完整門禁定位見[狀態機報告第3–8節](../2026-09-19-astro-open-close-state-machine.md)。

## 3. SF：同幣現貨 / 合約

### 普通開倉

```text
SF.open():
    q = properCount(min(A.ask.qty, B.bid.qty))
    檢查 spotBuyChecker(A,q)，失敗則退回 minQty 再檢查，仍失敗 return 0
    檢查 futureSellChecker(B,q)，失敗則退回 minQty 再檢查，仍失敗 return 0
    if now-lastTrade.ts > 600000: q = minQty
    S(A, name, BUY,  q, A.ask, options)
    F(B, name, SELL, q, false, options)
    return q
```

`fullToDisableOpen` 在以上兩個 checker 的持倉上限失敗分支中把 `disableOpen=true`；它沒有把 `status=false`，也不是五種模式共有的行爲。定位：`spotBuyChecker @348–491`、`futureSellChecker @359–502`。

### 平倉和尾倉

```text
SF.close(limitQty=Infinity):
    q = properCount(min(A.bid.qty, B.ask.qty))
    if isFinite(limitQty): q = min(q, max(limitQty,minQty))
    a = 可賣現貨持倉; b = 可平合約空倉
    remA = a-q; remB = b-q
    if remA >= 0 and remB >= 0:
        tailA = remA < (hasOkxdex ? 0.33 : 1.44)*minQty
        tailB = remB < (hasOkxdex ? 0.33 : 1)*minQty
        tailA 時按 a 賣出，並設 tmpSpotSellTail
        tailB 時按 b 買入平空
        未進入尾倉分支的腿走正常 q（AB 時走下述順序分支）
        A尾倉觸發後，B的餘量另有擴大清理條件
    else:
        進入 sellSpotBuyFuture 的小額清理分支
        各腿按自身剩餘持倉處理，不保證始終同數量
    return 本輪執行數量摘要
```

不能把 SF 平倉簡化爲無條件兩腿各下 `min(a,b,q)`，否則會丟掉尾倉和 AB 行爲。證據：`sellSpotBuyFuture @0–286`，後續尾倉/AB 分支見同函數。

### AB 順序執行

```text
abFirst=a: 首腿=A；abFirst=b: 首腿=B
初始化 abFirstShouldTradeLeft = (abFirst == a)

若當前仍是首腿：
    用正常信號選擇開/平
    記錄 abOpenMode=true/false 和 lastTradeCountForAbFirst
    正常 AB 分支只調用當前腿，翻轉 abFirstShouldTradeLeft
若當前已是第二腿：
    abOpenMode=true  → 強制開信號與開許可、關閉平信號
    abOpenMode=false → 強制平信號與平許可、關閉開信號
    跳過機會等待，跳過普通止損分支
    用記錄數量完成對應腿，清除 abOpenMode，翻轉回首腿
# 初始化、盤口、pending、資金等前置檢查仍然存在
# 尾倉有獨立分支，不能把每一處 S/F 調用都視爲被 AB 包住
```

證據：`calculateSF @6940–7253, @9746–9786, @9894–9910`；`buySpotSellFuture @325–555`。AB 只記住這一批的開/平方向，沒有“觸發一次後必須整倉加滿/清零”的狀態。

### 下單前再平衡

SF 還存在 `preTradeRebalance(isOpen)`，不能與 SR/FR 的顯式 `shouldReBalance` 混爲一談：

```text
if spotExchange not in {gate,bitget,htx,mexc} or isAbMode: return false
if TradeData[id].size != 0 or stopTrade or singleLeg: return false
if stepSize/minQty無效 or aPosition<0 or bPosition<0: return false
diff = aPosition-bPosition
if abs(diff)<stepSize: return false
if isOpen:
    diff<0 → 只買A現貨；否則只開B空倉
else:
    diff>0 → 只賣A現貨；否則只買B平空
p = 所選方向盤口價
if !p or abs(diff)*p < 8: return false
q = abs(diff)>=minQty ? minQty : floor(abs(diff)/stepSize)*stepSize
if q<stepSize or q*p<10.11: return false
if isOpen and 所選腿開倉checker不通過: return false
提交所選一腿，更新時間及對應限頻器；return true
```

證據：`preTradeRebalance @0–446, @1002–1173`。白名單來自該函數常量池數組的靜態展開；`calculateSF @11424–11440` 在正常開倉前調用它（參數true），`@11631–11647` 在正常平倉前調用它（參數false），返回true則結束本輪。這個分支也說明參考包並非所有正常觸發都嚴格雙腿同時提交；它不是本倉庫應採用的生產合同。

## 4. FF：同幣合約 / 合約

```text
FF.open():
    q = properCount(min(A.ask.qty, B.bid.qty))
    closeA = transferShortAtoB
    closeB = transferLongBtoA
    if !closeA: 檢查 A 開多資金/上限，必要時退回 minQty，失敗 return 0
    if !closeB: 檢查 B 開空資金/上限，必要時退回 minQty，失敗 return 0
    if now-lastTrade.ts > 600000: q=minQty
    F(A,name,BUY, q,closeA,firstFutureOpt)
    F(B,name,SELL,q,closeB,secondFutureOpt)
    return q

FF.close(limitQty=Infinity):
    if transferShortAtoB or transferLongBtoA: return 0
    q = properCount(min(A.bid.qty, B.ask.qty))
    if isFinite(limitQty): q=min(q,max(limitQty,minQty))
    a=getFirstPositionBalance(); b=getSecondPositionBalance()
    if a>0 and b>0 and 兩者均非floatEqual(0) and (a<q or b<q):
        q=min(a,b)
        F(A,name,SELL,q,true,firstFutureOpt)
        F(B,name,BUY, q,true,secondFutureOpt)
        return q
    檢查 A/B 可平持倉；計劃量不可行時退回 minQty 再檢查
    通過後 F(A,SELL,close=true) + F(B,BUY,close=true)
```

`firstFutureOpt/secondFutureOpt` 保留兩腿各自的 `marketSymbol` 等選項，同幣不同交割日不應合成一個 symbol。證據：`openTrade @0–335`、`closeTrade @0–401`。移倉的方向是 A 平空→B 開空，或 B 平多→A 開多；普通 close 直接返回，不能把移倉當成普通 FF 的反向開平。

## 5. FS：同幣合約 / 現貨

```text
FS.open():
    q = properCount(min(A.ask.qty, B.bid.qty))
    檢查 futureBuyChecker(A,q)；必要時退 minQty；仍失敗 return 0
    if now-lastTrade.ts > 600000: q=minQty
    if spotMarginType != "spot":
        if sellEx==bitget and bitget-unified:
            available = bitgetSpotMarginCanSell[交易幣名]
                        或配置name的緩存值，缺失回退0
            if available<q: return 0
        if sellEx==okx:
            if 緩存中沒有name: return 0   # 借幣額度未初始化
            if okxSpotMarginCanSell[name]<q: return 0
    F(A,name,BUY, q,false,options)
    S(B,name,SELL,q,B.bid,options)
    return q
```

證據：`buyFutureSellSpot @0–642`。這裏是明確的逐交易所差異，不是所有 Spot 產品都複用一份借幣額度邏輯；真正的借還款字段見各交易所文檔。

```text
FS.close(limitQty=Infinity):
    q = properCount(min(A.bid.qty,B.ask.qty))
    有限limitQty時 q=min(q,max(limitQty,minQty))
    a=合約多倉可平數量; b=現貨腿需買回數量
    remA=a-q; remB=b-q
    if remA>=0 and remB>=0:
        qA = a if remA<1.44*minQty else q
        qB = b if remB<minQty else q
        if A觸發尾倉 and remB<3.3*minQty: qB=b
        F(A,name,SELL,qA,true,options)
        S(B,name,BUY,qB,B.ask,options)
    else:
        if floatEqual(a,0): return 0
        # 小額清理：不足q的一側用自身正餘量，否則用q；零量跳過
        qA = a if remA<=0 else q
        qB = b if remB<=0 else q
        對非零可處理腿分別調用 F(A,SELL,close=true)、S(B,BUY)
    return max(本輪A數量, 本輪B數量)
```

證據：`sellFutureBuySpot @0–965`。這裏 `b` 由 FS 的倉位讀取函數提供，不能用“現貨錢包當前餘額”替代做空/買回計量；本函數在合約腿爲零時可以直接返回，不能推導它會無條件掃清另一腿。

## 6. SR：異幣現貨 / 合約

```text
SR.open():
    (qa,qb) = ratio_open_qty(A.ask, B.bid)  # 第7節公式
    S(A,raname,BUY, qa,A.ask,options)
    F(B,rbname,SELL,qb,false,options)

SR.close(需減金額=Infinity):
    使用第7節FR.close相同的定量分支：早期小額清理、checker、
    金額上限、positionRate修正與兩腿尾倉；傳入相同的需減金額
    每處A腿的 F(A,SELL,q,true) 替換爲 S(A,SELL,q,A.bid)
    B腿仍爲 F(B,BUY,q,true)
    S(A,raname,SELL,qa,A.bid,options)
    F(B,rbname,BUY, qb,true,options)
```

A 是現貨腿，資金與倉位走 Spot 讀取和 checker；B 是合約腿。與 SF 的主要差別是 **原始比值條件、不同幣名、各腿最小塊與持倉額度、按成本金額修正數量、階梯與顯式再平衡**，不能只把 SF 的 `name` 改成兩個字符串。

`strategy-SR::openTrade @444–775` 與 FR 對應金額公式一致；最終 A 調用 `tradeSpot`，B 調用 `tradeFuture`。另外對 `SR/FR::closeTrade` 逐指令比較後，定量運算和分支結構相同；主要區別是 A 的 `tradeSpot(..., closeFirstPrice.price, ...)` 與 `tradeFuture(..., true, ...)`。因此第7節的完整平倉公式同時覆蓋 SR，A 的 checker/倉位來源仍使用本模式現貨語義，不能把 FR 的合約 close 參數搬到 Spot。

## 7. FR：異幣合約 / 合約；比值模式定量

### 開倉定量的實際公式（SR 同公式）

```text
ratio_open_qty(pa=A.ask,pb=B.bid):
    (qa,qb) = properCount(各腿開倉方向深度)
    分別檢查A/B資金與持倉上限；各自失敗則回退raMinQty/rbMinQty複查
    if 任一仍失敗: return 無交易
    if now-lastTrade.ts > 600000:
        qa=raMinQty; qb=rbMinQty

    delta = avgOpenAExPrice*positionA - avgOpenBExPrice*positionB
    value = min(qa*pa,qb*pb)
    value = max(value,raMinQty*pa,rbMinQty*pb) + 0.618
    qa = (value - min(delta,0))/pa
    qb = (value + max(delta,0))/pb
    return (qa,qb)     # 原函數接着調用venue，由venue完成本市場精度轉換

FR.open():
    (qa,qb)=ratio_open_qty(A.ask,B.bid)
    F(A,raname,BUY, qa,false,options)
    F(B,rbname,SELL,qb,false,options)
```

如果 A 已有成本金額比 B 多 20，公式增加 B 的本輪金額；如果 A 少 20，則增加 A 的金額。因此不是同幣數量對齊，也不是每次固定兩個完全相等的名義金額。檢查在金額差修正之前，不能憑本文給它增補一個源碼沒有的最終雙腿原子 prepare。證據：`strategy-FR::openTrade @190–333, @397–767`。

### 平倉的數量分支

```text
FR.close(需減金額=Infinity):
    (qa,qb)=properCount(A.bid.qty,B.ask.qty)
    a=positionA; b=positionB
    if a>0 and b>0 and a不近似0 and (a<qa or b<qb):
        if a<qa:
            qa=a
            qb=(b if abs(b-qb)<rbMaxQty else min(b,qb))
        else:
            qa=(a if abs(a-qa)<raMaxQty else min(a,qa))
            qb=b
        F(A,SELL,qa,close=true); F(B,BUY,qb,close=true); return [qa,qb]
        # @240–272的兩次floatEqual實際均讀取A，不擅自改成A/B各一次
    否則分別檢查可平數量，必要時退各自最小塊
    delta=avgOpenAExPrice*a-avgOpenBExPrice*b
    minValue=max(raMinQty*A.bid,rbMinQty*B.ask)
    value=max(min(qa*A.bid,qb*B.ask),minValue)
    if isFinite(需減金額): value=min(value,max(需減金額,minValue))
    if value>a*A.bid+Number.EPSILON: value=a*A.bid; delta=0
    if value>b*B.ask+Number.EPSILON: value=b*B.ask; delta=0
    qa=value/A.bid; qb=value/B.ask
    ratio=positionData.positionRate
    if !ratio and b: ratio=a/b; 保存ratio
    if ratio and delta不近似0:
        if ratio>1:
            qa=qb*ratio+delta/A.bid
            if qa<raMinQty:
                qa=raMinQty; qb=(value-delta)/B.ask
        else:
            qb=qa/ratio-delta/B.ask
            if qb<rbMinQty:
                qb=rbMinQty; qa=(value+delta)/A.bid
    remA=a-qa; remB=b-qb
    if remA<2*raMinQty:
        qa=a
        if remB*B.ask<150 or remB<rbMaxQty: qb=b
    if remB<2*rbMinQty:
        qb=b
        if remA*A.bid<150 or remA<raMaxQty: qa=a
    F(A,raname,SELL,qa,true,options)
    F(B,rbname,BUY, qb,true,options)
```

以上金額、持倉比例與尾倉公式按指令展開；日誌、JS 迭代器及各腿 checker 保留爲語義調用，不是可以直接下單運行的實現。依據：`closeTrade @240–979` 早期清理，`@1000–1168` checker，`@1238–1681` 金額，`@1682–1888` 持倉比例，`@1889–2053` 尾倉。

### 階梯與刷新

```text
referencePrice = 有效開倉均價，否則當前價格
每腿 maxHoldCoins = (maxTradeUSDT-0.618)/referencePrice
首次或referencePrice變化超過10%時，刷新最小/最大交易塊

持倉金額 = (positionA*avgA + positionB*avgB)/2
預留 = max(raMinQty*raOldPrice, rbMinQty*rbOldPrice) + 3
       # 缺有效數量值時，用minNotional作基礎
開倉階梯：按實時比值下降選更深檔，更新openPosition和maxTradeUSDT
該檔容量已被持倉金額+預留佔滿時，本次openPosition置0
平倉階梯：根據當前金額和保留額度選擇closePosition，並傳遞需減金額
```

證據：`calculateFR @7700–8380`、`refreshRateQtyConfig @0–148`、`refreshSideQty @74–250`。`usdcNoTrade` 命中的 Binance USDCUSDT 腿還有虛擬行情、checker 放行及不發送實際交易的分支，見[幣對文件](symbols-and-examples.md)。

## 8. 五種模式的顯式再平衡

SF/FF/FS 直接比較兩腿數量，SR/FR 比較成本金額；提交方向由該模式的腿角色決定。

```text
普通模式的顯式再平衡：
    消費shouldReBalance，清除reBalanceMode，清理本卡非空TradeData
    if aExPosition<0 or bExPosition<0: return
    stopTrade已置位時重置stopTrade和singleLeg
    diff=aExPosition-bExPosition
    FF額外在floatEqual(diff,0)時直接返回
    reduce → 選擇數量多的腿，按該腿平倉方向交易
    fill   → 選擇數量少的腿，按該腿開倉方向交易
    p=所選腿對應方向價格
    q=min(abs(diff),(maxNotional or 100)/p)
    更新lastTrade.ts，調用所選S/F，然後返回
    # 這裏沒有把普通雙腿checker/pointCache重新跑一遍

SR/FR：
if shouldReBalance:
    shouldReBalance=false
    清理本卡TradeData；按分支重置singleLeg/stopTrade
    valueA=positionA*avgA; valueB=positionB*avgB
    amount=min(abs(valueA-valueB), maxNotional)
    if reBalanceMode == "reduce":
        價值大的腿按平倉方向減倉
    else:
        價值小的腿按開倉方向補倉
    使用所選腿數量步長/額度/餘額檢查
    本次只執行所選一腿，然後返回
```

定位：SF `calculateSF @4481–5412`，FF `calculateFF @4531–5508`，FS `calculateFS @4256–5183`，FR `calculateFR @4323–6266`。此分支早於 `status/startTime/pending` 的正常門禁，不等於每次行情都會自動修復，也不等於本倉庫獨立補倉器。

## 9. 未完成訂單狀態（恢復概括）

```text
if TradeData[id].size == 0:
    reOrderTimes=0
    繼續判斷本次行情
else:
    if now-lastTrade.ts <= 8000: return WAIT
    if size >= 2: singleLeg=1; stopTrade=true; return STOP
    pending=唯一剩餘描述符
    maxTimes=強減 ? 12 : 2     # 已確認FR/FF；FF另有retry100times覆蓋
    if pending.times >= maxTimes:
        singleLeg=1; stopTrade=true; return STOP
    lastTrade.ts=now
    pending.reOrderCallback()
    return WAIT

獨立訂單查詢隊列每333ms推進：
    普通項滿4800ms後進入交易所查單處理
    Gate CrossEx按自己的delayMs/默認延時
    查詢、撤單、成交量補記、刪除pending均按venue路徑處理
```

原單計入 `times`。不能把“最多2次”解釋成另加兩次重試；也不能把 ACK、pending 刪除、權威倉位收斂當同一件事。各交易所回調的細節見對應 venue 文檔；完整偏移見[狀態機報告第8節](../2026-09-19-astro-open-close-state-machine.md)。

## 10. `properCount` 的共同實現

```text
blockCount(depth,min,max):
    if depth < min-epsilon: return min
    if max < depth+epsilon: return max
    return max(min, floor(depth/min)*min)

SF/FF/FS: return blockCount(depth, minQty,maxQty)
SR/FR:    return [blockCount(depthA,raMinQty,raMaxQty),
                 blockCount(depthB,rbMinQty,rbMaxQty)]
```

這裏取整單位是策略的 `minQty` 交易塊，不能直接重命名成交易所 `quantityStep`。市場原始 precision/step 的轉換還在 instrument 和下單模塊。函數會把很小的一檔深度提升爲最小塊；因此 Astro 的單量不總是小於一檔深度。證據：`strategy-utils::properCount @0–342`。
