# 六種配對模式與數量僞代碼（v1.9.16）

返回[總入口](README.md)。本文翻譯發佈字節碼的業務分支，省略日誌、簽名、JS 迭代器展開；不是可直接運行的交易實現。`@N` 是對應函數內字節碼偏移。生命週期、等待和訂單恢復另見[狀態機](state-machine.md)。

## 1. 六種類型及方向

A=`buyEx`，B=`sellEx`。S 表示調用 `strategy-utils.tradeSpot`，F 表示調用 `tradeFuture`；F 的 `close` 參數表示策略意圖，交易所是否發送 reduce-only 須繼續看 venue 文件。

| 類型 | A/B | 標的 | 正常開倉 | 正常平倉 |
|---|---|---|---|---|
| SF | Spot/Future | 同一 `name` | A BUY，B SELL 開空 | A SELL，B BUY 平空 |
| FF | Future/Future | 同一 `name`，可分別覆蓋市場 symbol | A BUY 開多，B SELL 開空 | A SELL 平多，B BUY 平空 |
| FS | Future/Spot | 同一 `name` | A BUY 開多，B SELL 現貨/借幣 | A SELL 平多，B BUY 買回 |
| SS | Spot/Spot | 同一 `name` | A BUY，B SELL | A SELL，B BUY |
| SR | Spot/Future | A=`raname`，B=`rbname` | A BUY，B SELL 開空，分別定量 | A SELL，B BUY 平空，分別定量 |
| FR | Future/Future | A=`raname`，B=`rbname` | A BUY 開多，B SELL 開空，分別定量 | A SELL 平多，B BUY 平空，分別定量 |

```text
開倉方向：pa=A.ask，pb=B.bid；深度也取這兩個方向
平倉方向：pa=A.bid，pb=B.ask；深度也取這兩個方向
SF/FF/FS/SS:
    Dopen  = 2*(B.bid-A.ask)/(B.bid+A.ask)
    Dclose = 2*(B.ask-A.bid)/(B.ask+A.bid)
    open  = Dopen  > effectiveOpenPosition
    close = Dclose < effectiveClosePosition
    stop  = (stopLoss===0 or truthy(stopLoss)) and Dclose>stopLoss
SR/FR:
    Ropen=A.ask/B.bid; Rclose=A.bid/B.ask
    open  = Ropen  < effectiveOpenPosition
    close = Rclose > effectiveClosePosition
    stop  = isFinite(stopLoss) and Rclose<stopLoss
```

等於閾值不觸發。`isSamePoint` 的 epsilon 不改變前面的嚴格比較。止損是價差/比值越線，不是賬戶虧損金額。階梯存在時用本次選出的有效閾值。

新版信號證據：SF `calculateSF @10111–10121`；FF `calculateFF @9659–9669`；FS `calculateFS @9572–9582`；SS `calculateSS @9379–9389`；SR `calculateSR @9564–9616`；FR `calculateFR @9844–9896`。普通模式另有 `openPosition-closePosition <= 0.002001` 衝突檢查；`IGNORE_CONDITION_DIFF_CONFLICT` 或兩閾值同時進入 ≥9.9 / ≤−9.9 的哨兵區間可豁免。止損在普通開平之前有獨立優先分支。

## 2. 交易塊不等於交易所步長

`strategy-utils::properCount @0–354` 明確把 SS 加入普通模式分支：

```text
block(depth,minQty,maxQty):
    if depth < minQty-epsilon: return minQty
    if maxQty < depth+epsilon: return maxQty
    return max(minQty,floor(depth/minQty)*minQty)

SF/FF/FS/SS: q=block(min(兩腿對應方向深度),minQty,maxQty)
SR/FR: qa=block(depthA,raMinQty,raMaxQty)
       qb=block(depthB,rbMinQty,rbMaxQty)
```

最小一檔深度會被提高到最小交易塊，不能解釋爲永遠不超過 BBO 數量。venue 之後還有各自的 `calcPrecision`、rate、合約單位換算。

普通塊的 `usePrice` 取 SF/SS 的 A 中間價、FF/FS 的 B 中間價（`calculateSF @8287`、`calculateSS @7595`、`calculateFF @8046`、`calculateFS @7803`）；這不同於 FR 的逐腿均價優先。普通有限平倉量用持倉金額均值與階梯保留額的差除以可用開倉均價的均值（SF `@8243–8251`、FF `@8002–8010`、FS `@7759–7767`、SS `@7551–7559`）。

數量參數刷新先按參考價格累加 step，使金額超過 `minNotional`，再用 `applyInstrumentMinQty(q,step,minSize)` 提高到 instrument 的最小數量。最後按 `floor(maxNotional/(minQty*price))`、至少一個塊、`orderMaxSize` 得出 `maxQty`；`minQty>maxQty` 時下調至 `maxQty`。因此不能只把 `minNotional/price` 向上取整就宣稱完全等價。

`applyInstrumentMinQty @0–175` 對有效正數工作，以 `1e-12` 作邊界容差，把 instrument 最小數量取到可用 step；無有效 step 時返回最小數量。證據：`utils/index`；SS 刷新 `calculateSS @7774–8203`；FR `refreshSideQty @337–524`。FR/SR 按兩腿分別刷新，首次或參考價相對變化超過 10% 時重算塊；FR `refreshSideQty @220–337`。

## 3. SF：現貨與合約

```text
SF.open():
    q=properCount(openDepth)
    普通分支依次檢查 spotBuyChecker(A,q)、futureSellChecker(B,q)
    某 checker 失敗：退回 minQty 再查；最小塊仍失敗返回0
    距最近交易超過600000ms：q=minQty
    S(A,BUY,q,A.ask); F(B,SELL,q,close=false)
```

SF 的 `fullToDisableOpen` 在現貨/合約開倉 checker 的容量失敗分支中設置 `disableOpen=true`，不等於關閉 `status`。AB 補第二腿時只檢查該次要執行的腿；不能把普通雙腿檢查僞代碼套到 AB 補齊。證據：`buySpotSellFuture @31–225`。

SF 平倉從 `properCount(closeDepth)` 開始，有限數量上限按 `min(q,max(limit,minQty))` 應用。正常兩腿足額時，A 預計餘量小於 `1.44*minQty` 可賣完，B 小於 `minQty` 可買完；涉及 OKX DEX 時相應門檻改爲 `0.33*minQty`。A 尾倉觸發後，B 還有擴大清理條件。任一腿不足計劃量時進入逐腿小額處理。它不是固定 `min(A倉,B倉,q)` 兩腿同量。

### SF 與 SS 的 AB 順序分支

```text
abFirst=a/b 決定先操作哪一腿
首腿：按普通信號決定開/平，記住本批數量和 abOpenMode，翻轉下一腿
第二腿：abOpenMode強制對應方向的信號與許可，跳過機會等待
       使用 lastTradeCountForAbFirst，完成調用後清除 abOpenMode 並翻回
```

賬戶、盤口、pending 等前置條件仍存在；尾倉有獨立分支，不能說所有調用都嚴格包在 AB 中。AB 鎖存的是本批另一腿，不是整輪加滿/清零。新版 SF `buySpotSellFuture @325` 起；SS `buyASellB @325–524`，`pointCacheTime @13–26`。AB 第二腿也有跳過普通止損的分支。

### SF 與 SS 的下單前再平衡

```text
非AB；TradeData空；未stopTrade/singleLeg；step/minQty有效；兩腿倉位非負
diff=A持倉-B持倉；abs(diff)<step則不處理
開倉方向：補少的一腿；平倉方向：減多的一腿
所選方向價格必須有效；abs(diff)*price >= 8
q = minQty if abs(diff)>=minQty else floor(abs(diff)/step)*step
要求 q>=step 且 q*price>=10.11
開倉還檢查所選腿checker；提交一腿並更新時間/限頻狀態，結束本輪
```

SF 先要求 A 現貨交易所屬於 `{gate,bitget,htx,mexc}`；SS 則對**本次選中的交易所**應用這份白名單。SS `preTradeRebalance @0–442`，白名單位於該函數數組常量 `[23]`，已展開四個元素；SF `preTradeRebalance @0–35`。該分支是 Astro 的可觀察單腿行爲，不是本倉庫雙腿正常下單合同。

## 4. FF：合約與合約，包含移倉

```text
FF.open():
    q=properCount(openDepth)
    closeA=transferShortAtoB; closeB=transferLongBtoA
    非減倉的腿運行開倉資金/上限checker，失敗退minQty複查
    超過600000ms未交易：q=minQty
    F(A,BUY,q,closeA,firstFutureOpt)
    F(B,SELL,q,closeB,secondFutureOpt)

FF.close(limit=Infinity):
    if isTransferMode: return 0
    q=properCount(closeDepth); 有限limit按max(limit,minQty)限制
    兩腿正倉且任一小於q：q=min(A倉,B倉)，雙腿減倉
    否則檢查兩腿可平量，必要時回退minQty
    F(A,SELL,q,true); F(B,BUY,q,true)
```

`openTrade @31–167` 區分兩腿 reduce-only 意圖；`closeTrade` 入口檢查移倉模式。移倉 A 平空→B 開空，或 B 平多→A 開多，借用開倉信號；普通 close 直接返回，不能據普通止損信號推導移倉一定反向平倉。兩腿各自保留 `firstFutureOpt/secondFutureOpt`，包括獨立市場 symbol。

## 5. FS：合約與現貨

```text
FS.open():
    q=properCount(openDepth)
    futureBuyChecker(A,q)失敗時退minQty；仍失敗返回0
    超過600000ms未交易：q=minQty
    margin現貨路徑另查借幣額度：
        Bitget統一賬戶：緩存額度不足q則返回
        OKX：額度緩存未初始化或額度不足q則返回
    F(A,BUY,q,false); S(B,SELL,q,B.bid)

FS.close(limit=Infinity):
    q=properCount(closeDepth)，按有限limit限制
    a=A合約多倉；b=B策略記錄的待買回數量
    足額分支：A餘量<1.44*minQty時平完，B餘量<minQty時買完
    A觸發尾倉且B餘量<3.3*minQty時連同B收尾
    不足額分支：各腿按自身正餘量處理；A近似0時可直接返回
```

B 的待買回量不能用錢包餘額替代。新版 `buyFutureSellSpot @347–557` 明確保留 OKX 額度緩存門禁，提交在 `@618–688`。現貨保證金的借還字段仍由各 venue 實現；沒有“所有交易所統一借幣”的策略保證。

## 6. SS：現貨與現貨

SS 有獨立 `calculateSS`，兩邊都取 Spot 盤口、賬戶及獨立 `aSpotMarginType/bSpotMarginType`。`tradeA @0–78` 複製卡片並設 `type=SF`、A 保證金模式與 A spot step；`tradeB @0–89` 設 `type=FS`、B 模式與 B spot step，再調用共享 Spot 分發。這是複用下單參數語義，不是執行整套 SF/FS 策略。

```text
SS.open():
    q=properCount(openDepth)
    A運行spotBuyChecker；B運行bSellChecker
    bSellChecker = (bPositionBalance or 0)+q <= maxHoldCoins
    失敗退minQty再檢查，仍失敗返回0
    長時間未交易退minQty；AB時執行本次對應腿
    非AB：tradeA(BUY,q,A.ask); tradeB(SELL,q)

SS.close():
    q=properCount(closeDepth)，有限limit按max(limit,minQty)限制
    a/b讀取策略的aExPosition/bExPosition
    A尾倉閾值1.44*minQty；B尾倉閾值minQty
    A尾倉觸發後，B餘量<3.3*minQty時也買完
    涉及OKXDEX時這些尾倉倍率改成0.33
    不足額時按各腿正餘量處理；非AB正常方向爲A SELL、B BUY
```

證據：`buyASellB @0–567`，`bSellChecker @0–26`，`getBPositionBalance @0–9`，`sellABuyB @96–248,@411–462`。B checker 沒有讀取 FS 的 OKX/Bitget 借幣額度緩存；現貨賣出是否被交易所接受仍取決於庫存、保證金產品和下單模塊，不能從“SS 可選”推導所有現貨都可借幣做空。

**SS 風險分支與其他五類不同：** `calculateSS @4042–4043` 將強減標誌置 false；本函數沒有再寫該局部值。`mmrForbidOpenTrade`、`liqForbidOpenTrade` 均直接返回 false；雖然保留強減的後續分支外形，不能認定 SS 實際啓用了合約 MMR/爆倉距離強減。SS 仍有正常價差止損與顯式再平衡。

## 7. SR 與默認比例 FR：成本金額補差

SR 不應用 FR 的自定義價值比例；FR 的比例無效、未配置或等於1，也進入以下分支。

```text
open():
    qa/qb=properCount(兩腿開倉深度)
    兩腿資金/上限checker，失敗各退ra/rbMinQty再查
    超過600000ms未交易：各取最小塊
    delta=avgA*positionA-avgB*positionB
    value=max(min(qa*pa,qb*pb),minA*pa,minB*pb)+0.618
    qa=(value-min(delta,0))/pa
    qb=(value+max(delta,0))/pb
    SR: S(A,BUY,qa)+F(B,SELL,qb,false)
    FR: F(A,BUY,qa,false)+F(B,SELL,qb,false)
```

檢查發生在金額補差之前；沒有源碼證據支持把這一段改寫成最終數量的原子雙腿 prepare。SR `openTrade @444–775`；FR 默認分支 `openTrade @1136–1795`。

默認平倉保留舊算法：先處理兩腿正倉且某腿不足計劃塊的小額分支；否則檢查可平量，計算本輪公共金額，按有限需減金額限制，並防止基礎金額超過任一腿當前價值。隨後用成本金額差和 `positionData.positionRate` 修正兩腿數量：

```text
delta=avgA*a-avgB*b
value=max(min(qa*pa,qb*pb),minA*pa,minB*pb)
有限減倉金額L：value=min(value,max(L,minA*pa,minB*pb))
value超過a*pa或b*pb：限制value並將delta清零
qa=value/pa; qb=value/pb
positionRate缺失且b非零：保存a/b
if positionRate>1 and delta不近似0:
    qa=qb*positionRate+delta/pa
    qa<minA時：qa=minA; qb=(value-delta)/pb
else if positionRate非零 and delta不近似0:
    qb=qa/positionRate-delta/pb
    qb<minB時：qb=minB; qa=(value+delta)/pa
A預計餘量<2*minA：A全平；B餘量價值<150或餘量<maxB則B也全平
B預計餘量<2*minB：B全平；A同樣檢查150/maxA
```

FR `closeTrade @969–1737` 是早期小額分支，兩個 `floatEqual` 均讀取 A 倉位，不能擅自改寫爲 A/B 各一次；`@1975–2749` 爲金額與倉位比例修正，`@2749` 起爲尾倉。SR 對應 A 腿調用 Spot，不能把 Future 的 close 參數複製過去。

## 8. 新版 FR 自定義價值比例

`utils/position-value-ratio` 明確只對 `type=FR` 接受 `[0.1,10]` 的有限數值，非法值回退1；比例不等於1才走新分支。定義 `r=A價值/B價值`，`sa=min(r,1)`，`sb=min(1/r,1)`。

```text
FR.customOpen():
    qa/qb=properCount(depthA,depthB)，長時間未交易各退最小塊
    VA=(avgA or pa)*positionA; VB=(avgB or pb)*positionB
    minLarge=max(minA*pa/sa,minB*pb/sb)
    increment=max(minLarge,min(qa*pa/sa,qb*pb/sb))
    currentLarge=max(VA/sa,VB/sb)
    nextLarge=min(max(0,maxTradeUSDT-0.618),currentLarge+increment)
    addA=max(0,nextLarge*sa-VA); addB=max(0,nextLarge*sb-VB)
    qa=toStepQty(addA/pa,A); qb=toStepQty(addB/pb,B)
    若其中一腿爲0：執行selectRatioOpenQuantities
    對非零計劃分別做最終開倉checker；失敗則本次不提交
    僅提交非零腿，返回[qa,qb]
```

`toStepQty @0–112` 向下取市場 step，不足本腿最小交易塊且不近似相等時返回0。`selectRatioOpenQuantities @0–242` 檢查現有非零單腿候選，以及零腿的一個最小塊候選；只保留令 `abs(VA-r*VB)` **嚴格下降**的候選，選擇誤差最小者，均不能改善則返回雙零。兩腿都正時直接保留。

例如 r=2、當前價值100/20、增量40、上限130，公共計劃返回增加30/45；上限90時返回0/25，不會爲了上限而在開倉函數主動減掉 A。此例已直接調用發佈包純函數驗證。最終是否下單還受取整和 checker 控制。

```text
FR.customClose(L=Infinity):
    任一倉位爲0：return0
    h=min(計劃qa/a,計劃qb/b,1)
    若L有限：h=min(h,L/max(a*pa,b*pb))
    否則：h=max(h,minA/a,minB/b)，但最小比例>1時不提高
    h非有限或<=0：return0
    qa/qb=按同一h減倉，並各自toStepQty；h>=1時直接全部倉位
    兩腿量化後都非零且兩邊餘量都<2*各自minQty：改爲雙腿全平
    非全平時檢查兩腿可平量；任何一腿爲0/檢查失敗則return0
    F(A,SELL,qa,true); F(B,BUY,qb,true)
```

證據：FR `openTrade @208–1135`、`closeTrade @240–969`；純 helper `planOpenValues @0–170`、`singleOpenOrderImprovesRatio @0–139`、`ensureProportionalCloseMinRate @0–109`、`shouldCloseAllPositions @0–50`。自定義平倉按當前兩腿持倉同比例減，不重新按即時價格重建 r 的數量目標；它與上一節默認分支不同。

## 9. 階梯、容量與顯式再平衡

FR 新版階梯仍以 `(avgA*a+avgB*b)/2` 計算持倉金額，預留爲兩腿最小塊金額較大者（缺值回退 minNotional）再加3；自定義比例分支沒有把這段階梯統計改成較大腿價值。開倉階梯按實時比值下降選檔並更新容量，容量已用完將本次開倉閾值置0；平倉階梯選擇保留金額並傳入需減金額。證據：`calculateFR @8297–8881`。單筆 `min/maxNotional` 與總容量 `maxTradeUSDT` 是兩組參數。

FR `refreshSideQty @117–216` 在自定義比例時把最大持倉金額乘本腿 scale；默認比例不乘。分母優先使用開倉均價，無均價再用當前價。因此不能把報價一變就重配全局數量視爲這裏的正常交易行爲。

六類均有一次性的 `shouldReBalance` 分支。SF/FF/FS/SS 比數量差；SR 比成本金額差；FR 自定義比例用 `E=VA-r*VB`，默認用 `VA-VB`。

```text
FR自定義再平衡:
    M=maxNotional or 100
    e=min(abs(E),M*min(1,r))
    E>0: reduce -> 減A，金額e；fill -> 加B，金額e/r
    E<0: reduce -> 減B，金額e/r；fill -> 加A，金額e
    以所選方向價格換數量，toStepQty；零/不足時存在退最小塊複查
    檢查所選腿後僅提交一次
```

FR `calculateFR @5177–5427,@5591–6739`。分支消費標誌，可清理本卡 TradeData、重置停單標記；它位於普通啓用/開始時間門禁之前，但新版五個舊模式還先檢查確認保護期。不要把它與 SF/SS 下單前再平衡或本倉庫150ms補倉器混同。
