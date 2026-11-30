# Astro v1.9.16：特殊市場行情監控與報價輪詢

返回[總入口](README.md)。

本文記錄 v1.9.16 中不屬於普通 CEX Spot/Future BBO 管線的行情模塊：Hyperliquid、Lighter、Ondo Perps、Jupiter、OKX DEX、Uniswap V3、PancakeSwap V3、Binance Stock、Bitget-r、Bitget CFD 和 Gate CFD。證據來自 `monitor/*.jsc` 的 V8 反彙編、readable dump 及常量 dump；沒有啓動 Astro、連接真實賬戶或訪問上游。文中的 `函數名@偏移` 是函數內部字節碼偏移，不是源碼行號。

這是一份靜態行爲記錄。它說明模塊如何從策略配置收集標的、如何得到一檔行情、如何刷新輔助賬戶或報價以及失敗時如何重連；它不能證明幣對目錄、權限、餘額、鏈上池子、交易時段或最終成交一定可用。Backpack 的行情模塊不在本章範圍內。

## 共同行爲邊界

這些模塊都先遍歷未刪除的 `strategyConfig`，按 `buyEx`/`sellEx`、`aPairAvailable`/`bPairAvailable` 和策略類型收集自身需要的 source symbol。沒有目標時通常直接退出；有目標時再啓動自己的 WebSocket 或報價輪詢。SR/FR 會在收集時優先使用 `raname`/`rbname`，普通類型使用 `name`。不同模塊的允許策略類型仍以各自的分支爲準，不能因爲某模塊支持 Future 就把它擴展到全部 FF/FR 組合。

WS 模塊收到一幀後通常按以下順序處理：解析價格和數量，拒絕缺字段、空數組、非有限值或明顯不可交易的盤口，寫入一檔 `dMap`/`dList`，規範化事件時間，然後按模塊自己的發佈節流門禁調用行情回調併入隊。可見的 Lighter、Ondo、Binance Stock、Bitget-r 和 Gate CFD 分支使用 30ms；行情回調和策略計算屬於模塊外職責。Bitget-r 是可見的窄例外：交叉盤口會節流記錄，但靜態分支沒有同樣明確的丟棄門禁，因此不能把它描述成與 HL/Lighter/Ondo 完全相同的交叉拒絕策略。

WS 模塊各自擁有心跳、連接狀態保護和重連定時器；報價模塊使用單飛請求、錯峯間隔和失敗後的 `setTimeout` 重試。靜態 dump 中出現的 111ms 分支屬於 CRC/完整性失敗處理，會觸發額外分配和 HMAC 校驗，不能當作行情或 housekeeping 刷新週期。下表只列本章可驗證的參數：

| 模塊 | 行情來源 | 啓動/刷新節拍 | 失效處理 |
|---|---|---|---|
| Hyperliquid | `wss://api.hyperliquid.xyz/ws`；`https://api.hyperliquid.xyz/info` 做元數據/賬戶輔助請求 | WS；ping 26,000ms；連接重試 5,000ms | 未解析出的 instrument 不訂閱；無 topic 直接結束；連接斷開重連 |
| Lighter | 部署配置給出的 REST/WS；主網默認 stream 爲 `wss://mainnet.zklighter.elliot.ai/stream` | WS；ping 47,000ms；重連 5,000ms；liquidity account 26,666ms | 市場 ID 或 book 無效時不發佈；賬戶響應不符合結構時保留舊狀態/記錄失敗 |
| Ondo Perps | `wss://api.ondoperps.xyz/ws`；REST 默認 `https://api.ondoperps.xyz` | WS；ping 30,000ms；重連初始 5,000ms、最大 120,000ms | 登錄、訂閱或 book 錯誤觸發重連；無 market 清理並退出 |
| Jupiter | Jupiter Ultra quote/鏈上 RPC | 單飛 round-robin；初始 100ms，報價間隔 333ms | 非 Solana、缺 token/decimals 或 quote 無效時跳過；333ms 後重試 |
| OKX DEX | OKX DEX quote API | 單飛；初始 100ms，失敗/下一輪 999ms | 缺少憑據或無效 quote 不發佈；999ms 後重試 |
| Uniswap/Pancake V3 | 鏈上 quoter/provider | 單飛；初始 100ms、輪內 quote 間隔 200ms、下一輪 999ms | provider、decimals、fee tier 或 quote 失敗不發佈；下一輪重試 |
| Binance Stock | Equity WS public/private；exchangeInfo 輔助 REST | 實時 quote；monitor 每 1,800,000ms 調用 listen-key helper 發起 POST；報價 5,000ms 後過期 | 缺 API 憑據不啓動；RTH/tradability/status 不滿足時禁止可交易狀態 |
| Bitget-r | `wss://ws.bitget.com/v3/ws/public` | WS；ping 25,000ms；重連 5,000ms | 登錄/訂閱失敗交給重連；空 book 不發佈；交叉只節流記錄 |
| Bitget CFD | `wss://stream.bitget.com/public/v1/stream`；賬戶 REST | WS；ping 25,000ms；賬戶 26,666ms | ticker 字段無效不發佈；斷線重連並恢復訂閱 |
| Gate CFD | `wss://fx-ws.gateio.ws/v4/ws/tradfi`；賬戶/倉位 REST | WS；ping 5,000ms；重連 5,000ms；倉位緩存 55,000ms；賬戶 26,666ms | 簽名/HTTP/盤口失敗不發佈；連接關閉後清理並重連 |

## Hyperliquid

`startHLBooksMonitor@0–1948` 只爲策略配置中確實需要的 HL Spot/Future 腿收集 topic；A 腿分支明確覆蓋 `SF`、`SS`、`SR`、`FS`、`FF`、`FR`，因此 `FF` 不會被類型門禁排除；B 腿分支明確跳過 `FS`、`SS` 後再按可用名稱收集。它先把 source/mapped name 與 HL 的 coin 元數據對齊，再通過 `https://api.hyperliquid.xyz/info` 獲取現貨和線性合約信息。若某腿無法解析 instrument，該腿被跳過；最終沒有 topic 時不建立 WS。

每個目標發送：

```json
{
  "method": "subscribe",
  "subscription": {"type": "l2Book", "coin": "<resolved coin>", "fast": true}
}
```

`handleMessage@0–3118` 只把 `channel=l2Book` 的消息當作盤口；從 `data.coin`、`data.levels` 和時間字段讀取 levels，轉換爲價格/數量數組及 map，並按 coin 區分 Spot 與 Future。解析出的有限價和數量才進入當前盤口，隨後按 30ms 節流發佈。未知 coin、空/無法解析 levels 不產生行情。`startPing@0–46` 每 26,000ms 發送心跳；`reconnectWebsocket@0–178` 在連接結束後等待 5,000ms，`reStartHLBooksMonitor@0–25` 負責恢復當前目標集合，舊連接的訂閱不會作爲新連接的事實源。

該模塊還可通過同一 `info` 接口讀取賬戶相關 `userFills`/clearinghouse 狀態；首次輔助輪詢爲 5,000ms，隨後每 26,666ms。它不是 BBO 的替代來源，靜態證據沒有顯示用賬戶響應續期盤口。

## Lighter 與部署隔離

`createLighter@0–344`/`initializeLighter@0–1583` 先從動態 deployment 得到 `apiBase`、`wsUrl`、`globalPrefix` 和市場映射。主網默認 WS 常量來自部署表，表現爲 `wss://mainnet.zklighter.elliot.ai/stream`；`rh-lighter` 等標籤不能因爲共享代碼而當作同一 API 地址。監控按交易所是否爲 Lighter、對應腿是否可用及市場數據交易所是否匹配來篩選；顯式處理 `SF`、`SS`、`SR`、`FR`、`FS` 的 Spot/組合命名，`FF` 沒有被類型門禁排除，因此在兩腿均爲可用 Future 時也會進入 market-id 收集。收集後使用 `SPOT:<id>` 或 Future id 作爲內部 key。

每個 market 發送：

```json
{"type":"subscribe","channel":"order_book/<market-id>"}
```

`handleBook@0–1535` 處理 `order_book/update` 等消息，讀取 asks/bids，轉換爲統一數組/map；空盤口、不能轉換的價格或數量以及 crossed book 不進入發佈。時間優先使用 `last_updated_at`、`timestamp` 或 `ts`，並按秒/毫秒規則歸一化。連接消息、訂閱確認和服務端 ping 分別由初始化及 `handlePing@0–151` 處理；收到 ping 回 `{type:"pong"}`。`startPing@0–48` 每 47,000ms 發送客戶端 ping，`reconnectLighter@0–196` 5,000ms 後重連，恢復時重新發送當前 market 的訂閱。

Lighter 還有獨立 liquidity/account 輔助請求：`pollLiq@0–1177` 訪問部署 `apiBase + /api/v1/account`，以 API key 作爲查詢值，並在 20,000ms 請求超時內驗證 HTTP 狀態、響應 code、accounts 槽位和 positions 結構；結構不完整不覆蓋現有 liquidity。`startLiq@0–108` 以 26,666ms 週期安排輪詢。該 REST 結果是賬戶/流動性輔助事實，不是盤口補刷。

## Ondo Perps

Ondo 使用共享 WS 會話，而不是每個策略單獨開一條連接。`startOndoperpsBooksMonitor@0–438` 遍歷策略，按 `buyEx`/`sellEx`、配對可用性及類型集合收集市場；FR 買賣腿分別使用 `raname`/`rbname`，普通腿使用 `name`。可見分支包含 buy/sell 的策略類型門禁，不能從 `ondoperps` 交易函數存在就推導出 Spot 支持；`ondoperpsSpotTrade` 在下單側明確不支持現貨，書本監控也只建立 Future market。

共享實現位於 `ondoperps-ws-shared`：

1. `sendLogin@0–150` 以 `Date.now()` 拼接固定消息，使用 Ondo WS key/secret 做 HMAC-SHA256，發送 key、time、sign；`subscribeDepth@0–119` 在登錄成功後發送 `depthBooksPerps`，訂單頻道 `ordersPerps` 只在登錄後啓用。
2. `handleMessage@0–653` 解壓/解析 JSON，處理 `pong`、`loggedIn`、`subscribed` 和 `error`；depth snapshot 交給 books 回調，登錄或協議錯誤交給會話重連。
3. `handleBookSnapshot@0–446` 取 market、asks、bids 和時間，映射到 dMap/dList；空數組、非有限數或 crossed book 不發佈。時間缺失時使用當前時間，發佈仍按 30ms 節流。
4. `scheduleReconnect@0–166` 使用 5,000ms 初始延遲和 120,000ms 最大重連延遲；服務端 429 會設置限速狀態。`connect@0–204`、`ensureOndoperpsWs@0–226` 保證同一會話共享當前 market 集合，market 變更由後續訂閱處理。

## 鏈上報價監控：Jupiter、OKX DEX、Uniswap V3、PancakeSwap V3

四個模塊沒有 order-book WS；它們以當前策略腿爲輸入，向 quote 服務或鏈上 quoter 取得兩方向報價，再把報價轉換爲合成 bid/ask。`start` 函數均在沒有可用 topic/market 時退出，`update` 僅接受有限且 `ask > bid` 的結果，按 12 位小數格式化後寫入行情 map 併入隊。每個輪詢器都有單飛保護，上一輪未完成時不會再發同一市場請求；失敗由下一次定時器觸發，不會遞歸併發堆積。

### Jupiter

`startJupMonitor@0–1268` 的 buy 分支收集 Jupiter Spot 的 `SF`、`SS`、`SR` 腿，sell 分支收集 `FS`、`SS` 腿；`pollJup@0–739` 以 round-robin 逐市場請求，初始延遲 100ms，請求之間至少等待 333ms。它只接受 `chainIndex === 501`。每一輪先從 `jupCoinInfo` 和 quote token 找地址與 decimals；缺 token、缺 decimals 或 RPC 查詢 decimals 失敗時跳過該腿。

買入方向以 `quantity × referencePrice` 按 quote decimals 生成輸入量，請求 quote token→base token；賣出方向以 base quantity 按 token decimals 生成輸入量，請求 base token→quote token。`calcQuotePerBase@0–225` 只在 quote 返回可解析 `outAmount` 且數量大於零時計算；非有限、零值或 `ask <= bid` 不覆蓋舊行情。`updateJup@0–394` 將結果固定到 12 位後入隊，`pollJup` 在本輪失敗或結束後 333ms 再安排下一輪。該模塊的 quote/交易憑據屬於外部配置，靜態證據不能替其證明 Solana token 或 RPC 可用。

### OKX DEX

`startOKXDexMonitor@0–3242` 的 buy 分支收集 `SF`、`SS`、`SR` Spot 腿，sell 分支收集 `FS`、`SS` 腿。`pollOKXDex@0–625` 與 Jupiter 一樣單飛 round-robin，初始 100ms，間隔 999ms。quote 參數從 `okxdexQuote.K/S/P` 讀取；缺少這些必要字段時該腿沒有有效 quote。鏈 ID 由 coin 選擇，靜態內置支持集合可見 `1/56/42161/8453/4663/501`，但不應把這份常量當作動態目錄完整列表。

`normalizeOKXDex@0–47` 對 EVM 地址轉小寫，Solana `501` 保留原始大小寫；`calcQuotePerBase@0–225` 按 token decimals 計算正向/反向價格，`updateOKXDex@0–394` 只接受有限且 ask 高於 bid 的結果並按 12 位保存。缺 token decimals、quote API 錯誤、返回量爲零或轉換結果非法都隻影響該輪；999ms 後重試，不用上一次 quote 延長當前事件時間。

### Uniswap V3 與 PancakeSwap V3

`startUniswapv3Monitor@0–1644` 和 `startPancakeswapv3Monitor@0–1644` 的 buy 分支收集 `SF`、`SS`、`SR` Spot 腿，sell 分支收集 `FS`、`SS` 腿。兩者的 provider 按 `String(chainIndex)` 緩存（`getProvider@0–48` 的共享緩存邏輯），quote token decimals 從 token 元數據取得；缺 provider、token 或 decimals 時不發 quote。

兩者每次先按 quote/base decimals 將買入或賣出數量轉成整數，再調用 `getQuote(token, quote, chain, amount, feeTier)` 計算正向和反向結果。輪內兩方向之間使用導入的 200ms `delayMs`，整輪失敗或完成後 999ms 再調度；`poll@0–798` 的單飛邏輯避免 provider 請求重疊。Uniswap 的 fee tier 探測順序爲 `100/500/3000/10000`，Pancake 爲 `100/500/2500/10000`；沒有可用池或 quote 返回 NaN/零時，不生成 BBO。`calcQuotePerBase@0–225` 與 `update@0–394` 的共同門禁是有限數且 `ask > bid`，發佈價格固定到 12 位。provider、RPC、池子流動性和鏈最終性都未由靜態報告驗證。

## Binance Stock（`binances`）

`startBinanceSMonitor@0–326` 是交易時段與三類公共狀態的組合監控，不是普通 Binance Spot stream。它通過 `getSymbols@0–356` 取得/刷新可用股票符號，`buildPublic@0–243` 組裝：

```text
<mapped-symbol>@quote
<mapped-symbol>@tradability
<mapped-symbol>@tradingStatus
```

公共連接根爲 `wss://nbstream.binance.com/equity`，私有 order report 連接爲同一根路徑下的 `ws/<listenKey>`。`private@0–38` 及 `refreshTradability@0–425` 需要 API key/secret；缺少關鍵憑據時該模塊停止啓動公共和私有流，不能把“公共 quote 可匿名讀取”作爲本版行爲。

`handleQuote@0–505` 解析 `s/bp/ap/bs/as/E/T`（symbol、bid/ask price、bid/ask size 和事件時間），只接受有限正價格和不交叉價差；`handlePrice@0–334`、`publicMessage@0–471` 還分別更新股票可交易性和交易狀態。有效 quote 的最大年齡 5,000ms，過期後 `tradeAllowed@0–162` 返回 false。`isRth@0–178`/`rthOpen@0–54` 使用 `Intl.DateTimeFormat("en-US", {timeZone: "America/New_York", weekday: "short", hour: "2-digit", minute: "2-digit", hourCycle: "h23"})`，按 `[570,960)` 分鐘判斷常規交易時段；消息 phase 爲 `O` 或日曆狀態爲 `MARKET_OPEN` 才視爲開市。

因此可交易狀態至少同時要求：映射 symbol 已有有效 quote、quote 未超過 5,000ms、tradability 允許、trading status 允許，並滿足 RTH。`clear@0–50` 清理終態/過期緩存；`expiry@0–167` 使用 300,000ms 的終態 TTL。公共或私有連接失敗由 `reconnect@0–44` 交回 5,000ms 重連；monitor 每 1,800,000ms 調用 `getBinanceSListenKey`，helper 兩種參數分支均發起簽名 POST。`handleQuote` 只有在距離上次發佈超過 30ms 時寫入行情隊列，quote 不會因爲交易時段關閉而僞造爲零價格。

## Bitget-r（Spot 特殊賬戶）

`startBitgetRBooksMonitor@0–328` 只爲 Bitget-r Spot leg 收集 mapped source symbol。連接地址是 `wss://ws.bitget.com/v3/ws/public`。`sendLogin@0–149` 使用毫秒 timestamp、`GET /user/verify`、API key/passphrase 及 SHA-256 Base64 簽名，登錄成功（code `0`）後才發送：

```json
{"op":"subscribe","args":[
  {"instType":"SPOT","channel":"books","instId":"<symbol>"}
]}
```

`rebuild@0–354` 依據當前策略範圍重建訂閱集合；不在當前範圍的 symbol 不繼續監聽。`handleBook@0–1397` 讀取 `arg.channel === "books"` 的數據，取 asks/bids 行，轉換爲價格和數量數組，空 book 不發佈，`arg.ts` 不能解析時回退收到消息的時間；行情發佈仍按 30ms 節流。價格和數量不是由普通 Bitget books monitor 的 `books1` 字段補刷，Bitget-r 應保持獨立協議。

`startPing@0–40` 每 25,000ms 發送 ping，`reconnect@0–141` 5,000ms 後重連並重新登錄訂閱。`logCross@0–451` 對 crossed quote 做 60,000ms 節流日誌；readable 分支沒有顯示同等明確的 `return`/丟棄門禁，因此該日誌只能作爲診斷證據，不能改寫成“交叉幀一定不會進入狀態”。

## Bitget CFD（`bitgetcfd`）

`startBitgetCfdMonitor@0–621` 從當前策略收集非 Spot 的 mapped instrument，向 `wss://stream.bitget.com/public/v1/stream` 訂閱：

```json
{"op":"subscribe","args":[
  {"instType":"mt5","channel":"mt5Ticker","instId":"<instrument>"}
]}
```

`handleMessage@0–869` 只處理 `mt5Ticker` 數據。每條記錄可見字段包括 `s/instId`、`a/b`、`r/q`、`o/e` 及時間信息：a/b 形成一檔 ask/bid，r/q/source symbol 等進入歸一化的產品元數據，o/e 用於 close-only 等狀態。價格、quote rate 或必要 source 字段缺失、非有限、空值或 ask/bid 不可構成有效盤口時不發佈；有效消息距離上次發佈超過 30ms 才入隊。

該模塊沒有 REST BBO fallback。`refreshAccount@0–62`/`refreshAccount@0–25` 訪問 `/api/v3/cfd/account/fund-detail` 作爲賬戶輔助刷新，週期 26,666ms；`send@0–99` 只負責 WS 控制幀。`startPing` 每 25,000ms 維護心跳，`reconnect@0–36` 在關閉後 5,000ms 重建連接和訂閱；`stop@0–258` 清理 timer、socket 與訂閱。賬戶失敗不會將無效資金響應轉換成盤口，WS 行情和賬戶輔助失敗是分開的。

## Gate TradFi CFD（`gatecfd`）

### 訂閱範圍與認證

`collectTopics@0–504` 先過濾未刪除策略和配對可用性，再按 `buyEx`/`sellEx` 是否爲 `gatecfd` 收集 source symbol。buy 分支遇到 `SF`、`SR`、`SS` 時跳過收集，sell 分支遇到 `FS`、`SS` 時跳過收集；這些分支是 Spot 腿排除條件，而不是“允許類型”列表。因此 Gate CFD 的 Future 腿（包括 `FF`，以及由通用分支處理的 `FR`）可被收集；只有對應交易所、可用性和命名條件同時滿足纔會加入。SR/FR 使用 `raname`/`rbname`，其餘使用 `name`，並通過 `getGateCfdSourceNameRate` 轉換爲 Gate TradFi symbol 與 rate。Set 去重後才發送 topic；沒有目標時直接退出。

連接爲 `wss://fx-ws.gateio.ws/v4/ws/tradfi`，REST 根爲 `https://api.gateio.ws`。`signedWsAuth@0–108` 以 query channel/event/time 生成 HMAC-SHA512 簽名，WS auth payload 使用 `{method:"api_key", KEY: API_KEY, SIGN: hex}`。該簽名只存在於認證控制幀，靜態報告不記錄任何真實 secret 或簽名值。

### 賬戶、倉位和 book

`doStartGateCfdMonitor@0–549` 啓動前請求：

```text
GET /api/v4/tradfi/users/assets
GET /api/v4/tradfi/positions
```

`getGateCfdAssets@0–431`、`getGateCfdPositions@0–459` 解析資金和倉位，`refreshGateCfdAccount@0–198` 每 26,666ms 刷新賬戶，`refreshGateCfdPositions@0–257` 使用倉位快照。倉位緩存有效期 55,000ms；`findCachedGateCfdClosePositions@0–348` 優先在有效緩存內尋找可平倉 position，緩存缺失/過期時才走 `findGateCfdClosePositions@0–96`。`normalizeGateCfdPosition@0–280`、`formatGateCfdPositions@0–208` 和 `replaceGateCfdPositions@0–170` 負責統一結構；HTTP 錯誤或不完整數組不會僞造空倉位覆蓋舊事實。

WS 打開後 `onopen` 先發帶秒級 `time` 的 ping，再爲每個去重 topic 發送：

```json
{
  "time": 0,
  "channel": "tradfi.order_book",
  "auth": {"method":"api_key","KEY":"...","SIGN":"..."},
  "event": "subscribe",
  "payload": ["<topic>"]
}
```

`handleBook@0–500` 處理 `tradfi.order_book`，從上游 ask/bid 字段取價格、以無限數量表示該模塊的一檔 CFD 深度，映射 source symbol，並保留 quote rate、source symbol 等輔助字段。價格非有限、非正、空消息或 ask/bid 交叉時不發佈。時間字段歸一化失敗則使用當前時間；有效 BBO 超過 30ms 才進入回調/隊列。其他 `orders`、`position`、`balance` 消息只更新對應輔助狀態，不能當作行情幀。

`startPing@0–48` 每 5,000ms 發 ping；`reconnectWebsocket@0–178` 斷線後 5,000ms 重連，`cleanup@0–91` 清除 socket、timer 和 pending 狀態。`handleOrder@0–1057`、`findMatching@0–736` 處理訂單/倉位側消息，屬於賬戶與 CFD 成交輔助，不改變 order book 的單獨有效性。

## 靜態結論與驗證邊界

本章能固定的事實是：HL/Lighter/Ondo 以 WS order book 爲主，鏈上四模塊以定時 quote 爲主，Binance Stock 將 quote、tradability、tradingStatus 和 RTH 組合成可交易狀態，Bitget-r/兩個 CFD 各有獨立字段和心跳；已列 WS 斷線定時器使用 5,000ms，鏈上 quote 失敗按本模塊間隔重試。它不能固定以下運行事實：動態 instrument/market 目錄是否完整、API key 是否具有對應權限、鏈上 provider 或池子是否有流動性、Gate/Bitget CFD 的字段是否隨上游版本改變，以及本地時鐘、網絡、RPC 最終性和真實成交順序。

證據文件爲：

* `/tmp/astro-v1.9.16-report/monitor__hl-books-monitor.txt`、`monitor__lighter-books-monitor.txt`、`monitor__ondoperps-books-monitor.txt`、`monitor__ondoperps-ws-shared.txt`；
* `/tmp/astro-v1.9.16-report/monitor__jup-monitor.txt`、`monitor__okxdex-monitor.txt`、`monitor__uniswapv3-monitor.txt`、`monitor__pancakeswapv3-monitor.txt`；
* `/tmp/astro-v1.9.16-report/monitor__binance-s-monitor.txt`、`monitor__bitget-r-books-monitor.txt`、`monitor__bitget-cfd-monitor.txt`、`monitor__gate-cfd-monitor.txt`；
* 對應的 `*.constants.readable.txt` 與 `constants.txt`。
