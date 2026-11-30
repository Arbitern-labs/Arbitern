# Astro v1.9.16 核心 CEX 公共行情與訂單簿審計

返回[總入口](README.md)。

本文只描述發佈包 `astro-core/src/monitor` 中 Binance 普通 Spot/Future、OKX Spot/Future、Bybit Spot/linear、Bitget 普通 Spot/Future（不含 Bitget-R、Bitget CFD）以及 Aster Spot/Future 的**公共訂單簿行情**。不包含 Binance-S、私有賬戶/訂單流、交易模塊和其它交易所。證據是 v1.9.16 對應 monitor 模塊的 raw dump 與 readable 指令；`模塊::函數 @N` 中的 `@N` 是該函數內部的 V8 字節碼偏移，不是 dump 文本行號。

本章是發佈包行爲的靜態還原，不是當前交易所 API 可用性保證，也不是 arbitern 的執行合同。未調用行情 wrapper，未聯網，未連接賬戶。raw `.txt` 中的 `BOILERPLATE` 對象用於確認對象字段；同名 `.constants.txt` 是剝離對象後的輔助版本，不能單獨證明完整對象字段。

## 共同數據流

所有目標模塊都維護一個去重的期望訂閱集合。啓動時從 `strategyConfig` 篩出仍在用且產品可用的腿；動態加入已存在的幣對只保留一份，WebSocket 未處於 `OPEN` 時走本模塊的 restart；連接打開後重新發送或重新構造期望訂閱。close/error 都進入本模塊的清理和重連路徑。close 使用 1000ms 的延遲關閉回調；各模塊 root context 都以 `LdaSmi.Wide [5000]` 寫入 `RECONNECT_INTERVAL`（例如 Bitget @327–331），`reconnectWebsocket` 將其直接作爲 `setTimeout` 延遲，因此實際等待爲 5000ms（5 秒）。

公共行情沒有固定的本地拉取循環。頻道名中的 `@depth...` 或 `orderbook.50` 是發送給交易所的上游頻道選擇；它們不能推出實際到達週期。各模塊在內存訂單簿上還有一個獨立的 `Date.now()` 發事件節流：首次有效簿可立即發出，已有 `emitTs` 時僅當接收時間與上次發出時間差嚴格大於 30ms 才調用 `enqueueStrategyEvent`。這是本地事件節流，不是行情刷新週期。

訂單簿統一由 `utils::generateOrderBookArrary @0–765` 和 `utils::insertOrder @0–1090` 維護。兩者都把有效檔位轉換爲 `dList`（價格順序數組）和 `dMap`（價格到數量的 Map）；輸入支持 `{p,s}`、`{price,size}` 或交易所數組形式。根據傳入的 `rate`/`unit`，歸一化關係可還原爲：

```text
globalPrice = parseFloat(rawPrice) * rate
globalSize  = parseFloat(rawSize) * unit / rate
```

零數量通過 `insertOrder` 從 Map 和價格數組移除；非零數量更新或插入。每個 monitor 都要求買賣兩邊存在，並檢查兩邊的首檔索引後才發事件。rate 來自 `getMappedNameRate(venue, "S"|"F", stream)`；行情原始符號、映射後的邏輯幣名和全局簿 key 不是同一個概念。

普通現貨發 `enqueueStrategyEvent(logicalCoin,{fromEx:venue,isSpot:true})`；Binance/Bybit/OKX/Bitget 普通合約發 `{fromEx:venue,isSpot:false,marketSymbol:sourceSymbol}`。Aster 合約只發 `{fromEx:"aster",isSpot:false}`，沒有 marketSymbol。fromEx/isSpot 是 raw 對象字面量中的固定字段，不能因 readable 裏沒有動態賦值而漏掉。時間戳只用於簿記錄和事件：Binance Future/Aster 優先使用消息 `T`，其次 `E`，再回退本地時間；Binance Spot 使用 `E` 再回退本地時間；Bybit 使用 `cts` 再 `ts`；OKX 從深度行的 `ts` 讀取；Bitget 將深度行 `ts` 解析爲整數，缺失時使用 0。接收時間和交易所事件時間沒有被混成一個字段。

## Binance

### Spot — `monitor/binance-spot-monitor`

公共連接基址是 `wss://stream.binance.com/stream?streams=`。`doStartBinanceSpotMonitor @0–...` 從可用 Spot 腿構造小寫、URL 編碼的 stream 名，並附加 `@depth@100ms`，以 `/` 串接後一次性建立 combined stream URL。該模塊沒有普通 Spot 的運行中 `SUBSCRIBE` 幀導出；訂閱集合改變時由外部 monitor 協調器觸發重啓。頻道後綴不是本地 100ms 定時器。

`onMessage @0–728` 只接受 combined stream 中後綴爲 `@depth@100ms` 的消息。它讀取 `data.U`、`data.u`、`data.s`、`data.a`、`data.b`，通過 `getMappedNameRate("binance", "S", s)` 找到邏輯名和 rate。首次收到某 stream 時，從 `depthDataSnapshot[s]` 的 REST 快照 `lastUpdateId` 建立 `{id,a,b}`；兩邊由 `generateOrderBookArrary(...,{rate})` 構造。後續更新用 `insertOrder` 應用 `a/b` 增量並把 id 更新爲 `u`。

`requestDepthInfo @0–870` 對符合條件的 Binance Spot 腿並行調用唯一發現的公共 REST 訂單簿引導/恢復：

```text
GET https://api.binance.com/api/v3/depth?symbol=<encodeURIComponent(mapped-name)>&limit=100
```

返回體的 `data.lastUpdateId`、`data.asks`、`data.bids` 被保存爲待消費快照。若快照 `lastUpdateId` 仍小於已收到的事件起始序號，記錄並在 1000ms 後重試；請求失敗會關閉 WebSocket 進入重連。消息處理在 `onMessage @350–432` 以 `當前簿 id >= U`（寄存器左操作數爲當前 id，累加器右操作數爲新事件 U）判爲序列失效並觸發 restart；通過檢查後纔將當前 id 寫成 `u`，未見額外的 `u` 連續性檢查。REST 不是週期輪詢。

有效消息以 `E` 或 `Date.now()` 寫 `ts`，按 30ms 門控發 `enqueueStrategyEvent(name,{fromEx:venue,isSpot:true})`。非 depth combined 消息和缺失 `data` 只記錄後返回。`startPing @0–48` 每 55000ms 登記保活；收到 WebSocket `ping` 時回 `pong`，不產生行情事件。該模塊另含賬戶 listen-key、私有用戶流和私有刷新計時器；它們不屬於本節公共 Spot 訂單簿。

### Future — `monitor/binance-future-monitor`

公共基址是 `wss://fstream.binance.com/stream?streams=`，頻道後綴是 `@depth5@100ms`。`doStartBinanceFutureMonitor @0–804` 啓動時將期望 topic 串到基址；`addBinanceFutureBookSubscription @0–291` 和 `unsubscribeBinanceFutureCoin @0–222` 在已連接時發送包含 `params:[topic]`、`id:Date.now()` 的訂閱/取消幀，未 `OPEN` 時回退 restart。raw 對象常量確認操作爲 `SUBSCRIBE`/`UNSUBSCRIBE`。

匿名消息處理 `@0–800` 接收 combined wrapper 的 `stream`、`data`，僅處理 `@depth5@100ms`。從 `data.s`、`data.a`、`data.b` 取源符號和雙邊檔位，以 `getMappedNameRate("binance","F",s)` 得到 rate。首次和後續消息都用 `generateOrderBookArrary` 重建 `binanceFutureOrderBook[s].a/b`，沒有 Spot 的 `U/u` 序列校驗或公共 REST 快照入口。消息 `T`、`E`、本地時間依次作爲 `ts`，向匹配邏輯幣發 `{fromEx:"binance",isSpot:false,marketSymbol:s}`。`startPing @0–48` 每 60000ms 對 OPEN socket 發送空 WebSocket ping 並立即調用 pong；未發現訂單簿 REST pull。

## OKX — `monitor/okx-books-monitor`

公共基址是 `wss://ws.okx.com:8443/ws/v5/public`，只處理 `books5`。`addOKXBooksBookSubscription @0–343` 的 Spot 映射將 `BTCUSDT` 變爲 `BTC-USDT`；Future 若輸入沒有 `-`，則將 `USDT` 變爲 `-USDT-SWAP`，已有 `-` 的 instrument id 原樣保留。發送幀爲 `op:"subscribe"` 與 `args:[{channel:"books5",instId}]`；raw `ObjectBoilerplate` 明確包含 `channel:"books5"`，連接打開時重新發送當前集合。

消息處理匿名函數 `@0–1206` 先處理 `pong`、`event:error`、`subscribe` 和連接計數事件，只對 `arg.channel === "books5"` 且帶 `data` 的消息建簿。每個 `data` 元素含 `asks`/`bids`，每次消息清空 `dMap/dList`，再以深度行價格、數量和 `ts` 通過 `insertOrder` 寫入；因此是 5 檔消息的完整重建，沒有發現公共 REST bootstrap。Spot 發 `enqueueStrategyEvent(name,{fromEx:venue,isSpot:true})`，Future 歸一化 `-SWAP` 後查邏輯幣併發 `{fromEx:venue,isSpot:false,marketSymbol:sourceSymbol}`。`startPing @0–45` 每 25000ms 發送文字 `ping`；收到 `pong` 僅記錄保活。

## Bybit

### Spot — `monitor/bybit-spot-monitor`

公共基址是 `wss://stream.bybit.com/v5/public/spot`。`addBybitSpotBookSubscription @0–299` 通過 `getSourceNameRate("bybit","S",symbol)` 得到 stream，構造 `orderbook.50.<mapped-name>`，OPEN 時發送 `op:"subscribe"`、`req_id:Date.now()`、`args:[topic]`，連接打開時重發集合；未連接時進入 restart。

匿名消息處理 `@0–640` 讀取 `{success,op,topic,data}`。訂閱回執和 ping 控制消息不進入訂單簿；行情 `data` 使用 `type:"snapshot"` 或增量中的 `s,u,a,b`。Snapshot 創建 `id=u` 和雙邊 `dMap/dList`；後續把 `u` 與當前 id 比較，當前 id 大於等於新序號則記錄並 restart，否則以 `insertOrder` 應用雙邊增量並設 id 爲 `u`。時間取 `cts`、`ts` 或本地時間；有效首檔通過 30ms 門控後發 `enqueueStrategyEvent(name,{fromEx:venue,isSpot:true})`。未發現 Spot REST 或本地 pull。`startPing @0–45` 每 20000ms 發送 `{"req_id":Date.now(),"op":"ping"}`。

### Future/linear — `monitor/bybit-future-monitor`

公共基址是 `wss://stream.bybit.com/v5/public/linear`，主題是 `orderbook.50.<symbol>`。`addBybitFutureBookSubscription @0–274` 用合約 symbol 構造主題併發送同樣的訂閱對象；OPEN 之外進入 restart。

匿名消息處理 `@0–1170` 與 Spot 使用相同的 snapshot/增量合同和 `s,u,a,b` 輸入，映射使用 `getMappedNameRate("bybit","F",s)`，發事件前以 `findMarketDataLogicalCoinsByMarketSymbol("bybit",false,s)` 查邏輯幣，每個邏輯幣收到 `{fromEx:"bybit",isSpot:false,marketSymbol:s}`。函數還含 `cts`/`ts` 差異和異常計數診斷；日誌不變成 pull 週期，也不改變簿更新。未發現 Future REST。`startPing @0–45` 每 20000ms 發送 Bybit JSON ping。

## Bitget 普通 Spot/Future — `monitor/bitget-books-monitor`

公共基址是 `wss://ws.bitget.com/v2/ws/public`。`addBitgetBooksBookSubscription @0–330` 根據參數建立 `{instType:"SPOT"|"USDT-FUTURES",channel:"books1",instId}`，以 `instType|instId` 去重；OPEN 時發送 `op:"subscribe"`、`args:[{instType,channel:"books1",instId}]`，連接打開時批量重發。raw `ObjectBoilerplate` 明確包含 `channel:"books1"`。`resolveBitgetBookSymbol @0–83` 以 `getMappedNameRate("bitget","S"|"F",rawStream)` 返回 raw stream、邏輯名、rate、是否 Future。Bitget-R/CFD 不共用此路徑。

匿名消息處理 `@0–1755` 先處理 binary 轉文字、`pong`、錯誤和訂閱回執；只接受 `action === "snapshot"` 的訂單簿消息。它讀取 `arg.instType`、`arg.instId`、`data[]`，每條 snapshot 先清空兩邊 `dMap/dList`，再以每個 `asks`/`bids` 行通過 `insertOrder` 重建；沒有 `delta` 分支。深度行 `ts` 用 `parseInt`，缺失時爲 0；Spot 發 `{fromEx:"bitget",isSpot:true}`，Future 查邏輯幣併發 `{fromEx:"bitget",isSpot:false,marketSymbol:rawStream}`。多數據包只觸發診斷摘要；模塊 root context 在 @310–314 以 `LdaSmi.Wide [1000]` 寫入 `MULTI_DATA_LOG_THROTTLE_MS`，因此同一 `instType|rawStream` 的診斷日誌最短間隔爲 1000ms，不控制簿刷新。`startPing @0–45` 每 30000ms 發送文字 `ping`。未發現 REST 或 pull 週期。

## Aster

### Future — `monitor/aster-future-monitor`

公共基址是 `wss://fstream.asterdex.com/stream?streams=`，啓動和動態加入使用小寫 symbol 加 `@depth5@100ms`。`startAsterFutureMonitor @0–826` 篩選 Aster Future 腿，`addAsterFutureBookSubscription @0–291` 維護集合；未 OPEN 時重啓，連接打開時按集合建立 combined stream。

匿名消息處理 `@0–469` 讀取 wrapper 的 `stream`/`data`，只接受 `@depth5@100ms`，從 `data.s`/`data.a`/`data.b` 取雙邊數組。首次和後續消息都用 `generateOrderBookArrary(...,{rate})` 重建 `asterFutureOrderBook[s].a/b`，沒有 Binance Spot 的 REST 快照或 `U/u` 續接校驗。時間從 `T`、`E` 或本地時間取得，首檔和 30ms 門控通過後發 `{fromEx:"aster",isSpot:false}`。`startPing @0–48` 每 60000ms 發送 WebSocket ping 並回 pong。

### Spot — `monitor/aster-spot-monitor`

公共基址是 `wss://sstream.asterdex.com/stream?streams=`，頻道後綴爲 `@depth5@100ms`。`doStartAsterSpotMonitor @0–942` 與 `addAsterSpotBookSubscription @0–290` 構造/維護 combined stream；`onMessage @0–488` 讀取 `data.s`、`data.a`、`data.b`，每條消息用 `generateOrderBookArrary` 重建雙邊簿。時間用 `T`、`E` 或本地時間；首檔和 30ms 門控通過後發 `enqueueStrategyEvent(name,{fromEx:venue,isSpot:true})`。沒有公共 REST bootstrap、序列增量校驗或本地 pull。`startPing @0–47` 間隔爲 180000ms，是連接保活而非本地行情定時器。模塊內的私有 listen-key/1620000ms 續期計時器不屬於公共訂單簿。

## 頻率、恢復和未證實項

| 模塊 | 上游公共頻道/輸入 | 本地心跳或保活 | 本地行情事件門控 | 公共 REST 訂單簿 |
|---|---|---:|---:|---|
| Binance Spot | `@depth@100ms` | 55000ms，收到 ping 回 pong | `Date.now()-emitTs > 30ms` | 有：`api/v3/depth?limit=100`，啓動/恢復快照 |
| Binance Future | `@depth5@100ms` | 60000ms，WebSocket ping/pong | 同上 | 未發現 |
| OKX Spot/Future | `books5` | 25000ms，文字 `ping` | 同上 | 未發現 |
| Bybit Spot/linear | `orderbook.50.<symbol>` | 20000ms，JSON `op:ping` | 同上 | 未發現 |
| Bitget 普通 | snapshot `data[]` | 30000ms，文字 `ping` | 同上 | 未發現 |
| Aster Future | `@depth5@100ms` | 60000ms，WebSocket ping/pong | 同上 | 未發現 |
| Aster Spot | `@depth5@100ms` | 180000ms，WebSocket ping/pong | 同上 | 未發現 |

上表中的 `@depth...100ms` 和深度數不是觀測到的交易所發佈承諾；靜態代碼只證明訂閱字符串和本地處理條件。目標模塊的 `RECONNECT_INTERVAL` 均爲 5000ms；Bitget 的 `MULTI_DATA_LOG_THROTTLE_MS` 爲 1000ms，後者只節流多數據診斷日誌。除 Binance Spot `requestDepthInfo` 外，沒有在這些公共行情模塊看到 REST 訂單簿拉取；這不排除外層產品目錄或其它模塊存在獨立 REST 請求。

## 證據文件與邊界

本章對應的反彙編輸入爲：

```text
monitor__binance-spot-monitor.txt
monitor__binance-future-monitor.txt
monitor__okx-books-monitor.txt
monitor__bybit-spot-monitor.txt
monitor__bybit-future-monitor.txt
monitor__bitget-books-monitor.txt
monitor__aster-spot-monitor.txt
monitor__aster-future-monitor.txt
utils__index.txt                 # generateOrderBookArrary / insertOrder
```

這些文件來自固定的 Astro v1.9.16 發佈包；源文件名中的 `monitor__` 只是在審計導出中把路徑分隔符替換爲雙下劃線。對象字段須以 raw dump 中的 `BOILERPLATE` 與相應函數指令聯合確認。本文沒有把交易所文檔的默認刷新頻率、當前限頻、當前可用性或未展開符號推測成發佈包行爲；也沒有把公共行情事件通知當成成交、賬戶倉位或訂單確認事實源。
