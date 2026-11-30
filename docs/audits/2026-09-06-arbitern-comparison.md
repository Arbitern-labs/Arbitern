# 2026-09-06：23 項事故路徑與 arbitern 源碼對照

結論：arbitern 不是已經解決全部問題的安全模板。部分問題確實是本項目移植時遺漏了參考保護；部分在 arbitern 中也存在；還有一部分來自本項目新增的逐 Tick、獨立補倉和持續開平倉流程，不能用“arbitern 沒出事”代替驗證。

本報告對照[原 23 項審查](./2026-09-06-p0-review.md)。這裏的“可借鑑”只表示找到具體機制，不表示已經修復本項目，更不表示驗證過 arbitern 的線上無事故保證。

後續用戶決策：只移植 arbitern 已有保護，共有缺口不改。實際實施範圍和邊界見[選擇性修正記錄](./2026-09-06-arbitern-selective-fixes.md)；本文保留審查時基線，第六節原建議不代表當前已授權實施清單。

## 依據與範圍

- 本項目：`main@55c191f` 加審查開始前已有的未提交行情刷新修改；本輪未改變生產交易代碼、賬戶狀態或部署。
- 參考：本地 `SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js`，共 96,080 行。這是 Bun 鏡像提取、格式化後的 JavaScript，不是原始 TypeScript 工程，也不代表查詢了 arbitern 的最新版本。
- 本輪實際 SHA-256：`3bac4e6ee1883a2bf346b7e44f429b725612899cd06036438b343100ee07c8dc`。目錄 README 記錄的歷史 `arbitern` 文件名及 `1ceb83…` 校驗值與當前本地文件不一致，不能把舊校驗值當成當前文件已通過完整性驗證。以下結論嚴格限定於本輪讀取的本地快照。
- 2026-09-08 改名後快照 SHA-256：`46624ea54ddd9c8cdac4347ee0cb19649b9930da8831a03c1384658fbb21fdef`。將全部 68 處新品牌字面值反向替換，結果精確恢復上一條審查哈希；因此本次同步探針校驗值，不改變歸檔源碼、行號或審查範圍。
- 混淆字符串使用倉庫已有 `decode-qqq-string-map.mjs` 解碼，並回到對應代碼分支確認；未啓動整個 arbitern 程序。本文行號均指當前 `pretty.js`，不是舊分析文檔的行號。

## 一、賬戶事實與未決訂單

| 原問題 | arbitern 實際實現 | 對比結論及可取之處 |
| --- | --- | --- |
| R01：重複/無關倉位幀清除 Intent | `Or` 區分 `stale / redelivery / advance`；同版本仍可更新 base，但僅 `advance` 才 prune Intent。REST 請求期間若 intent revision 改變，舊響應不得覆蓋；已知 `coverAt` 時等待版本達到覆蓋點。[版本處理][q-mirror-version]、[REST 准入][q-mirror-checkpoint] | **部分保護被遺漏。** 我們同版本也會 prune。應分開“更新權威值”和“證明訂單被覆蓋”，不是簡單丟棄所有同版本消息。但 arbitern 的無版本幀、新版本卻未反映訂單的幀、下單後取得的無版本舊倉快照，仍會清除未覆蓋 Intent；7 個離線探針已覈實。 |
| R03：成交歧義歸屬，漏 ADL | 查詢匹配的活躍 Hedging；只有 `matches.length === 1` 才選擇，多匹配告警並只歸檔，不開 Episode、不定格 scale、不改目標。唯一匹配的 ADL 才減少 quantity、清空 notional、切 reduce-only。[唯一歸屬][q-fill-owner]、[ADL][q-adl] | **本項目有明確偏差，但 arbitern 也未完成歧義 ADL 閉環。** 我們錯誤選首條；arbitern 不會歸錯，卻也跳過風險目標調整。應保留訂單歸屬/真實持倉方向，對歧義風險明確處理，不能只改成“告警並忽略”。 |
| R04：未同步被當作零倉位 | 執行前檢查兩條精確 `market + account` 產品實例均爲 `Ready`，之後纔讀取 `position ?? 0`。OKX 等產品先 await 初始倉位；但 Binance Futures 的首次 `positionRisk` 是後臺 fork，返回產品前沒有顯式 await 它。[執行准入][q-executor-readiness]、[OKX 初始同步][q-okx-initial]、[Binance 初始化][q-binance-initial] | **只有部分保護，不是全產品就緒證明。** 可借鑑產品級 Ready，不能照搬 `?? 0`。本項目仍需按精確產品/instrument 的權威覆蓋區分 Unknown 和 ConfirmedZero，尤其不能基於未知對側去減健康腿。 |
| R05：事實已存、投影/ADL 失敗後無法補做 | Guardian 順序爲寫 Fill（`ON CONFLICT DO NOTHING`）→摺疊 Episode→更新 ADL 目標；重複 Fill 在後續處理之前返回。外層 `catchCause` 記錄單條錯誤後繼續消費。Settler 可補歷史、重算終局，但不是實時 ADL 保護的可靠重試。[處理順序][q-fill-persist]、[錯誤隔離][q-guardian-loop] | **同類缺口。** arbitern 也不能證明“落庫成功、後續失敗”會重新執行 ADL 保護。我們需要區分事實冪等與投影/風險動作冪等，在後臺恢復漏做步驟；不能把 SQL 加入 Tick→place。 |
| R15：Spot 的 Intent 鍵和錢包鍵不同 | Binance Spot 的鏡像以 `base asset` 爲鍵；`position()`、下單 guard 的 `adjust()` 和錢包幀都使用同一資產鍵，不另建 Long/Short Intent 鍵。[讀取和 guard][q-spot-intent]、[錢包幀][q-spot-frame] | **有直接可借鑑的身份一致性。** 我們須把錢包權威事實與相應 Spot Intent 正確關聯。參考機制仍受 R01 的覆蓋判斷限制，不能把任意餘額更新當作成交確認。 |
| R16：OneWay 淨多/淨空信息丟失 | arbitern Binance 保留 `positionAmt/pa` 原符號；Bybit 根據 `Sell` 賦負號；OKX 對 `short` 轉負、`net` 保留原符號；Hyperliquid 保留 `szi`。執行器計算 `longDelta = target - actualLong`、`shortDelta = -target*scale - actualShort`。[Binance][q-binance-signed]、[Bybit][q-bybit-signed]、[OKX][q-okx-signed]、[Hyperliquid][q-hyper-signed] | **我們丟掉了 arbitern 保留的信息。** 本項目繼續使用 Decimal 和“方向 + 非負數量”模型，但必須另行保留淨倉真實方向；不能只憑 Hedging 的 A/B 角色猜原倉方向，也不能直接把 JS signed Number 搬回 Domain。 |

### 必須糾正的舊文檔說法

此前“arbitern/arbitern 多匹配時按穩定順序選第一條”的描述不符合當前 0.0.80 提取代碼。實際條件是：

```js
if (matches.length > 1) warn(...);
const hedging = matches.length === 1 ? matches[0] : undefined;
// 後續：hedging 不存在，則不執行該 Fill 的強平/ADL 目標調整。
```

這是變量名展開後的語義摘錄，原文見 [87002 行][q-fill-owner]。本項目 `first_arbitern_match` 及對應測試仍是首匹配行爲。本輪只糾正文檔歸因，未悄悄修改現有交易語義。

## 二、策略、執行與補倉

| 原問題 | arbitern 實際實現 | 對比結論及可取之處 |
| --- | --- | --- |
| R06：prepare 過久，報價過期仍 place | `VK` 在規劃時用同一個 `now` 判斷行情；之後 await prepare，再從已生成計劃調用 place，沒有重新讀時鐘校驗該報價。[規劃][q-leg-plan]、[prepare→place][q-prepare-place] | **同類缺口。** arbitern 不是提交前 TTL 複驗的參考答案。我們應在 prepare 後、place 前重新確認計劃有效期；過期等待新 Tick，不拿舊計劃換時間戳。 |
| R07：Worker 重建丟失 Closing | arbitern 保存 `quantity/notional`，獨立 Strategist 改目標，Executor 向目標收斂；內置 `spread-grid` 使用實際倉位名義和網格滯回，沒有我們“觸發退出後必須持續平到零”的 Closing 狀態機。[目標存儲][q-hedging-schema]、[目標更新][q-target-write]、[網格公式][q-grid] | **不屬於同一種流程，不能稱爲 arbitern 已解決。** 持久化目標不等於持久化本項目的 Closing 語義。我們要保留無交易語義變更時的內存週期，明確重建/恢復行爲；不得藉此照搬每秒 SQL 求值或恢復熱路徑寫庫。 |
| R08：最大開倉額度量化爲零，阻止平倉 | Strategist 遇到表達式目標名義爲零，直接寫 quantity=0，發生在共同 lot、LastPrice、最小名義量化之前；Executor 根據各腿殘量生成減倉單。[零目標先處理][q-zero-target] | **可借鑑“退出不依賴開倉額度”的順序。** arbitern 沒有我們完全相同的金額上限/Closing 配置，不能聲稱同場景已端到端測試；但我們先算 max_quantity 再判斷退出的順序確實需要修正。 |
| R09：單腿修復套共同 lot，合法小單被壓成零 | arbitern Executor 各腿按自己的 `lotSize` 量化 delta、按本產品 minNotional/capability 判斷；共同 lot 用於 Strategist 的雙腿目標量化，不在 Executor 給單腿重新套共同批次上限。[逐腿計劃][q-leg-plan]、[共同目標量化][q-target-quantize] | **有直接可借鑑的職責劃分。** 本項目單腿修復需用選定腿自身規則；正常雙腿仍用共同 lot。不能因此把我們的金額限制全部刪除，或讓 Tick 正常路徑單腿下單。 |
| R10：對側行情失效，健康腿純減倉也被擋住 | 兩個產品都 Ready 後，各腿分別規劃。對側 BBO stale 或 prepare 失敗會抑制 opening，但 `UK` 仍保留健康腿的減倉計劃。[opening 門禁][q-opening-gate]、[合併計劃][q-prepare-place] | **可借鑑風險退出不依賴無關行情。** 本項目只能在獨立補倉器的 ReduceMore 路徑實現，並且仍須知道兩腿權威倉位、無未決訂單及所減腿報價/端口有效；不能把“未知對側倉位”當零，不能削弱正常雙腿合同。 |
| R11：一個慢訂單拖住所有修復 | 每輪對各 Hedging 使用 `forEach(..., {concurrency: 'unbounded'})`，兩腿也併發 place；所以列表前項不會阻止後項在同輪開始。但整輪 await 全部完成後才下一輪。[併發執行][q-executor-loop] | **比全局串行好，但不是完全隔離。** 慢項仍可延遲健康組合的下一次收斂。可借鑑獨立執行、受控併發；本項目保留唯一 150ms 掃描器及組合鎖，不能直接複製無界併發或 500ms 正常下單循環。 |

## 三、訂單協議、確認和單位

| 原問題 | arbitern 實際實現 | 對比結論及可取之處 |
| --- | --- | --- |
| R02：提交後不確定錯誤當作普通失敗 | 通用 `Mr` 下單前應用 guard；整個 endpoint 成功才按 executedQty settle，任何失敗退出則 `settle(0, null)`。下列實際產品分支都經過這個包裝，沒有獨立的 unknown/Indeterminate 保留狀態。[通用 guard][q-order-guard] | **同類缺口，arbitern 的範圍甚至更廣。** 超時/斷鏈/壞 JSON 不證明交易所沒有接受訂單。我們已有的 `Indeterminate` 契約是正確方向，應修好實際 submit wiring，而不是爲了“對齊 arbitern”把未知結果回滾爲零。 |
| R17：Gate Futures 查詢成交量忘乘合約倍率 | 下單先 base→contracts；訂單確認調用 `q2t(multiplier)`，計算 `(abs(size) - abs(left)) * multiplier`，再把執行量交給 guard。[傳遞倍率][q-gate-submit]、[查詢歸一化][q-gate-query] | **明確的移植遺漏，可直接按語義修正。** 查詢、部分成交和歷史必須統一基礎幣單位。例如 10000 張、剩 7500 張、倍率 0.0001，成交是 0.25 基礎幣，不是 2500。原審查已考慮本項目 settle 會裁剪數量，不能誇大爲必然發出幾千倍訂單。 |
| R18：沒有 ACK/venue ID 就無法恢復訂單 | Aster 兩產品未發送 client ID，Spot 查詢只用返回的 orderId；Bitget UTA 將返回的 clientOid 放在 `NullOrderId` 錯誤裏，卻不按它恢復；Binance Stock 雖發送 clientOrderId，查詢/撤單仍使用 venue orderId。[Aster][q-aster-spot]、[Bitget UTA][q-bitget-uta]、[Stock 恢復][q-stock-recovery] | **沒有可直接借來的恢復閉環。** client ID 字段存在不等於能恢復。需逐產品驗證：發送穩定 ID→響應丟失仍保留原 ID→按該 ID 或可靠事實覈驗→確認終態；不能改用新 ID 重下。 |

R02 實際分支對照如下，避免把正常成功確認流程誤當作“丟 ACK 也能恢復”：

| 產品路徑 | arbitern 成功路徑與失敗邊界 |
| --- | --- |
| Aster Futures | `LIMIT/IOC/RESULT` 直接讀取 executedQty；初始 POST 失敗不會進入其他確認路徑，最終由 Mr 回滾。[代碼][q-aster-futures] |
| Aster Spot | POST 成功且取得 orderId 後纔開始 query；沒拿到 ACK 時無法走到 query。[代碼][q-aster-spot] |
| Bitget Futures Classic | POST 成功後按 orderId 查詢 baseVolume；初始異常仍失敗回滾。[代碼][q-bitget-classic] |
| Bitget Futures/Spot UTA | 顯式 `orderId: null` 變普通 `NullOrderId` 錯誤；不保留未知訂單，也不按回傳 clientOid 查詢。[Futures][q-bitget-uta]、[Spot][q-bitget-spot-uta] |
| Binance Stock | 發送 clientOrderId；成功響應後才進入按 venue ID 查詢/撤單。未完成訂單預檢查有局部保護，但不能覆蓋“已成交、ACK 丟失、倉位未傳播”的情形。[提交][q-stock-submit]、[查詢/撤單][q-stock-recovery] |
| Gate CrossEx dust/full-close | closePosition 成功後按 order_id 確認，仍由 Mr 的任何失敗回滾規則包裹；普通路徑也使用 Mr。[代碼][q-crossex-dust] |

補充 U02：已查訂單響應使用類型 schema 解碼，缺必需字段會拒絕，不是普遍填零；但壞響應仍經 `Mr` 變成失敗回滾，因此嚴格解析本身不能解決未知訂單。[HTTP 解碼][q-http-decode] 這仍不等於已經證明真實交易所會正常省略必需字段，原審查的待確認邊界不變。

## 四、行情新鮮度與容量

| 原問題 | arbitern 實際實現 | 對比結論及可取之處 |
| --- | --- | --- |
| R19：舊 REST 晚到覆蓋較新 WS | 統一 `In` 在發佈時賦本地時間；`hn.publishUnsafe` 直接按 key 覆蓋，未按交易所事件時間/序號准入。[發佈與覆蓋][q-market-publish] | **同類缺口。** 本地發佈時間新，不證明返回的盤口更新。arbitern 沒有提供可直接移植的跨 REST/WS 因果排序方案，不能用收到響應時重置時間掩蓋慢請求。 |
| R20：每秒刷新仍受慢任務拖累 | Binance/Aster 的 fast、slow、metadata/OI 使用不同 fiber。單 symbol 完成後可發佈，不必等全部 symbol；但 Binance fast 仍先等待本 symbol 的 `bookTicker + tickerPrice + premiumIndex` 全部返回，整輪也等待最慢 symbol。Hyperliquid 每個 book 完成即發佈，但下一輪仍等待本輪 books/allMids 結束。[獨立任務][q-binance-pollers]、[同幣對屏障][q-binance-fast]、[Hyperliquid 批次][q-hyper-fast] | **有可借鑑的隔離，沒有每秒新鮮保證。** 我們應分離關鍵 BBO 與慢數據、讓每個已完成 BBO 儘快進入共享 Store，同時控制併發和跨源順序；不照搬整批屏障、無界併發或在請求結束後無條件標成新鮮。 |
| R23：無界 Fill Hub/長期緩存 | Fill Hub、行情 PubSub 仍是 unbounded；鏡像 revision Map 沒有通用容量回收。局部 `Ffe` 終態訂單觀測緩存默認最多 2000 項、刪除最舊項，但不是全系統容量邊界。[Fill Hub][q-fill-hub]、[行情 PubSub][q-market-publish]、[終態緩存][q-order-cache] | **同類缺口，只有局部參考。** 可借鑑“終態、可從賬本重建的數據”單獨保留上限；不能爲了限內存刪除未知訂單，也不能把局部 2000 項緩存當作整體內存安全證明。未做長期壓測。 |

arbitern 的 TTL 不是無限放寬：`max(timeliness * 1.1, timeliness + 1000)`，因此標稱 1 秒的 BBO 允許 2 秒；空 timeliness 則有不同語義。公式見 [55371 行][q-ttl]。真正值得借鑑的是主動刷新、快慢任務隔離，而不是把 2 秒改成更大的數字。它使用發佈本地時間，因此“界面較少顯示過期”不等於“交易所盤口更可靠”。

## 五、控制面與運行生命週期

| 原問題 | arbitern 實際實現 | 對比結論及可取之處 |
| --- | --- | --- |
| R12：停用/刪除與後續 place 無統一屏障 | Hedging 刪除只刪 DB；Executor 繼續使用本輪已抓取的記錄、只在入口檢查舊狀態。賬戶停用/刪除有串行通知隊列、scoped 子任務釋放與映射清理，但 API 返回與已取得執行引用之間仍沒有最終 place 狀態屏障。[Hedging 刪除][q-hedging-delete]、[舊記錄執行][q-executor-readiness]、[賬戶 teardown][q-account-teardown] | **Hedging 同類缺口；賬戶生命週期部分改善。** 可借鑑資源所有權和取消傳播，但必須單獨定義“停止完成後不再產生新提交”；取消不能撤回已被交易所接受的訂單。 |
| R13：刷新/刪除競態復活賬戶 | 沒有與本項目完全相同的能力刷新 API。arbitern 更新/刪除先 SQL，再分別發出賬戶通知；隊列消費串行，卻使用事件攜帶的舊行，沒有存活版本複覈。若舊啓用更新通知晚於刪除通知入隊，可重新創建賬戶任務。[更新/刪除通知][q-account-crud]、[事件消費][q-account-teardown] | **精確入口不同，底層缺口仍在。** “一個隊列”不等於“DB 與運行時一致”。本項目要使刪除完成後的舊刷新結果不能再註冊，並檢查當前記錄/生命週期版本。arbitern 這一競態本輪只做代碼推導，未做調度注入。 |
| R14：舊錶單覆蓋停用/新參數 | `hedging.update` 接收完整 `status/scale/strategy/params`；UPDATE 只按 id，沒有 revision/ETag 條件。舊請求能覆蓋新配置。[更新 schema][q-hedging-update-schema]、[寫入][q-hedging-update] | **後端同類缺口。** 當前參考目錄沒有對應完整前端源碼，不能聲稱已復現 arbitern 瀏覽器 defaultValue 行爲；但後端不檢測過期寫入已確認。我們須防止舊編輯草稿恢復已停用狀態。 |
| R21：SIGTERM 未進入優雅退出 | 真實入口 `RSt → die.runMain → gKe/mKe` 同時處理 SIGINT、SIGTERM，中斷根 fiber 並調用 teardown。[實際入口][q-main-entry]、[信號處理][q-signals] | **arbitern 已處理該信號入口，可直接借鑑。** 但 HTTP gracefulShutdownTimeout 配置爲零；不能據此宣稱交易 Future、私有事實、日誌全都排空。[HTTP 退出配置][q-http-shutdown] 我們仍需驗證自己的停止新交易→確認在途結果→排空事實→join 順序。 |
| R22：服務綁定失敗前交易任務已啓動/雙實例 | HTTP serve 與業務 runtime 通過 Effect layers 裝配，未在已查鏈路找到明確單活所有權機制；本輪未證明 `Bun.serve` 和交易 fiber 在實際初始化中的先後。[裝配][q-app-assembly] | **未驗證，不能說 arbitern 已解決，也不能說它已復現同一事故。** 本項目原啓動順序問題有代碼證據；後續應在 mock execution 下測端口衝突、啓動失敗和重複啓動，不能直接把 arbitern 的 Layer 組織當作進程隔離保證。 |

## 六、對本項目的修復結論

推薦仍按資金事實鏈優先，不因參考實現也有問題就降低優先級：

1. **先閉合未知訂單和風險事實**：R01/R02/R18 一起處理，防止“保留了 Intent 但無法恢復”或“能查單卻提前清除 Intent”；同時處理 R03/R04/R05 的精確歸屬、權威覆蓋和 ADL 漏執行。arbitern 只提供其中一部分參考，不能照搬即宣稱安全。
2. **補明確遺漏，修本項目自己的執行流程**：R15/R16/R17 的身份、方向、單位應一致；R07/R08/R09/R10/R11 則按本項目 Closing、金額設置、獨立補倉的實際業務語義修復。保留正常 Tick 嚴格雙腿、150ms 獨立補倉、組合鎖和內存熱路徑。
3. **驗證時序，而不只驗證正常返回值**：prepare 後 TTL 過期、舊 REST 晚到、慢幣對、舊錶單提交、刪除後舊任務返回、SIGTERM、啓動端口衝突，都需要對應離線/受控交錯測試。

不採用的“對齊”：arbitern 的 500ms 正常執行掃描、每秒 SQL 策略寫目標、無界併發、發佈即重置新鮮度、任何 place 錯誤都清 Intent。它們不是本項目安全合同的替代品。

U01 的崩潰窗口也沒有被參考實現消除：arbitern 保存目標 quantity/notional，但未決 guard 仍是進程內 Map，不能由“目標持久化”推出交易所提交的 exactly-once 保證。本項目明確接受的崩潰邊界不在本輪擅自改變。U03 的 raw query 空結果仍應結合生產外層確認器判斷，不因 arbitern 拋錯就把我們的正確 Indeterminate 包裝判成失效。U04 的 Cloudflare/TOTP 部署邊界和 U05 的生產故障演練沒有在本輪驗證；默認 Zero Trust、TOTP 可選的既定決策保持不變。

## 七、驗證記錄

本輪將當前 arbitern 的 `Or` 函數體原樣提取到無 I/O 的隔離環境，只替換 Effect 調度爲同步測試樁；使用合成賬戶、整數數量，不接入任何交易所。

```bash
node docs/audits/2026-09-06-arbitern-mirror-probe.mjs
```

結果：7/7 探針符合斷言。

| 探針 | 當前 arbitern 結果 |
| --- | --- |
| 相同版本重發 | 保留 Intent |
| 更舊版本 | 拒絕覆蓋 |
| 新版本但數量未反映該訂單 | 清除無 coverAt 的 Intent，仍有缺口 |
| 無版本、數量不變的 frame | 清除無 coverAt 的 Intent，仍有缺口 |
| REST 請求開始後才新增 Intent | 拒絕舊快照覆蓋 |
| Intent 已存在後才請求，無版本且倉位未變化 | 清除 Intent，仍有缺口 |
| 已知 coverAt | 未到覆蓋版本保留，到達後清除 |

“通過”表示當前參考行爲被複現，特別是 `GAP` 斷言通過不是缺陷已修復。測試樁不驗證真實 Effect 取消、交易所消息可信度或網絡時序。腳本會校驗本輪參考文件 SHA，避免在版本變化後繼續冒用結論。腳本見[arbitern 鏡像探針](./2026-09-06-arbitern-mirror-probe.mjs)。

除上述探針外，本輪爲靜態調用鏈對照；沒有重新執行完整 Rust/UI 迴歸，也沒有真實下單、實盤斷鏈、ADL、生產停機或雙實例實驗。

[q-mirror-version]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:64774
[q-mirror-checkpoint]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:64759
[q-fill-owner]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:87002
[q-adl]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:87055
[q-executor-readiness]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:88905
[q-okx-initial]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:86486
[q-binance-initial]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:65254
[q-fill-persist]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:87017
[q-guardian-loop]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:87339
[q-spot-intent]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:80575
[q-spot-frame]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:80526
[q-binance-signed]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:65135
[q-bybit-signed]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:82701
[q-okx-signed]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:86467
[q-hyper-signed]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:85212
[q-leg-plan]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:88849
[q-prepare-place]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:88952
[q-hedging-schema]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:52718
[q-target-write]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:90878
[q-grid]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:95267
[q-zero-target]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:90983
[q-target-quantize]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:90994
[q-opening-gate]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:88841
[q-executor-loop]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:88980
[q-market-publish]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:70624
[q-binance-pollers]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:71977
[q-binance-fast]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:71899
[q-hyper-fast]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:77045
[q-fill-hub]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:79370
[q-order-cache]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:80730
[q-ttl]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:55371
[q-hedging-delete]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:88307
[q-account-teardown]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:87208
[q-account-crud]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:88171
[q-hedging-update-schema]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:57027
[q-hedging-update]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:88285
[q-main-entry]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:94637
[q-signals]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:43324
[q-http-shutdown]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:94584
[q-app-assembly]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:94598
[q-order-guard]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:64914
[q-gate-submit]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:84613
[q-gate-query]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:84687
[q-aster-futures]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:80016
[q-aster-spot]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:80280
[q-bitget-classic]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:81506
[q-bitget-uta]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:81956
[q-bitget-spot-uta]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:82475
[q-stock-submit]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:81037
[q-stock-recovery]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:80853
[q-crossex-dust]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:83995
[q-http-decode]: /SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js:62817
