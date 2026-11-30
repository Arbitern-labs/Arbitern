# Astro v1.9.16 其他 CEX 行情監控靜態審計

返回[本批報告入口](README.md)。

本文記錄發佈包 `SourceCode/astro/releases/v1.9.16/extracted/astro-core/src/` 中 Gate 普通 Spot/Future/Delivery、Gate CrossEx、HTX Spot/Future、MEXC Spot/Future、KuCoin Spot/Future 與 Backpack 的行情監控實現。證據爲本批 v1.9.16 `.jsc` 的 V8 readable/raw dump、常量及對象字面量；沒有啓動這些模塊、訪問賬戶或連接交易所。文中的 `@N` 是函數內字節碼偏移，不是 dump 文件行號。

## 共同觀察

各監控器先從 `strategyConfig` 過濾已刪除策略，並按產品類型、`aPairAvailable`/`bPairAvailable` 與交易所名稱收集幣種；SR/FR 還會按 `raname`/`rbname` 選擇不同標的。收到行情後，模塊維護每幣對獨立的 bid/ask `Map` 與排序數組，通常複用 `insertOrder` 和 `generateOrderBookArrary`；兩側沒有有效首檔，或首檔出現 `bid >= ask`，就記錄錯誤並關閉當前 WS 觸發重連。事件時間使用上游時間字段，沒有時回退本地 `Date.now()`；行情事件通常由 30ms 節流窗口發給策略隊列。

這些模塊的“有效”主要是非空、非交叉和序號/快照銜接檢查。除 MEXC Future 的 gap 補拉外，未看到統一的 REST 週期 BBO 刷新或獨立報價 TTL；沒有新消息時，已存盤口不會僅因時間經過而失效。`futureUnit`、KuCoin 的 `coinMinUnit` 和交易對換算屬於行情歸一化的一部分，不能把原始交易所數量直接當作統一數量。

## Gate 普通 Spot

模塊連接 `wss://api.gateio.ws/ws/v4/spot`（基礎 URL 在模塊常量中爲 `wss://api.gateio.ws/ws/v4/`），按幣種維護 `spot.book_ticker` 訂閱；邏輯 `COINUSDT` 改成 Gate 的 `COIN_USDT`。重連退避爲 5 秒。公開訂閱使用 `event=subscribe`、`channel=spot.book_ticker`、`time=floor(Date.now()/1000)` 和所需幣對 payload；賬戶存在 Gate 腿時另發 `spot.orders` 私有訂閱，認證是 HMAC-SHA512，簽名原文爲 `channel=spot.orders&event=subscribe&time=...`。

行情消息讀取 `result.s/a/A/b/B`。`a`/`b` 缺失或價格不能解析爲數字時丟棄；價格乘 `getMappedNameRate(gate, S)` 返回的 rate，數量 `A/B` 除以同一 rate。每次更新清空該幣對兩側深度，只寫入一個 ask 和一個 bid，隨後檢查非空及 `bid < ask`，以 `result.t` 或本地時間生成事件。模塊保存每幣對上次發出時間，只有超過 30ms 才入隊；沒有 REST 快照、REST BBO 兜底或 TTL。Gate `spot.pong` 和訂閱 ACK 只作控制/日誌消息，不能當作盤口。

## Gate 普通 Future 與 Delivery

Perpetual Future 使用 `wss://fx-ws.gateio.ws/v4/ws/usdt`，Delivery 使用 `wss://fx-ws.gateio.ws/v4/ws/delivery/usdt`，兩者獨立維護連接、訂閱和盤口。Future 的公開頻道爲 `futures.book_ticker`，payload 是 Gate 的 `subscribedTopics`；Delivery 訂閱 `futures.order_book` 並按 contract 收到完整 `asks/bids`。兩條路徑的重連間隔都是 5 秒。Future 每 55 秒發送 JSON `{ "time": floor(Date.now()/1000), "channel":"futures.ping" }`；Delivery 每 25 秒發送同樣帶 futures.ping channel 的 JSON ping。`futures.pong`、訂閱 ACK 和私有消息不進入公共盤口。

Future ticker 讀取 `{s,a,A,b,B}`，Delivery order book 讀取 `{contract,asks,bids,t}`。缺少或無法解析的首檔被丟棄；盤口按 ticker/contract 全量替換，Gate `_USDT` 形式歸一爲統一邏輯幣名。Future 價格與數量同時按映射 rate 處理：價格乘 rate、數量除 rate；隨後從全局 `futureUnit` 取合約單位。幣種單位缺失時先安排約 10 秒後的 unit 重試，隨後才允許建立/更新統一盤口。Delivery 使用相同的 future-unit 歸一化，但只接收 Gate Delivery leg。兩條路徑均檢查非空及 `bid < ask`，使用上游 `t` 或本地時間並以 30ms 窗口發出。

Future 還訂閱簽名的 `futures.positions` 與 `futures.orders`；Delivery 複用對應 private futures positions/orders 和 liquidation 更新。它們用於賬戶/風險狀態及訂單事件，不是公共 BBO 成功條件。兩個公共路徑都沒有 REST snapshot、序號 gap 修復或報價 TTL。

## Gate CrossEx

CrossEx 公共行情連接 `wss://api.gateio.ws/ws/crossex/public`，重連間隔爲 5 秒，使用原生 WebSocket ping，每 25 秒發送一次。訂閱按 `toGateCrossExSymbol` 爲所需現貨/合約腿生成 `ticker` channel；desired topic 變化時同步 unsubscribe/subscribe。該模塊不以 Gate 普通 REST BBO 或快照補充 CrossEx 行情。

消息可能是文本或 binary，先以 `arrayBufferToString` 轉成 JSON。只處理 `event=update`；`result.s` 標識 ticker，條目中的 `ap/as/bp/bs` 分別爲 ask price/size 與 bid price/size。根據映射後的 ticker 將數據寫入獨立 Spot/Future book，拒絕缺失、非正數或交叉首檔，時間優先使用 `time_ms`，否則使用本地時間。每個邏輯幣對只保留最新 top level，並按約 30ms 節流發送。沒有 REST snapshot、增量序號校驗或 TTL；私有 CrossEx 監控另行處理賬戶/訂單，不應當作公共盤口確認。

## HTX Spot

連接 `wss://api.huobi.pro/feed`，對選定 HTX Spot/SR/FS legs 訂閱 `market.<lowercase-symbol>.mbp.refresh.5`。每 60 秒發送 JSON `{ "ping": Date.now() }`；收到 `ping` 回 `{ "pong": value }`，`pong` 被忽略，訂閱 ACK 只記錄狀態。消息是壓縮二進制，先解壓再 JSON 解析。

僅處理 channel 以 `mbp.refresh.5` 結尾的消息；解析 channel 中的 symbol、`asks`、`bids`，通過 `generateOrderBookArrary` 全量替換盤口，拒絕空側或交叉首檔。時間使用消息 `ts`，沒有時回退本地時間；再以 30ms 節流入隊。未見 REST depth snapshot、增量續接、週期刷新或 TTL。Future 與 Spot 的連接、訂閱集合和重連狀態相互獨立。

## HTX Future

連接 `wss://api.hbdm.com/linear-swap-ws`，訂閱 `market.<symbol>.depth.step6`，其中邏輯 `COINUSDT` 轉爲 HTX 的 `COIN-USDT`。心跳、壓縮消息處理、ping/pong、ACK、全量深度替換、空/交叉拒絕、時間回退和 30ms 節流與 HTX Spot 相同。該監控器沒有 REST snapshot 或增量 gap 恢復，只有連接錯誤觸發 5 秒退避重連；也沒有獨立盤口 TTL。

## MEXC Spot

連接 `wss://wbs-api.mexc.com/ws`，按最多 30 個幣種建立連接，topics 爲 `spot@public.aggre.bookTicker.v3.api.pb@10ms@<UPPER symbol>`；open 時發送 `{method:"SUBSCRIPTION",params:coinsDepth}`。每 15 秒發送 `{method:"PING"}` 作爲心跳。收到的數據可能是 Buffer、gzip 或 JSON；gzip magic `1f 8b` 先 gunzip，否則按 JSON 解析，非 JSON 的 protobuf 使用 `AggreBookTicker.decode/toObject`。

統一字段爲 `askPrice/bidPrice/askQuantity/bidQuantity/symbol/sendtime`（也兼容 `sendTime`）。每條消息全量替換該幣對的兩側 top level，拒絕空、非數字或交叉盤口；事件時間解析 `sendtime/sendTime`，否則爲本地時間，並按 30ms 節流發送。該路徑沒有 REST 快照、序號 gap 檢查或 TTL。重連時重新按當前 coinsDepth 建立公開訂閱；未看到私有行情依賴。

## MEXC Future

連接 `wss://contract.mexc.com/edge`，每 15 秒發送 `{method:"ping"}`。open 後爲每個邏輯 `COINUSDT` 發送 `{method:"sub.depth",param:{symbol:"COIN_USDT"}}` 的 depth 訂閱；處理 `pong`、`rs.sub.depth` ACK 和 `push.depth`。`push.personal.liquidate.risk` 被忽略，不參與公共盤口。

該模塊同時使用 REST 快照和提交序列補拉：初始快照爲 `GET https://api.mexc.com/api/v1/contract/depth/<symbol>?limit=1000`，要求 HTTP 200、`data.success` 和 `data.data.data`；出現 gap 時請求 `GET https://api.mexc.com/api/v1/contract/depth_commits/<symbol>/1000`，僅按本地序號之後的連續提交應用。每個 symbol 保存 session id，斷線/重連清理 session 與 depth state，防止舊 WS 幀寫入新連接。

`push.depth` 讀取 `data.symbol`、begin/end sequence 和 bids/asks。未初始化時只接受匹配當前 session 的 snapshot；結束序號小於等於本地序號的幀丟棄；若 gap 可由 commits 連續補齊則逐批應用，否則清理並重連。應用後檢查 top level 非空、價格數量有效且不交叉，以本地時間和 30ms 節流發送。除 gap/reconnect 清理外，沒有 TTL 或週期 REST 刷新；REST 僅在初始化和發現序號缺口時使用。

## KuCoin Spot

公共 WS endpoint 由 `getKucoinProBulletPrivate` 返回的 token/instance server 組成，實際連接爲 `wss://wsapi-push.kucoin.com?token=...`；重連間隔爲 5 秒。訂閱 topic 使用大寫幣名並把 `USDT` 改成 `-USDT`，發送 `/market/level2:<symbol>`（模塊同時發送帶逗號 topic 列表的第二個訂閱 id）。WS ping interval 爲 18 秒；execution WS 與行情 WS 分開，本節只記錄行情連接。

對符合策略範圍的 Spot/SR legs，先併發執行 `GET https://api.kucoin.com/api/v1/market/orderbook/level2_100?symbol=<COIN-USDT>`。要求響應 `code === "200000"` 和 data，保存 snapshot `sequence/asks/bids`。收到 `subject === "trade.l2update"` 後按 `sequenceStart/sequenceEnd`、symbol 和 `changes` 應用 asks/bids；首次消息從 snapshot sequence 建立本地 book，並以 `generateOrderBookArrary` 生成排序數組。若本地 id 大於等於新消息起始序號，記錄 bad order id 並關閉重連；正常消息寫入 `sequenceEnd`。更新後拒絕空側或 `bid >= ask`，時間使用消息 `time` 或本地時間並以 30ms 節流發送。未見後續 REST snapshot 週期刷新、完整 gap replay 或 TTL；cleanup 會清除 book、snapshot、sequence 和賬戶緩存。

## KuCoin Future

KuCoin Future 先從 `getKucoinFutureBulletPrivate` 獲取 token/endpoint，連接 `wss://wsapi-push.kucoin.com?token=...&connectId=kc-<Date.now()>`，重連間隔爲 5 秒。公共 topic 爲 `/contractMarket/level2:<topics>`；私有訂閱還包括 `/contractAccount/wallet` 與 `/contract/positionAll`。行情和 execution/賬戶連接狀態獨立。`pingIntervalMs` 與 execution ping interval 初始爲 18 秒，ping JSON 爲 `{id: Date.now().toString(), type:"ping"}`；welcome/pong/ack/error 僅作控制消息。

對 KuCoin Future 相關腿併發請求 `GET https://api-futures.kucoin.com/api/v1/level2/depth100?symbol=<COINUSDTM>`，要求 `code === "200000"`、data 存在且 snapshot sequence 不落後於本地需要的序號；失敗或序號不足安排 1 秒 retry。`extractSymbol` 從 topic 的冒號後取 symbol，並把 `USDTM` 歸一爲 `USDT`。僅處理 `subject === "level2"`；`change` 的 `price,size,side` 文本被拆開，buy 寫 bid、sell 寫 ask，數量乘 `coinMinUnit`。首次以 snapshot sequence/asks/bids 建 book，後續按消息 sequence 更新 id；本地 id 大於等於新消息 sequence 時視爲 bad order id 並關閉重連，而非靜默跳過。更新後要求兩側非空且 `bid < ask`，使用 `timestamp` 或本地時間並按 30ms 節流發送。未看到完整 gap replay 或行情 TTL；cleanup 清空 snapshot、緩存、sequence 和書。

## Backpack（內部標識 `bp`）

連接 `wss://ws.backpack.exchange`，重連間隔爲 5 秒；open 時以 `{method:"SUBSCRIBE",params:topics}` 發送公共訂閱。topic 由 `depth.` 加原生 symbol 構成：Spot 將邏輯 `USDT` 改爲 `_USDC`，Future 改爲 `_USDC_PERP`。模塊未設置獨立 outbound ping interval；收到 WS `ping` 時調用 `pong` 回應。啓動前要求 API key/secret，並通過 `getBpWallet` 讀取 `netEquityAvailable` 寫入 USDT 賬戶；隨後另發籤名的 `account.orderUpdate` 訂閱，賬戶消息不作爲公共 BBO。

公共初始化按當前 strategy legs 選擇併發 REST 快照 `GET https://api.backpack.exchange/api/v1/depth?symbol=<native symbol>`：買入/賣出和 SF/SS/FR/FS 等分支分別選擇 `_USDC` 或 `_USDC_PERP`，結果保存 `lastUpdateId`、asks、bids。WS 消息讀取 `data.U/data.u/data.s` 及 `data.a/data.b`，將 `_USDC_PERP` 映射到 `F-<coin>USDT`、`_USDC` 映射到 `S-<coin>USDT`，首次用 snapshot 構造 book，後續調用 `insertOrder` 應用增量；若 `current id >= U`，記錄 bad order id 並關閉重連。兩側爲空或首檔 `bid >= ask` 時同樣關閉並清理。時間優先 `T`/`E`，否則本地時間；有效更新按 30ms 節流發出。快照請求失敗會關閉 WS 觸發約 1 秒的 retry；cleanup 清除兩套 book、snapshot、sequence 和錢包緩存。沒有持續 REST 刷新、完整 gap replay 或 TTL。

## 靜態結論與邊界

- 這些舊模塊普遍把“收到並通過本地 BBO 檢查”作爲策略事件輸入；訂閱 ACK、pong、錢包結果和私有 order update 都不是盤口事實。KuCoin/Backpack 的 snapshot sequence 只解決啓動銜接和明顯亂序，不能推出已實現完整增量連續性。
- MEXC Future 是本組唯一明確實現 REST commits gap 補拉的路徑；其餘路徑在 bad order、無效盤口或連接錯誤時關閉並重連，通常清除內存盤口後等待新的初始化。
- Gate Future/Delivery、KuCoin Future 和 Backpack 會把交易所合約單位或快照數量轉換爲統一數量；Gate Spot、HTX Spot、MEXC Spot 與 KuCoin Spot 的數量語義不同，不能只按 venue 名稱複用數量公式。
- 本組未觀察到統一行情 TTL。沒有新 WS 消息時，舊盤口可能繼續留在模塊 map；這與 arbitern 當前 Store 的接收時間 TTL 和 WS 單一來源合同是不同語義。
- 文中描述僅來自 v1.9.16 靜態反彙編和對象常量，沒有聯網驗證當前交易所 endpoint、動態 symbol 清單、權限、壓縮/二進制邊界、斷線時序或真實 BBO。本文不構成 arbitern 的生產行情契約，也沒有授權把 Astro 的 REST snapshot、私有訂閱、無 TTL 或重連行爲移植到本倉庫。

複覈模塊爲本章各 monitor；固定哈希見[程序清單](program-inventory.json)，重建 raw/readable 的命令見[證據說明](evidence.md)。訂閱/心跳的固定 method/channel/fromEx/isSpot 字段已與展開後的 raw 對象常量複覈。
