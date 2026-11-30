# 進程生命週期、啓動順序與控制消息

返回[規格總入口](README.md)。本章描述固定發佈包的 `astro-core`；管理服務另見[服務端與界面](server-and-ui.md)。標註 `模塊::函數 @偏移` 是 V8 指令位置，不是 Markdown 行號。匿名函數以其創建處定位。這裏的行爲不能自動替換 arbitern 的執行合同。

## 1. 三部分程序與狀態所有權

| 部分 | 輸入 | 職責與輸出 |
|---|---|---|
| `astro-admin/dist` | 用戶操作、HTTP 響應、服務端 WS 消息 | 展示、配置與操作入口；不獨立持有交易執行權 |
| `astro-server` | 瀏覽器 HTTP/WS、配置文件、交易所查詢、Core 消息/日誌 | 身份驗證、配置讀寫、賬戶查詢、管理 Core 進程、把操作送入 Core |
| `astro-core` | 策略配置、產品目錄、公共行情、私有賬戶/訂單、控制消息 | 計算策略、下單、恢復、卡片持倉和收益記賬 |

Core 與 Server 通過 Unix domain socket 通信；瀏覽器 WS 與交易所 WS 是另外兩種連接。行情價格、賬戶實際持倉、卡片成交持倉、pending 訂單、數據庫收益記錄分別有不同來源，不能合併成一個“倉位對象”。

## 2. Core 啓動

`astro-core/bin/www` 的可觀察順序如下。

1. 讀取文件存在性開關 `bn-btcu/bn-ethu/bn-bnbu` 及對應 `usd1` 開關，寫入全局標誌。同一幣的兩個報價開關同時存在時，兩者均設爲 false（模塊 @136–532）。這是產品映射選擇，不是交易頻率。
2. 加載日誌設施，取得臨時目錄中的 `astro-core.singleton.lock`。`tryAcquireSingletonLock` 默認允許兩次遞歸恢復；鎖內寫 PID，已有活 PID 時當前實例退出。失效/損壞鎖嘗試釋放再取；鎖丟失調用退出路徑。`proper-lockfile` 顯式 retries 對象爲 `{retries:0,minTimeout:100,maxTimeout:100}`，不能把該 100ms 當成無限重試週期（函數 @0–742、對象常量）。
3. 註冊退出前 cleanup、SIGINT/SIGTERM/SIGHUP。cleanup 冪等，嘗試關閉數據庫，再釋放實例鎖，最後刷新日誌退出（`cleanup @0–210`）。未看到在這個 cleanup 中逐交易所等待所有未決訂單成交的流程。
4. 若存在父進程 IPC，disconnect 時退出；每 5000ms 比較當前與初始 PPID，不一致時退出（模塊 @880–951 及對應兩個回調）。成功取得鎖後還有殘留實例清理；這是進程管理行爲，不是訂單撤銷。
5. 從賬戶綁定文件校驗取得運行身份；未取得時使用配置文件摘要標識。這裏只記錄來源和分支，不收錄綁定材料、簽名或內嵌簽名常量（模塊 @954–1303）。
6. 加載 `src/app`。app 安裝 uncaughtException/unhandledRejection 處理，通過 `setImmediate` 調用 `service.startServices`，並在 `3000 + floor(random()*5001)` ms 後執行版本檢查（app 模塊 @87–200，啓動閉包 @0–21）。

發佈包多個模塊還帶相同的自校驗與完整性處理。這些不是行情計時器；重複的字節碼展開不逐章複製。完整性分支存在依賴，不能據此宣稱刪去它們後原二進制仍能正常運行。

## 3. `startServices` 的實際依賴順序

下列順序對應 `service::startServices`，不是建議的重構架構。

| 階段 | 行爲 | 證據 |
|---|---|---|
| 內存基礎 | 初始化 `spotUnit`、`futureUnit`，記錄 `STARTUP_TIME`；非開發模式安排時鐘檢查 | @247–319 |
| 數據庫 | 初始化 `../data.db` | @439–535 |
| pending 恢復 | await `initPendingOrders`；存在相關 Bitget 原單時先識別統一賬戶；調用 `reconcilePendingOrders(...).catch(...)` | @535–918 |
| 卡片恢復 | 新建 `TRADE_POSITION` Map；按有效卡片 ID 清理/讀取緩存；將配置登記爲 coin pair；從數據庫計算每張卡片持倉並寫 Map | @918–1533 |
| 產品初始化 | `initCoinInstruments` 首次失敗再試一次；第二次仍失敗時告警並退出 | @1533–1811 |
| 產品准入 | await `checkAllCoinsAvailable`，執行交割生命週期檢查並安裝 30 秒檢查；只爲兩腿可用的卡片計算 min/max quantity | @1811–2076 |
| 動態數量入口 | 註冊 `setCalcMinMaxQty` 回調，安裝 7000ms 新上線產品檢查 | @2076–2129 |
| 連接裝配 | 依次 await 各交易/私有監控/公共行情啓動函數，詳見下表 | @2129–5507 |
| 策略與控制 | `startStrategy()`；非開發模式啓動 UDS 並安裝控制消息處理 | @5507–5600 |
| 後臺維護 | 啓動通知；安裝 60000ms 內存檢查；`startCalcFundingFee(true)` | @5600–5945 |

恢復邊界：`initPendingOrders` 被等待，但後續 reconcile Promise 只接 `.catch`，**不是整批原單核驗完成後才繼續啓動**。同時，調用 `startX()` 已返回也不自動錶示 X 的 WebSocket 已收到首幀；就緒條件由各 monitor/trade 實現及策略前置檢查共同決定。

裝配調用順序：

1. Gate、Gate CFD、Bitget CFD、Gate CrossEx 交易入口。
2. Bitget、Bybit、Binance、Gate、OKX、Aster 私有賬戶；HTX Spot/Future、Lighter/rh-lighter、MEXC Spot/Future 訂單監控。
3. Binance Spot/Future、Bybit、Bitget、Bitget-r、Binance-s、KuCoin、OKX、Aster、Backpack、HL、HTX Spot/Future、Lighter/rh-lighter、Ondo、MEXC、OKXDEX、Uniswap、Pancakeswap、Jupiter 交易入口。
4. Bitget、Bitget-r、Binance-s、OKX、Backpack、HL、OKXDEX、Uniswap、Pancakeswap、Jupiter、Gate CrossEx 行情；隨後 Bybit/Binance/KuCoin/Gate/Aster/HTX/MEXC 各現貨/合約、兩個 CFD、Gate delivery、Lighter/rh-lighter、Ondo 行情；最後 Ondo 訂單監控。

各入口內部仍按配置/憑據/訂閱集合判斷是否實際連接；名單表示裝配可調用範圍。

## 4. 新卡片、新上市與動態修改

`strategyConfig` 同時保存按邏輯幣名索引的數組與 `idMap`；SR/FR 按各腿幣名進入索引。`parseStrategy` 拒絕重複 ID，先 `normalizePairItem` 再構建索引。幣對名稱、原生 symbol 與行情路由規則見[幣對解析](symbols-and-examples.md)。

7000ms 回調由 `startServices @2107` 創建，使用 `isCheckingNewList` 防止本掃描自身重疊。只處理未刪除且產品尚不可用的卡片：重新檢查產品 → 初始化涉及幣種的目錄 → 計算數量 → 重接交易與賬戶 → 設置槓桿/追加行情訂閱。異步等待返回後反覆檢查 `deleted`，避免已刪除卡片繼續被裝配。目錄或數量準備失敗留待後續掃描；不是每 7 秒全量刷新所有交易所行情。

新卡片的異步 bootstrap 與上述流程共用目錄/數量/交易/賬戶 helper；數據庫登記和持倉恢復在前。bootstrap 初始化或可執行性失敗後由 7 秒循環再檢查，不把新卡片直接視爲 ready。

普通更新在原卡片對象上調用 `updateCoinPair`，比較修改前後 `getLeverageConfigSignature`，變化才調用 `setPairLeverage`；另有 Bitget margin 頻道重訂閱與 OKX margin coin 同步。配置字段及保留的運行狀態見[配置與產品目錄](configuration-and-instruments.md)。

## 5. UDS 消息協議與恢復

`utils/uds-client`：Unix 爲 `/tmp/astro.sock`，Windows 爲命名管道 `astro-pipe`。協議是換行分隔的 JSON；`ping\n` / `pong` 用於心跳。數據回調累積碎片，按換行拆分；空行和 pong 不進入業務處理，JSON 解析異常只記錄診斷。

| 參數 | 數值及含義 | 定位 |
|---|---|---|
| 初始連接 timeout | 5000ms；成功連接後設爲 0 | `connect @63–76`、connect 回調 @415 起 |
| 重連 | 5000ms `setInterval`；僅保留一個 retryInterval | `scheduleReconnect @0–30` |
| 心跳 | 3000ms；連接存在、已連接且未銷燬時寫 ping | `startHeartbeat @0–46`、心跳回調 |
| 重連配置一致性 | 讀取 strategy.json 摘要，覈對磁盤卡片 ID 在內存 idMap 中存在；不一致安排 8888ms 後退出；允許的原 ID 更新逐項調用 updateCoinPair | connect 回調 @22–407 |

`sendMessage` 只在 client 存在且 isConnected 時發送 `JSON.stringify(message)+"\n"`；這裏沒有離線持久發送隊列。cleanup 清心跳、移除 client listeners、destroy socket、清接收緩衝。重連成功清 retryInterval 並重新開始心跳。

Core 接收業務消息的 handler 是 `startServices @5583` 創建的閉包：

| `type` | 輸入/行爲 |
|---|---|
| `get-profit` | 查詢數據庫收益，再經 UDS 返回結果；不是交易執行 |
| `delete-profit` / `add-profit` | 調用對應收益記錄操作 |
| `force-calc` | 校驗卡片存在，調用 `calculateAndRecordProfit(id,true)`；名稱不表示強制行情下單（handler @608–769） |
| `rebalance` | 校驗六類類型、持倉及平均價；計算失衡價值；實際門檻 `<9.9` 拒絕，日誌文案寫 10U；通過只設 `shouldReBalance=true` 和 `reBalanceMode`，由策略分支消費（@776–1667） |
| `reset-position` | 讀取兩腿數量/價格並調用數據庫 `resetPosition`；這是卡片記賬修正，不證明交易所發生成交（@1674–1930） |
| `updatePair` | `data={id,action,item}`，按下表處理（@1931 起） |

`rebalance` 的普通同幣價值爲 `abs(qA-qB)*(avgA || avgB)`；SR/FR 用 `abs(qA*avgA - ratio*qB*avgB)`，SR ratio=1、FR取有效價值比例。FR 非 1 比例中，需要調整 B 腿的分支再除 ratio：差值爲正且 fill，或差值爲負且 reduce。無效/非正持倉或均價按前置條件返回；不是按當前行情價格追全局目標。

| `updatePair.action` | 可觀察變化 |
|---|---|
| `stopAll` | 遍歷卡片設 status=false；同步 OKX margin coins；不等同清倉 |
| `deleteAll` | 標記停用/刪除、清可用標誌，刪除卡片/訂單及卡片緩存，處理不再使用的訂閱 |
| `add` | 拒絕有效的重複 ID、非對象 payload、規範化錯誤與幣對沖突；建索引並異步 bootstrap |
| `update` | 原對象更新；必要時更新槓桿和 margin 訂閱 |
| `stop` | status=false；保持卡片存在 |
| `delete` | status=false、deleted=true、兩腿 unavailable；刪數據庫卡片/訂單及緩存；處理不再使用的訂閱 |
| `active` | status=true；同步必要賬戶訂閱 |

單卡片更新/停止/刪除在找不到 ID 時記錄並忽略；刪除與停用本身都沒有隱含“先把真實倉位平掉”。

## 6. 運行維護與退出邊界

- `service` 每 60000ms 檢查 `process.memoryUsage().heapUsed > 608174080`（580 MiB），超過時告警並退出；不是 RSS 上限。
- `checkDeliveryLifecycle` 啓動即調用，再每 30000ms 調用，timer `unref()`；交割提醒按 card/leg/threshold 去重，不是主動移倉定時器。
- 策略入口的啓動保護、24 小時/5 分鐘維護退出、pending 恢復 timer 見[狀態機](state-machine.md)，不要與行情輪詢混爲一談。
- `shutdownLoggingAndExit` 與 `flushLoggingAndExit` 都設置 1000ms 最後退出計時器；日誌 finish 可提前完成。前者通過退出前回調執行 cleanup，後者結束 logger。退出不是一個已經證明會 drain 所有交易請求的事務屏障。
- 時鐘檢查會測 NTP 和交易所時間差；策略 freshness 使用 `AVG_TIME_DIFF`。該值與每條行情自身的交易所時間戳是兩層校正，不應修改成所有流共用“接收時間”。

## 7. 重建時應驗收的場景

啓動目錄連續失敗兩次應走退出；pending reconcile 未完成時應能觀察其與其餘啓動任務的併發；重複實例不應繼續交易；Server 斷開後 Core 重連時需區分配置結構變化和同 ID 參數更新；在新卡片 bootstrap 任一 await 期間刪除卡片，後續步驟應停止；stop/stopAll 不得被實現爲隱式平倉；force-calc 不得被實現爲強制交易。上述爲從靜態分支提取的重建驗收要求，不能冒稱本輪已運行全部場景。
