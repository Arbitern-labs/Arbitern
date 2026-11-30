# Astro v1.8.16：開倉、平倉條件與狀態機

結論：Astro 的正常交易是“每次行情重新判定條件 → 提交一批訂單 → 等待訂單處理 → 再判定”。普通 SF/FF/FS 做價差收斂，SR/FR 做 A/B 比值迴歸；正常開倉和平倉均爲嚴格不等式。沒有在這五個策略計算函數中發現“開倉觸發後必須加滿、平倉觸發後必須一直清零”的階段鎖存。止損、賬戶風險強制減倉、顯式再平衡和未完成訂單恢復是另外的分支。

本文描述參考包行爲，**不是 arbitern 的生產執行合同**；沒有修改生產交易邏輯、配置、倉位或架構圖。

## 1. 證據與閱讀方式

輸入目錄：`SourceCode/astro/releases/v1.8.16/extracted/astro-core/src/`。後端僅有 `.jsc` 發佈字節碼，不是可直接閱讀的 JavaScript 源文件。

本次以 Node v23.11.1 重新靜態反彙編 `strategy`、`strategy-SF/FF/FS/SR/FR`、`strategy-utils` 和 `trade/_order-check`，覈對真實比較指令和跳轉關係；原件 SHA-256 與[已有快照清單](2026-09-17-astro-comparison/astro-sha256.txt)一致。只取得 CommonJS wrapper，未調用這些交易模塊的 wrapper、未啓動 Astro 服務。

下文 `calculateFR @9220` 表示函數內字節碼偏移，不是原始 JS 行號；源碼入口見文末。狀態名稱是對分散變量和分支的歸納，不代表 Astro 定義了對應的 enum。已有[共享純模塊離線檢查](2026-09-17-astro-comparison/astro-offline.cjs)本次復跑 11/11 通過；完整策略、真實成交和異常恢復僅作靜態分析，未執行端到端實盤驗證。

## 2. 正常開平倉的公式

A 爲配置中的 `buyEx` 腿，B 爲 `sellEx` 腿。ask 是賣一，bid 是買一；普通套利開倉買 A、賣 B，平倉賣 A、買 B。Spot 腿的賣出按相應現貨/槓桿產品處理，不應統一稱爲開合約空倉。SF 的 AB 分腿模式、FF 的移倉模式見第 9 節。

| 策略 | A / B 產品 | 開倉指標與條件 | 平倉指標與條件 | 止損條件 |
|---|---|---|---|---|
| SF | Spot / Future | `Dopen > openPosition` | `Dclose < closePosition` | `Dclose > stopLoss` |
| FF | Future / Future | 同上 | 同上 | 同上 |
| FS | Future / Spot | 同上 | 同上 | 同上 |
| SR | Spot / Future | `Ropen < openPosition` | `Rclose > closePosition` | `Rclose < stopLoss` |
| FR | Future / Future | 同上 | 同上 | 同上 |

```text
Dopen  = 2 × (B.bid − A.ask) / (B.bid + A.ask)
Dclose = 2 × (B.ask − A.bid) / (B.ask + A.bid)
Ropen  = A.ask / B.bid
Rclose = A.bid / B.ask
```

- 正常閾值判斷是嚴格 `>` / `<`，等於閾值不觸發。後面的 `isSamePoint` 有 epsilon，但不能把前面的嚴格比較變成 `>=` / `<=`。
- 普通價差存儲爲比例，例如 `0.01` 表示 1%；它使用兩價格均值作分母，不是簡單 `(B−A)/A`。
- SR/FR 後端直接比較原始 A/B 比值；`rateMultiply`、`regressionValue` 的顯示/輸入換算見[卡片語義](2026-09-14-astro-feature-semantics.md)。不能直接拿界面的迴歸百分數與原始比值比較。
- SR/FR 的 `stopLoss` 只有通過 `Number.isFinite` 才參與判斷；SF/FF/FS 使用 `stopLoss === 0 || stopLoss` 的啓用判斷，因此數值 **0 也是有效止損閾值**。它是平倉價差/比值閾值，不是按賬戶淨利潤或本輪虧損金額止損。
- 若有倉位階梯，上表中的開/平閾值是當次選出的有效閾值，未必等於卡片基礎值。

FR 證據：`calculateFR @1377–1440` 計算開平比值，`@9220–9280` 計算三個觸發布爾值；SR 對應 `calculateSR @9344–9404`。

普通信號定位：FF `calculateFF @9308–9326`，SF `calculateSF @9726–9744`，FS `calculateFS @9121–9139`。普通止損啓用及比較定位：FF `@9414–9435`，SF `@9914–9939`，FS `@9227–9248`。

## 3. 正常開倉還必須滿足什麼

價格條件成立只是第一步。正常路徑還要通過這些檢查：

1. 賬戶與兩腿盤口初始化完成；`areBooksFresh` 通過，涉及的交易通道可用。FR 還拒絕相同交易所、相同標的的單幣組合。
2. 已到 `startTime`，並且卡片 `status=true`。
3. `TradeData[id]` 沒有待處理訂單，`LAST_TRADE[id].stopTrade` 未置位。
4. `pointCacheTime()` 通過；沒有 `disableOpen`，並通過開倉方向的 `isSamePoint`。
5. 兩交易所限頻器允許下單；涉及 Lighter 標準賬戶時還有共享限頻器。
6. `vipBuy/checkHoldLimit` 的准入通過，未觸及 MMR 禁開或爆倉距離禁開閾值。
7. 根據盤口及單筆規則算出的數量通過各腿資金、持倉上限檢查。較大計劃量不行時，部分路徑會退回最小塊再檢查；最小塊仍不可行則不下單。

正常平倉共用前面的賬戶、盤口、啓用/開始時間、pending、模式等待、限頻檢查，使用 `disableClose` 和平倉方向的 `isSamePoint`；資金/數量檢查以待平持倉是否足夠爲主，不要求重新通過擴倉的資金與 MMR 禁開條件。

SF/FF/FS 還檢查有效閾值間距：`openPosition−closePosition <= 0.002001` 且未開啓 `IGNORE_CONDITION_DIFF_CONFLICT` 時走錯誤/退出分支。兩閾值都 `>=9.9` 或都 `<=−9.9` 的強制哨兵區間不受該間距檢查。這裏的 `0.002001` 是比例，即約 0.2001 個百分點。定位：FF `@10505–10813`、SF `@11022–11348`、FS `@10176` 起。

FR 定位：`calculateFR @700–1032` 爲賬戶/盤口/通道檢查，`@6267–6320` 爲開始時間和啓用檢查，`@6338–7628` 爲訂單恢復，`@9204–9574` 爲停單、信號、等待、禁開禁清和限頻，`@10512–10588` 爲開倉額外准入。`tradeChecker @24–426` 檢查開倉資金和上限，`@427–582` 檢查平倉可用倉位。

## 4. 狀態機與實際優先順序

```mermaid
stateDiagram-v2
    [*] --> 等待條件
    等待條件 --> 等待條件: 無信號或門禁未通過
    等待條件 --> 開倉提交: 開倉條件與全部檢查通過
    等待條件 --> 平倉提交: 平倉條件與全部檢查通過
    等待條件 --> 風險減倉: 風控強減或止損分支通過
    開倉提交 --> 等待訂單
    平倉提交 --> 等待訂單
    風險減倉 --> 等待訂單
    等待訂單 --> 等待條件: 待處理訂單已清除
    等待訂單 --> 訂單恢復: 超時且仍有未決訂單
    訂單恢復 --> 等待訂單: 允許重發
    訂單恢復 --> 異常停單: 兩腿未決或達到次數上限
    異常停單 --> 等待條件: 顯式恢復等分支清除停單狀態
```

圖中“等待條件”可以是空倉，也可以是已經持倉或只平掉一部分。**一批平倉成交後，仍需要下一次計算時滿足平倉條件，才繼續普通平倉；信號消失就停在當前持倉。** 開倉同理，未滿倉不代表必須繼續加倉。

這些狀態實際上由以下變量組合表達：

| 變量 | 含義 |
|---|---|
| `coinObj.status` / `startTime` | 普通策略是否啓用、是否到開始時間 |
| `disableOpen` / `disableClose` | 對應正常方向的禁止標誌，不代表所有風險動作都停止 |
| `pointCache[id].ts/pointsIn/pointsOut` | 機會時間緩存及當前開平信號樣本 |
| `TradeData[id]` | 尚待處理的訂單；非空時阻止普通新訂單 |
| `LAST_TRADE[id].ts/lastCalc/stopTrade` | 最近提交時間、計算節流時間、異常停單標誌 |
| `TRADE_POSITION` 中的 `aExPosition/bExPosition` | 卡片記錄的兩腿持倉，用於限額、減倉與再平衡；不是單獨的開/平階段枚舉 |
| `singleLeg` | 異常訂單流程留下的標記，不能僅憑名字認定已知哪條實際腿有倉 |
| `shouldReBalance/reBalanceMode` | 顯式一次再平衡請求及補少/減多方向 |

FR/SR 的實際分支優先級如下，不能把所有狀態開關簡單合併成一個總開關：

| 順序 | 分支 | 行爲 |
|---:|---|---|
| 1 | 基礎數據/計算節流 | 初始化、盤口時效、通道不滿足則返回；FR 同卡計算間隔不足 20ms 會跳過 |
| 2 | 計算賬戶風險 | 求出是否需要 MMR/爆倉距離強制減倉 |
| 3 | `shouldReBalance` | 優先消費顯式再平衡標誌，執行後返回；位於正常啓用、開始時間、pending 門禁之前 |
| 4 | 開始時間、`status` | 普通路徑未到時間/停用就返回；賬戶風險強減可繞過這兩項 |
| 5 | 已發訂單等待/恢復 | 有待處理訂單先處理，不直接進入新一輪開平；強減下有專門恢復例外 |
| 6 | 階梯與數量參數 | 當次計算有效閾值、持倉額度、最小/最大塊 |
| 7 | 賬戶風險強減 | 調用 `closeTrade`；實際產生減倉調用後禁開，本輪返回 |
| 8 | `stopTrade` | 非強減正常路徑停止 |
| 9 | 信號、機會等待、禁開禁清、限頻 | 三種信號均無則返回；止損繞過機會等待，但仍經過這裏的交易所限頻 |
| 10 | 止損 | 先設置 `disableOpen=true`，再調用 `closeTrade`，本輪返回；不受 `disableClose` 阻止 |
| 11 | 開平衝突 | 兩個正常方向及各自許可同時成立則報錯/退出，不在同次計算裏一開一平 |
| 12 | 正常開倉 / 正常平倉 | 檢查相應資金、數量條件，調用兩腿交易函數，記錄本輪提交時間 |

FR 定位：強減條件 `@3562–4309`；再平衡 `@4323–6266`；風險強減 `@8529–9203`；止損優先 `@9575–10261`；衝突 `@10262–10511`；正常提交 `@10512–11399`。

## 5. 三種模式如何影響開倉和平倉

普通開倉、普通平倉使用同一個 `pointCacheTime` 機會緩存：

| 模式 | SF / FF | FS / SR / FR | 機會緩存超時 |
|---|---:|---:|---|
| 標準 | 111ms | 111ms | 60s |
| 搶單 `boostMode` | 直接通過 | 直接通過 | 不經過此等待 |
| 慢速 `slowMode` | 288ms | 222ms | SF/FF 爲 20s，其餘 60s |

超時後首次機會更新緩存時間並返回；不足等待時間也返回。通過時把緩存時間寫成 `now−delay`，因此下一次機會可以立即通過。**這不是每筆訂單的固定間隔，也不要求信號在整段等待期間連續成立。** `isSamePoint` 的本版本緩存容量爲 1，也不能解釋成多點確認。

模式同時影響 `areBooksFresh` 的動態時效容許值：標準 ×1、搶單 ×1.5、慢速 ×0.6。基準還取決於兩腿行情頻率和交易所特例，不是固定 2 秒 TTL。

強制減倉不走普通機會等待；止損在信號選擇處跳過等待。SF 還有 `abForceOpen/abForceClose` 特例，不能把這兩個標誌推廣到全部策略。

## 6. 數量與階梯也是開平倉條件的一部分

正常定量使用交易方向的一檔價格和數量：開倉 A.ask/B.bid，平倉 A.bid/B.ask。`properCount` 會做最小塊、最大塊和步長取整；盤口數量小於最小塊時可以提升至最小塊，因此不保證單量始終小於一檔深度。

`minNotional/maxNotional` 約束單筆計劃，`maxTradeUSDT` 約束總持倉，二者不能混用。FR/SR 分別維護 `ra/rbMinQty`、`MaxQty`、`MaxHoldCoins`；正常開倉還使用兩腿已有開倉成本金額之差調整本批數量，不是固定兩腿同數量。

FR/SR 階梯主要行爲：

- 開倉階梯隨比值下降選擇更深一檔，更新有效開倉閾值及 `maxTradeUSDT`。已有持倉金額加預留塊已經達到該檔上限時，將當次開倉閾值置零，從而不再滿足普通開倉條件。
- 平倉階梯按當前持倉金額與各檔保留額度選擇有效平倉閾值，並向 `closeTrade` 傳入需減金額；不是統一把目標改成零。
- FR 階梯所用持倉金額是 `(A數量×A開倉均價 + B數量×B開倉均價)/2`；預留塊爲 `max(raMinQty×raOldPrice, rbMinQty×rbOldPrice)`（無有效值時回退 `minNotional`）再加 3。
- FR `refreshRateQtyConfig` 優先使用已有開倉均價計算數量參數，無均價時使用當前價格；`refreshSideQty` 的持倉上限爲 `(maxTradeUSDT−0.618)/參考價格`，最小/最大塊在首次或參考價格變化超過 10% 時重算。

FR 定位：階梯 `calculateFR @7700–8380`；數量刷新 `refreshRateQtyConfig @0–148`、`refreshSideQty @74–250`；開倉金額差調整 `openTrade @444–675`。

FR `closeTrade` 還有尾倉處理：兩腿都有正倉位且任一腿不足本次計劃塊時，直接按剩餘量清理；一般分支也會在預計餘量很小時擴大爲全平。因此普通平倉不是機械地每次減固定數量。這個尾倉分支仍是進入 `closeTrade` 後才發生，並不構成無條件後臺掃倉。定位：`closeTrade @240–979`、`@1889–2053`。

另有 `usdcNoTrade` 特例：FR/SR 可以把匹配的 Binance `USDCUSDT` 腿作爲不實際交易的腿，使用佔位行情/放行對應檢查。因此“兩腿交易函數被調用”也不能直接等同於“兩筆真實交易所訂單已成交”。FR 定位：`isNoTrade @0–67`、`tradeChecker @0–23`。

## 7. 風險減倉、止損、顯式再平衡的區別

| 類型 | 觸發依據 | 對開倉的影響 | 與正常平倉的區別 |
|---|---|---|---|
| MMR 禁開 | 開啓閾值且 MMR 超過 `MMR_FORBID_OPEN/100` | 本次不開倉 | 不是平倉指令 |
| 爆倉距離禁開 | 距離低於 `LIQ_FORBID_OPEN/100` | 本次不開倉 | 不是平倉指令；存在交易所特例 |
| 賬戶風險強減 | MMR 超過 `MMR_FORCE_REDUCE/100` 或距離低於 `LIQ_FORCE_REDUCE/100` | FR 在產生減倉調用後禁開 | 可繞過 `status/startTime`、禁清、普通信號和機會等待；仍受前置數據及訂單處理分支約束 |
| 策略止損 | 上表的實時平倉指標越過有效 `stopLoss` | FR/SR 先設 `disableOpen=true` | 優先於正常開平，繞過禁清和機會等待；不繞過正常啓用/開始時間及 pending 門禁 |
| FR/SR 再平衡 | `shouldReBalance=true` | 不等於普通開倉/平倉信號 | `reBalanceMode=reduce` 減價值較大腿；其他值走 `fill` 補價值較小腿，執行一次後清標誌 |

FR/SR 再平衡按兩腿數量乘開倉均價比較金額，單次修復金額受 `maxNotional` 限制；分支會清理 `TradeData` 並可重置 `singleLeg/stopTrade`。這是顯式命令路徑，不能解釋爲“每次報價都按目標倉位自動補平”。FR 證據：`calculateFR @4554–4827`、`@4827–4989`、`@5142–6255`。

## 8. 訂單等待、超時恢復與異常停單

以 FR/FF 的普通路徑爲例：

| 條件 | 狀態轉換 / 動作 |
|---|---|
| 新一批下單 | 交易模塊生成 reqId，登記全局訂單索引及卡片 `TradeData[id]` 描述符，進入等待訂單 |
| `TradeData[id].size === 0` | 重置 `reOrderTimes=0`，允許繼續當次策略判斷；這不是把持倉清零 |
| 非空且距最近提交不超過 8 秒 | 返回等待，不開新的一批普通訂單 |
| 超過 8 秒且仍有至少兩個訂單描述符 | 設 `singleLeg=1`、`stopTrade=true`，停止自動正常交易 |
| 超過 8 秒且只剩一個描述符、`times` 未達上限 | 更新 `LAST_TRADE[id].ts`，調用原描述符的 `reOrderCallback` |
| 單個描述符達到次數上限 | 標記 `singleLeg/stopTrade`，停單並報警 |
| 成交/查單處理清除待處理描述符 | 後續計算可離開等待；已經置位的異常停單標誌還有自己的恢復條件，不能只看 Map 是否爲空 |

普通上限爲 `times=2`，FR/FF 風險強減對應上限爲 12。Binance Future 的初始 `times` 爲 `reOrderTimes+1`，回調先加重發計數再創建訂單，所以普通上限表示包含原始單共兩次，而不是原始單之外再重試兩次。FF 另讀 `retry100times` 覆蓋爲 100，但本次未確認該標誌的實際寫入來源，不能作爲普通恢復規則。

共享 `_order-check` 每 333ms 檢查隊列；普通訂單需已等待至少 4800ms 纔開始處理，Gate CrossEx 使用單獨的 `delayMs` / 專用默認值。這個查單過程與策略函數中“超過 8 秒後重發”的判斷是兩件事；333ms 不是正常開平倉掃描週期，也不保證每張訂單在第 4800ms 準時完成查詢。

FR 定位：`calculateFR @6320–6330` 爲次數上限，`@6338–7628` 爲 pending 分支，`@6569–6639` 爲 8 秒及描述符數量判定，`@6972–7212` 爲次數檢查與回調，`@7629–7641` 爲計數重置。共享 `_order-check::startOrderCheck @17–36` 爲 333ms；其隊列處理回調 `@92–175` 區分普通 4800ms 和 Gate CrossEx 延時。

## 9. 類型專屬的狀態與例外

### SF：AB 分腿順序

`abFirst=a/b` 啓用先 A 或先 B 的分腿流程；`abFirstShouldTradeLeft` 表示下一次操作左腿還是右腿，初始化分別爲 true/false。第一腿操作記錄 `lastTradeCountForAbFirst`，並將 `abOpenMode` 設爲 true（開倉）或 false（平倉），然後翻轉左右標誌。

當左右標誌已經離開 `abFirst` 對應的初始腿時：

- `abOpenMode === true` 生成 `abForceOpen`；`=== false` 生成 `abForceClose`。
- 該分支強制對應方向的信號及許可爲真，另一方向置假，繞過該次普通價差與禁開/禁清判定；`pointCacheTime` 直接通過。
- 完成第二腿的交易函數調用後清掉 `abOpenMode`，翻轉左右標誌回到首腿。仍有前置賬戶、盤口、pending 和實際交易檢查，不能理解成無條件成交。
- 這段 AB 補齊邏輯執行時會跳過普通 `stopLoss` 分支；更早的賬戶風險強減是另一個分支。

這是兩腿順序完成狀態，**不是整倉加滿/清零的階段鎖存**。定位：`calculateSF @6940–7253`、`@9746–9786`、`@9894–9910`；`buySpotSellFuture` 的 AB 分支約 `@330–555`；`pointCacheTime @13–26`。

### SF：滿倉禁開

`fullToDisableOpen` 在本包五個策略中，已定位的執行檢查位於 SF 的現貨/合約開倉 checker：持倉額度檢查不能通過且該選項開啓時，將 `disableOpen=true` 併發出設置/告警事件。它會使後續價格再次滿足開倉條件時仍不能普通加倉，但不等於設置 `status=false`，也不等於所有策略都有“完成一輪自動停用”。

定位：`strategy-SF::spotBuyChecker @348–491`、`futureSellChecker @359–502`；FR/FF/FS/SR 的策略計算文件未出現該字段的執行讀取。字段在配置中存在，不能據此推導每種類型都實現了相同行爲。

### FF：移倉模式

`transferShortAtoB=true` 時，開倉路徑的 A 買入實際用於平 A 空倉，B 賣出用於開 B 空倉；`transferLongBtoA=true` 時，A 買入用於開 A 多倉，B 賣出用於平 B 多倉。這兩種模式仍借用開倉信號，但不是普通的雙腿擴倉。

任一標誌啓用就置 `isTransferMode`，`closeTrade` 入口直接返回 0。因此不能把普通 FF 的平倉/止損表解釋成移倉模式一定會執行同樣的反向雙腿訂單。定位：`calculateFF @610–652`；`openTrade @266–328` 把兩個移倉標誌傳入對應腿的減倉參數；`closeTrade @12–19`。

## 10. 源碼定位與複覈入口

源文件均在上文輸入目錄下：

| 文件 / 函數 | 負責內容 |
|---|---|
| `strategy-queue.jsc::enqueueStrategyEvent/processQueue` | 按幣種、來源交易所、現貨/合約合併事件，調度策略計算 |
| `strategy.jsc::startStrategy/calculate` | 安裝計算回調，按類型分發五種策略；啓動後最初 1200ms 不交易 |
| `strategy-SF/FF/FS.jsc::calculate*/openTrade/closeTrade` | 普通價差策略 |
| `strategy-SR/FR.jsc::calculate*/openTrade/closeTrade` | 比值策略、階梯、再平衡與訂單恢復 |
| `strategy-utils.jsc::getOrderBookPrice/properCount/areBooksFresh` | 方向盤口、定量與新鮮度 |
| `utils/is-same-point.jsc::isSamePoint` | 單點條件確認與 epsilon |
| `trade/_order-check.jsc::startOrderCheck/checkOrderStatus` | 333ms 查單調度；不是正常開平倉固定掃描 |
| `trade/trade-data.jsc` | 卡片的待處理訂單 Map |

複覈方法複用[靜態讀取工具](2026-09-17-astro-comparison/dump.py)及其相鄰 `load.cjs`。注意 `dump.py` 會額外打印 `BOILERPLATE`，現有 `readable.py` 直接消費完整輸出時會誤用這些對象索引覆蓋少數函數常量註釋；本次先從展示輸入中去除 `BOILERPLATE` 段，再覈對指令和函數常量池。原始字節碼與反彙編指令不受此展示問題影響。

後續補充的[逐模式、交易所與幣對僞代碼](2026-09-19-astro-pseudocode/README.md)已展開交易所分支，並確認 SF/FF/FS 也有顯式再平衡（按數量差），SF 另有下單前再平衡；上文對 FR/SR 的詳細描述不代表只有它們支持再平衡。完整前後端配置生命週期和真實賬戶恢復仍未驗證。界面“一鍵開/清”通過改寫閾值與配置觸發策略，其配置語義已有[前端專項說明](2026-09-14-astro-feature-semantics.md)，不能據按鈕名稱推導另一套直接下單狀態機。
