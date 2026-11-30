# 行情觸發、訂單確認與恢復狀態機（v1.9.16）

返回[總入口](README.md)。正常交易仍是“本次行情滿足條件 → 提交本批 → 等訂單處理 → 下次行情重新判斷”，沒有發現整輪加滿或清零的正常階段鎖存。SS 的 AB 第二腿、FR 自定義比例單腿、顯式再平衡、賬戶風險強減、止損和未知訂單回調屬於獨立分支。

本文記錄 Astro 發佈包；不是本倉庫的[策略消費與執行合同](../../strategy-consumption.md)。以下狀態名稱用於解釋分散變量，不是 Astro 原生 enum。`@N` 爲函數內字節碼偏移；證據方法見[複覈說明](evidence.md)。

## 1. 從行情到六類計算函數

```text
行情事件 {coin,fromEx,isSpot}
  -> strategy-queue：相同 coin|fromEx|S/F 合併，只保留最新事件
  -> 每次調度最多消費32個不同key
  -> strategy.calculate：查該幣相關卡片、按type分發六個calculate*
  -> 卡片讀取方向盤口、賬戶、持倉與當次配置
  -> 判斷該批是否交易
```

`startStrategy @57–80` 安裝隊列計算回調與延遲計算器；`calculate @27–49` 在啓動後最初1200ms返回，SS 分發位於 `@459–523`。隊列合併和32項上限已直接調用發佈包模塊驗證。事件合併不等於把所有盤口 Tick 都執行一次，也不是固定週期正常下單。

模塊還存在運行超過24小時且超過5分鐘未交易時退出的維護分支（`strategy.calculate @50–170`）；這不是持倉已歸零的判斷。每張卡有自己的 `LAST_TRADE[id].lastCalc` 計算節流，FR 同卡不足20ms會跳過；兩腿賬戶、市場可執行性、盤口新鮮度與交易通道的前置檢查失敗時直接返回。

六類入口均調用 `isLighterPairPaused`，命中相應 Lighter 暫停狀態便返回；SF/FF/FS/SS/SR/FR 的調用定位分別爲 `@390/@372/@348/@369/@373/@454`。不能僅憑模式信號滿足就斷言一定到達 place。

## 2. 一批交易所需的狀態

| 狀態 | 作用 | 不能等同於 |
|---|---|---|
| `status/startTime` | 普通路徑啓用與開始時間 | 全部風險分支的總開關 |
| `disableOpen/disableClose` | 禁止對應正常方向 | 停止所有訂單恢復或止損 |
| `pointCache.ts/pointsIn/pointsOut` | 機會等待與開平條件樣本 | 整輪持倉目標 |
| `TradeData[id]` | 卡片尚待處理的訂單描述符 Map | 權威成交賬本 |
| `confirmationPendingUntil` | 單個描述符的確認保護截止時間 | 所有訂單統一確認時限 |
| `LAST_TRADE.ts/stopTrade` | 最近提交時間與異常停單 | 持倉清零狀態 |
| `TRADE_POSITION.aExPosition/bExPosition` | 卡片持倉記錄 | 必然等於現貨錢包原始餘額 |
| `singleLeg` | 異常訂單流程留下的標記 | 已確認具體哪腿成交 |
| `shouldReBalance/reBalanceMode` | 一次性的補少/減多請求 | 每個報價都自動追逐全局目標 |
| `abOpenMode/abFirstShouldTradeLeft` | SF/SS 本批第二腿的方向與順序 | 整倉開平階段 |

```mermaid
stateDiagram-v2
    [*] --> 等待行情
    等待行情 --> 判斷本批: 數據與前置條件可用
    判斷本批 --> 等待行情: 信號消失或檢查不通過
    判斷本批 --> 提交本批: 本次開平條件通過
    提交本批 --> 等待訂單
    等待訂單 --> 等待行情: 待處理描述符已清除
    等待訂單 --> 恢復原流程: 超時且有剩餘描述符
    恢復原流程 --> 等待訂單: 允許執行reOrderCallback
    恢復原流程 --> 異常停單: 多個描述符未決或次數耗盡
    異常停單 --> 等待行情: 顯式恢復等分支重置
```

“等待行情”既可以是空倉，也可以是部分開倉或部分平倉。本批成交後普通信號消失，就停在當前持倉；總額度未用完、持倉尚未清零均不能獨立觸發下一批。

## 3. 實際判斷順序

以下以 FR 的 `calculateFR` 爲定位，其他類型的數量與例外見[六種模式](modes.md)。

| 順序 | 分支 | 實際含義 |
|---:|---|---|
| 1 | 初始化、節流、Lighter暫停、賬戶與方向盤口 | 不滿足則返回；風險動作也依賴前置數據 |
| 2 | 計算 MMR/爆倉距離風險 | 決定是否進入賬戶風險強減；SS 強減標誌固定false |
| 3 | 確認保護 | 五個舊類型調用 `hasPendingTradeConfirmation`，命中即返回，連顯式再平衡也暫緩；SS沒有該調用 |
| 4 | 顯式再平衡 | 消費 `shouldReBalance`，按 fill/reduce 提交一次，清理有關狀態後返回 |
| 5 | `startTime/status` | 普通路徑檢查；賬戶風險強減有繞過分支 |
| 6 | 等待訂單及恢復 | Map非空先處理，不能直接進入新一批 |
| 7 | 數量與階梯 | 刷新塊、最大持倉量和本次開平閾值 |
| 8 | 賬戶風險強減 | 先於 `stopTrade` 與普通信號，實際產生減倉後禁開並返回 |
| 9 | `stopTrade` | 普通路徑異常停單即返回 |
| 10 | 信號、機會等待、方向禁止與限頻 | 止損繞過機會等待；普通開平共用模式規則 |
| 11 | 止損 | 優先禁開並調用 close，繞過 `disableClose`，本輪返回 |
| 12 | 正常開平衝突/正常提交 | 雙向信號及許可同時成立時走錯誤分支；否則按當前方向和數量調用交易模塊 |

FR 證據：確認保護 `@4631–4674`；顯式再平衡 `@4675–6769`；開始時間/狀態 `@6770–6822`；pending `@6835–8129`；階梯 `@8297–8881`；強減至 `@9823`；停單 `@9824–9841`；信號 `@9842–9902`；機會等待 `@9924–9953`；禁開禁清和限頻 `@9961–10195`；止損從 `@10196` 開始。強減與止損也必須服從該類型 `closeTrade` 的實際行爲，例如 FF 移倉模式的 close 直接返回。

## 4. 標準、搶單與慢速

| 模式 | SF / FF / SS 等待 | FS / SR / FR 等待 | 機會緩存超時 |
|---|---:|---:|---|
| 標準 | 111ms | 111ms | 60s |
| 搶單 `boostMode` | 直接通過 | 直接通過 | 不經過等待 |
| 慢速 `slowMode` | 288ms | 222ms | 前三類20s，後三類60s |

`pointCacheTime` 先判斷緩存是否超時，超時就將 `ts=now` 並返回false；未超時但尚不足等待也返回false；通過後設置 `ts=now-delay`。因此111/288/222ms不是每筆訂單間隔，也不要求信號在整段等待中持續成立。搶單先於慢速判斷；SF/SS 的 AB 強制第二腿同樣直接通過。SS `pointCacheTime @0–171` 明確包含這些規則。

正常開倉和平倉複用這個等待函數，但盤口方向各自獨立：開倉 A.ask/B.bid，平倉 A.bid/B.ask。`isSamePoint` 的本版緩存容量仍爲1，其 epsilon 不把最外層嚴格閾值比較改爲含等號比較。

## 5. 盤口新鮮度不是固定2秒

`strategy-utils.areBooksFresh` 使用盤口 `ts`、`Date.now()+AVG_TIME_DIFF`、兩邊最多100個時間樣本的平均間隔；任一時間戳超前校正時間超過2000ms就拒絕。缺少可用樣本時默認最大年齡950ms、兩腿偏差300ms；若涉及 HL/OKX DEX 且任一平均間隔尚不可用，改用7600/2400ms。

兩邊平均間隔均爲正時，令 `m=max(avgIntervalA,avgIntervalB)`：

| 平均間隔 | 最大年齡 / 最大兩腿偏差，尚未乘模式係數 |
|---|---|
| `m <= 400ms` | `max(950,3.8m)` / `max(300,2.2m)`；HL/OKX DEX 覆蓋爲2850/900ms |
| `400 < m <= 800ms` | 1425/450ms；HL/OKX DEX爲2850/900ms |
| `800 < m <= 2000ms` | 7600/2400ms |
| `m > 2000ms` | 19000/6000ms |

然後搶單乘1.5，慢速乘0.6；年齡/偏差**超過**上限才拒絕，等於上限可通過。常量初始化在共享模塊 wrapper `@2303–2381`，算法在 `areBooksFresh @478–785`，年齡與偏差判定在 `@785–1276`。默認950ms邊界、未來時間與模式倍率已離線驗證；本倉庫仍按自身已確認的到達時間 TTL 合同執行。

## 6. pending、查單與補單是不同層次

```text
TradeData[id]爲空：reOrderTimes=0，繼續本次策略判斷
非空：
    stopTrade已置位：普通路徑返回；強減有一次性恢復例外
    最近提交未超過timeout：等待
    超過timeout且描述符數>=2：singleLeg=1、stopTrade=true
    只剩1個：
        times達到上限：singleLeg=1、stopTrade=true
        否則更新時間，並調用該描述符reOrderCallback
```

FR 的常規 `timeout=8000ms`，判定爲嚴格大於；FF同樣8秒。SF/FS/SR/SS 在涉及 OKX DEX 時改爲38000ms，否則8秒。FR pending證據爲 `@7094–7713`；四個38秒常量分別在 `calculateSF @6023`、`calculateFS @5871`、`calculateSR @6745`、`calculateSS @5323`。

普通次數上限爲2；FR等合約風險強減路徑取12，SS雖保留該分支外形，其強減標誌固定false。SF/FF/FS/SS還讀取 `retry100times`，使對應上限變爲100；本報告未確認該標誌的運行寫入來源，不把它視爲普通默認。訂單描述符通常以 `times=reOrderTimes+1` 登記，因此“上限2”包括原始調用。`reOrderCallback` 如何形成新請求取決於 venue，不能概括成永遠查詢原ID；多個模塊確實會重新生成訂單身份。

FR 在 `stopTrade && forceReduce && !recoverSingelLegTimes` 時將該次數標誌設1、清 `singleLeg/stopTrade/TradeData`，本輪返回（`@6880–7062`）。這屬於 Astro 的風險恢復例外，不是本倉庫原單身份保留合同。

共享 `trade/_order-check.startOrderCheck @17–36` 安排333ms查單循環；普通隊列項達到4800ms後才進入查詢，Gate CrossEx用 `order.delayMs || 600ms`（模塊常量初始化 `@545`，消費回調 `@92–130`），非CrossEx才固定4800ms。隊列調用、查詢響應、策略8秒後回調互不等價：333ms不是正常交易定時器，4800ms不是成交保證，8秒也不是所有 venue 的統一恢復期限。

## 7. 本版確認保護與事實邊界

`trade/confirmation-state.hasPendingTradeConfirmation` 遍歷卡片描述符，任一 `confirmationPendingUntil` 爲有限數且嚴格大於 `now` 就返回true；到達截止時刻即不再阻塞。此 helper 的邊界已直接調用發佈包驗證。五個舊類型把它放在顯式再平衡之前；SS計算文件沒有導入或調用它。實際寫入及 venue 專用確認流程見[核心 CEX](venues-core-cex.md)與[特殊產品](venues-dex-stock.md)。

本次全部src反彙編中，該截止字段的實際寫入集中在 Bitget CFD：`markPending @0–27` 設 `times=Number.MAX_SAFE_INTEGER`、空重發回調和截止時間；`bitgetCfdFutureTrade @403–426` 傳入 `createdAt+45000ms`，隨後將排隊描述符登記到卡片Map。提交前還有獨立5000ms過期窗口。`submitOrder` 在輪詢時檢查截止並按1100ms等待；`setRetry @65–93` 刪除該字段並恢復次數/重發回調。45秒不是所有訂單的統一超時，也不證明提交成功或成交。

`utils/pending-orders` 的複合鍵爲 `pairId|type|coin`，不含交易所；相同複合鍵的第二個登記會替換第一個。離線檢查同時確認：移除舊reqId不會刪掉替代項。這隻證明該輔助索引行爲，不等於全局 `TradeData.orders` 也使用相同鍵，更不能從中直接推導真實成交丟失。

`monitor/terminal-order-utils.shouldRetainZeroFillTerminal` 對可轉換成有限數且 `<=0` 的成交量返回true；未決零成交終態的保留還需調用者的訂單狀態及生命週期條件。請求 ACK、訂單終態、成交增量和倉位快照各有角色；靜態模塊不能證明跨所有交易所恰好一次確認或斷線後無損恢復。相關 venue 的請求字段與成功判定逐一列在三個交易所章節中。

## 8. 滿倉禁開與停止的版本差異

新版不能沿用“只有SF讀取 `fullToDisableOpen`”的舊結論。已覈對的有效讀取如下：

| 類型 | checker 與字節碼位置 |
|---|---|
| SF | `spotBuyChecker @351–491`、`futureSellChecker @362–502` |
| FF | `futureTradeChecker @449–589` |
| FS | `futureBuyChecker @362–502` |
| SS | A側 `spotBuyChecker @351–491`；B側簡短容量checker沒有這個寫入 |
| SR / FR | 策略模塊未見該字段執行讀取 |

這些分支在容量檢查失敗且選項開啓時寫 `disableOpen=true`，併發出設置/提醒；不是成功平倉後寫 `status=false`，也不是六類統一的“一輪結束自動停用”。顯式停用、禁開、禁清、異常停單與滿倉禁開必須分別理解。

所有恢復、風險強減和終態處理結論均來自靜態發佈包；沒有運行完整策略、連接交易所、模擬私有流競態或執行真實訂單。不能將本報告的參考恢復流程視爲已授權移植。
