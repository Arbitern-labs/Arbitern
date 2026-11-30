# 持久化、倉位賬務與收益結算

本章描述樣本行爲，不能把它自動視爲 arbitern 應採用的賬本合同。證據路徑均相對 `astro-core/src/`；`@` 爲函數內字節碼偏移。數據庫只是 Astro 自己的卡片交易賬，不等於交易所完整賬戶倉位。

## 1. 數據庫與文件的分工

| 存儲 | 內容與寫入點 | 恢復/刪除語義 |
|---|---|---|
| `astro-core/data.db` | `coinPair`、`order`、`profit`、`schema_version` | 服務啓動初始化、執行遷移；訂單確認及收益統計使用 |
| `astro-core/cache/<pairId>.json` | 兩腿記賬數量、四個均價、兩腿累計開倉量、顯示已實現利潤；附上原內存 `positionRate` 和 `singleLeg` | `calculateAvgPosition` 同步寫 JSON；啓動只恢復仍存在的卡片，詳見運行時章 |
| `astro-core/cache/pos.cache` | 整點資金費計算用的卡片倉位快照及時間 | 啓動僅恢復不足 60 秒的快照；逐卡處理後更新，整輪結束刪除 |
| 配置 JSON | 卡片定義、憑據及全局設置 | 不在上述交易表中完整保存；見配置章、管理端章 |
| pending 恢復信息 | 原 client ID、未決訂單及累計確認狀態 | 見 [訂單狀態機](state-machine.md)，不能拿利潤表替代 pending |

`database/core.DatabaseManager@10..114`：默認 `maxConnections=10`、`busyTimeout=30000`，WAL、外鍵、統計和查詢日誌默認啓用（顯式 `false` 關閉）。隨後展開調用方 options 覆蓋默認值。這裏的 `maxConnections` 字段不能解釋爲已建立十條 SQLite 連接：實現保留單個 `db` 與共享初始化 Promise。初始化中的調用等待同一個 Promise；已初始化直接複用，重建先關閉舊連接。

`_configureDatabase`：按選項設置 `journal_mode=WAL`、`foreign_keys=ON`、`busy_timeout`，以及 `synchronous=NORMAL`、`cache_size=10000`、`temp_store=MEMORY`、`mmap_size=268435456`。目標 schema 版本爲 **10**；初始化校驗 `schema_version/coinPair/order`，不能把它誤讀成逐列完整驗證。

完整可執行結構放在 [逐次遷移 SQL](database-migrations.sql) 和 [最終 schema](database-schema.sql)。它們由樣本 SQL 字面量解碼並在空 SQLite 中執行得到，未包含任何賬戶數據。版本順序：1 基礎三表；2 profit；3 三個 grid 字段；4 刪 buyIndex；5 order.fee；6 profit.remark；7 aMaxPos/bMaxPos；8 刪剩餘 grid 字段；9 三個複合/時間索引；10 profit.startTs。不能按 v3 的歷史字段重新實現已刪除的網格功能。

## 2. 枚舉和數量含義

- `coinPair.type`：0 SF、1 FF、2 SR、3 FR、4 FS、5 SS。
- `order.isOpen`：**0 開、1 平**；`type`：0 現貨、1 合約；`abEx`：0 A、1 B；`status`：0 未確認成交、1 已確認成交、2 異常。已確認的部分成交也可能被累計寫入，不能由名字推斷 status=1 必定是交易所原訂單的完整成交。
- `coinSize` 是歸一化幣數量，`fee` 以 USDT 計；各 Adapter 的張數/映射數量先轉換再進入賬務，見交易所章節。
- `aExPosition/bExPosition` 是非負的卡片記賬數量；方向由腿和開平語義承擔，不是帶正負號的賬戶淨倉。
- `profit.type` 除策略類型外，代碼使用 102（SF/SR 資金費）、103（其他組合資金費）、104（FS 資金費）、200（手工利潤）。遷移 SQL 註釋裏的 100/101 是舊說明，不能覆蓋 `calc-funding-fee.doCalcFundingFee@2351..2408` 的實際寫入值。

## 3. SQL 串行隊列與訂單確認

`database/api.processSQLQueue` / `enqueueSQLOperation` 以 FIFO 數組和 `isProcessingSQLQueue` 串行執行操作，每項單獨 resolve/reject，失敗繼續處理後續項。**排隊不等於事務**；結算中的多個入隊調用不能推定具有跨調用原子性。API 的 `transaction` 纔是顯式事務入口。

| API | 實際數據庫效果 |
|---|---|
| `addOrder` | 插入 id/pairId/coin/isOpen/type/abEx/exchange/coinSize/price/status/ts，fee 使用 schema 默認值 |
| `updateOrder` | 按 id 覆蓋 status、price、coinSize、fee |
| `casFillOrder` | 同上，但 `WHERE id=? AND status=0`；返回 `changes>0`，供首次確認防重複 |
| `updateOrderFee` | 名字易誤導：同時累加 `coinSize` 與 `fee` |
| `appendOrderFill` | 數量、手續費累加，價格更新爲 `(舊數量×舊價+增量數量×增量價)/(舊數量+增量數量)`；總量非正時保留舊價 |
| `replaceOrderFee` | 按 id 覆蓋 fee |
| `deleteOrder` | 按 **pairId** 刪除該卡片訂單，而非只刪一個訂單 |

證據：`database/api` 上述函數及其 SQL 閉包（分別可由函數中的 `CreateClosure` 定位）。CAS 僅覆蓋首次確認；後續增量如何去重必須連同 [state-machine.md](state-machine.md) 和私有訂單處理一起實現。

## 4. 倉位增減與移倉特殊記賬

`updateCoinPairPosition(id,open,isA,size)@87..899`：校驗 id、open 必須爲 0/1、size 必須是數字且非 NaN、>0；先經 `applyTransferAccountingOpen` 轉換移倉記賬方向。開倉加 size，平倉減 size；兩腿結果與 0 的比較容差爲 `1e-8`，接近 0 歸零，出現負倉位直接拋錯。若平倉時原兩腿都爲 0，直接返回。

每次記賬開倉更新 `openTs=Date.now()`；兩腿都非零時更新 `positionRate=A/B`。先寫 `global.TRADE_POSITION`，隨後安排均價重算與 SQL 增減，數據庫中的 `positionTs` 使用本次時間。因而內存變動與 SQL 不是同步原子提交。

`applyTransferAccountingOpen@0..56`：只有移倉卡片才改記賬方向；`transferShortAtoB` 的 A 腿、`transferLongBtoA` 的 B 腿把 0/1 翻轉，其他腿不變。移倉卡片跳過普通利潤結算及顯示已實現利潤計算，不能拿普通套利的完整開平週期套用。

在非移倉、發生平倉、至少一腿歸零，且本次爲 B 腿或卡片類型 FS 時，安排 `calculateAndRecordProfit`：通常 **2500ms**；若 buyEx 爲 `okxdex/uniswapv3/pancakeswapv3/jup` 則 **18000ms**。這是一次延時調用，不是保證稍後一定成功的重試循環。

## 5. 均價、展示利潤與緩存

`getThrottledCalculateAvgPosition@31..77` 每個 pairId 保存獨立 lodash throttle，**500ms、leading=false、trailing=true**。調用合併到尾緣，不是每 500ms 對所有卡片輪詢。

`calculateAvgPosition` 的 SQL 規則：四個均價分別按 `pairId + isOpen + status=1 + exchange=該腿交易所 + abEx` 過濾，計算 `SUM(qty×price)/SUM(qty)`，空值歸 0。`aMaxPos/bMaxPos` 是該週期開倉訂單數量總和，**其子查詢沒有 status=1 條件**，不能替換爲歷史最大瞬時倉位。更新 `calcAvgTs`，再讀取卡片。

展示字段 `realizedProfit` 只有兩腿已平數量均 >0 時計算：

```text
(closeAvgA-openAvgA) × closedQtyA
+ (openAvgB-closeAvgB) × closedQtyB
- 2 × sum(已確認平倉訂單 fee)
```

這是一項顯示估計：它把平倉手續費乘 2；不要和下一節最終利潤算法合併。值 ≥10 或 ≤-10 時用 `parseInt` 截斷，小於此範圍時保留一位小數。證據 `calculateAvgPosition@920..1324`。

返回/文件保存數據庫數量及均價；更新全局內存時只覆蓋四個均價、aMaxPos/bMaxPos/realizedProfit，保留原實時數量及其他狀態（`@1503..1642`）。隨後把原內存 positionRate/singleLeg 附到寫文件對象；`writeFileSync` 失敗僅記錄錯誤，均價查詢仍可返回。

## 6. 最終利潤結算與手工重置

`calculateAndRecordProfit(id,force=false)` 有按卡片 `inFlight` 集合，避免同卡片併發結算；finally 釋放。流程爲：

1. 移倉直接跳過。若距內存 openTs 不足 **2500ms**，直接返回；上述四種鏈上 buyEx 改爲 **30000ms**。這個檢查在 force 分支之前，手工 force 也不跳過它。
2. await 均價重算，重讀內存和數據庫卡片；數據庫無卡片返回。
3. A 腿仍有數量時發出殘留通知；之後直接把內存 A/B 記賬數量清 0（`@668..1040`）。這不是發給交易所的平倉單，也不是兩腿賬戶倉位權威歸零。
4. 四個開平均價任一個爲空則不生成利潤；force=true 在此分支清訂單並重置相關數據庫字段後觸發均價更新。
5. 查詢兩腿 **已確認平倉量**，兩腿都無量則跳過；計算 `P=(closeA-openA)×closedA+(openB-closeB)×closedB-所有該卡片訂單fee`。最終手續費查詢不帶 status 過濾。`startTs` 是該卡片已確認開倉訂單最早 ts。
6. 插入 profit（含 remark/startTs/ts），調用 `setProfit` 通知，清四個均價及兩腿數據庫數量，刪除該卡片所有訂單，發完成通知並觸發節流均價更新。插入、通知、清字段、刪訂單分別發生，不能描述爲一個原子事務。

`resetPosition` 是賬務重置：設置新的兩腿開倉均價/數量、清平倉均價並清原訂單；它不是平倉交易接口。`addProfit/deleteProfit/getProfit` 分別處理手工利潤、按 pairId 刪除利潤、日期區間分頁及今日/月度/總利潤彙總；手工 type=200 單獨統計。命令如何由 UI 進入見 [運行時](runtime.md)。

## 7. 資金費與借款利息

`calc-funding-fee.checkHourly@37..134` 用**進程本地時區**計算下個整點 `HH:00:00.011`，一次 setTimeout 到點後調用結算並遞歸計算下一整點；不是固定 setInterval(1h)。啓動 `startCalcFundingFee(true)` 先嚐試恢復 `pos.cache`，隨後安排下一整點。

正常整點：`snapshotPosition` 從仍存在、未 deleted 的卡片 JSON 緩存取兩腿非零倉位，加入策略類型、交易所、原/映射 symbol、marketSymbol、HlDex、兩腿數量和時間；寫 `pos.cache`。`doCalcFundingFee@84..124` 等 **45111ms** 再查詢歷史費率/標記價。若沒有新快照，只接受帶 ts 且 `Date.now()-ts<60000` 的緩存；沒有有效快照即結束。

逐卡規則：SS 跳過。SF/SR 的 A 腿不算資金費；帶 `aMarketSymbol` 的 A 腿也跳過。其他 A 合約腿使用 `-rate × 映射後markPrice × snapshotQtyA`。FS 的 B 現貨借款腿使用 `-borrowRate × 映射後price × snapshotQtyB`；其他適用的 B 合約腿使用 `+rate × 映射後markPrice × snapshotQtyB`，帶對應 marketSymbol 的排除在分支中處理。源標記價乘 symbol 映射倍率，數量已是內部統一單位。

兩腿金額合併成該卡片本小時一條 profit，類型爲上表的 102/103/104；備註保留兩腿費率、數量、價格和公式。Binance `usdcNoTrade` 對 USDCUSDT 的虛擬腿快照數量清零，SR 的該 B 腿組合從快照刪除。

A 腿計算後先把緩存 A 數量置 0 並寫回；卡片處理結束刪除對應項並寫回；整輪最終 `rmSync(pos.cache,{force:true})`。每卡異常記錄後繼續，最終文件仍被刪除，因此不能聲稱失敗項有跨小時無限補算。`addFundingFeeProfit` 調用點沒有 await，文件清理和 SQL 隊列完成也不是一個事務。這裏按持倉和費率**估算**資金費，並非逐筆導入交易所實際結算賬單；每個歷史費率端點的選擇見行情和賬戶章節。
