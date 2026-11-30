# Astro v1.9.16 賬戶與私有流靜態審計

返回[總入口](README.md)。

本文只描述發佈包 `astro-core/src` 中賬戶、私有訂單、賬戶倉位、ADL/強平及其共享生命週期模塊。證據是本次 v1.9.16 的 readable/raw dump；沒有啓動發佈包、連接交易所、調用真實賬戶或讀取密鑰。文中的 `@0` 表示已定位到函數入口；本批 readable dump 的行號不能當作字節碼偏移，因此不再把 readable 行號寫成偏移。賬戶 monitor 中出現的 API key、secret、passphrase、簽名或 token 只按用途記錄，不復制值。

正常交易請求、訂單 ACK 與重發背景見[核心 CEX](venues-core-cex.md)、[其他 CEX](venues-other-cex.md)和[持久化與賬務](persistence-and-accounting.md)。本章只記錄私有流如何把外部事實送回內存、賬務和異常處理；賬戶查詢路由、UI 展示及 `server/src` 的行情/費率緩存不屬於交易運行時的私有流消費者。

## 1. 運行時邊界與活動入口

這些模塊不是一個統一的賬戶協議。部分模塊啓動時調用 REST 建立錢包、倉位或訂單輔助狀態，部分模塊只建立訂單私有流，部分模塊把賬戶流嵌在行情 books monitor 中；不能把所有 venue 概括爲“先 REST 全量快照、再 WS 增量”。連接關閉或錯誤通常清理本模塊 timer、Map 和 socket，再按模塊的 `RECONNECT_INTERVAL` 安排重連。`start...IfNotConnected` 一類入口會檢查 starting、readyState 或已有連接，避免併發打開同一私有流。

下表列出 dump 中有導出且由服務裝配、交易模塊或共享 books monitor 使用的入口。函數名後的 `@0` 是函數入口，不表示 readable 文件行號。

| 模塊 | 活動入口和職責 | 私有協議、REST 或共享狀態 | dump 明確的週期/重連事實 |
|---|---|---|---|
| `aster-account-monitor` | `startAsterAccountMonitorIfNotConnected @0`；wallet、position、rank/risk 和訂單事件 | `wss://fstream.asterdex.com/pm/ws/`；Binance 風格 Future listen key，另取 wallet、position risk、position rank | module `RECONNECT_INTERVAL=5000ms`；listen key `1620000ms`；risk `26666ms`；ping `180000ms` |
| `binance-account-monitor` | start/restart 入口；Future wallet、position、訂單和共享 PAPI expired 回調 | `wss://fstream.binance.com/pm/ws/`；Future listen key、wallet、position/rank REST | `RECONNECT_INTERVAL=5000ms`；listen key `1620000ms`；risk `26666ms`；ping `180000ms` |
| `bybit-account-monitor` | start 入口；wallet、linear position、order、execution | `wss://stream.bybit.com/v5/private`；wallet 和 linear position REST | `RECONNECT_INTERVAL=5000ms`；JSON ping `20000ms`；risk/liq `26666ms` |
| `bitget-account-monitor` | spot/future/position account；margin max-borrowable helper | 默認 `wss://ws.bitget.com/v2/ws/private`，另有統一賬戶路徑；wallet、positions、rank、margin REST | `RECONNECT_INTERVAL=5000ms`；ping `30000ms`；liq/risk `26666ms`；margin cache `2222ms` |
| `gate-account-monitor` | `start... @0`；Unified wallet、future wallet、position/order 事件 | `wss://ws.gateio.ws/v4/ws/unified`；spot wallet、future position REST | `RECONNECT_INTERVAL=5000ms`；module ping `55000ms`；risk `26666ms`；延遲 wallet query `8666ms` |
| `gate-crossex-private-monitor` | private start；forced order、order、position、ADL rank | `wss://api.gateio.ws/ws/crossex`；按 `GATE_CROSSEX_EXCHANGES` 訂閱 | `RECONNECT_INTERVAL=5000ms`；ping `25000ms`；本 dump 未確認啓動前 REST 全量快照 |
| `okx-account-monitor` | spot/future wallet、position、orders、margin helper | `wss://ws.okx.com:8443/ws/v5/private`；spot wallet、future position REST | `RECONNECT_INTERVAL=5000ms`；ping `25000ms`；max-loan `2222ms`；risk `26666ms` |
| `htx-spot-order-monitor` | order/fill/cancellation confirmation、fee correction | `wss://api.huobi.pro/ws/v2`；成交費率缺失時排隊調用 `getHtxSpotOrderMatchResults` | `RECONNECT_INTERVAL=5000ms`；fee queue `FEE_FETCH_INTERVAL_MS=500ms`；ping `60000ms` |
| `htx-future-order-monitor` | future position/order notification、liq/ADL 分支 | `wss://api.hbdm.com/ws/v5/notification`；啓動使用 `getHtxFuturePositions` | `RECONNECT_INTERVAL=5000ms`；ping `60000ms`；risk/liq `26666ms` |
| `mexc-spot-order-monitor` | protobuf private order、partial/terminal fill | `wss://wbs-api.mexc.com/ws`；`POST https://api.mexc.com/api/v3/userDataStream` 創建/續期 key | `RECONNECT_INTERVAL=5000ms`；key renewal `3300000ms`；ping `15000ms` |
| `mexc-future-order-monitor` | `push.personal.order` 私有訂單確認 | `wss://contract.mexc.com/edge`；無獨立錢包/倉位快照流 | `RECONNECT_INTERVAL=5000ms`；ping `15000ms` |
| `binance-s-monitor` | `startPrivateMonitor @0` 嵌在公共 S monitor；execution report | `getBinanceSListenKey` 創建/續期均簽名 POST `https://api.binance.com/sapi/v1/equity/listenKey`（`binanceSRequest`）；私有 URL 與公共 books 共模塊 | `RECONNECT_INTERVAL_MS=5000ms`；listen-key POST續期 `1800000ms`；其他 books expiry 常量 `300000ms` |
| `binance-spot-monitor` | 普通 spot、PAPI、isolated margin user data 與訂單簿共模塊 | combined stream、WS API；PAPI `/papi/v1/listenKey`；isolated `/sapi/v1/userListenToken` 與 `/sapi/v1/margin/isolated/account?` | `RECONNECT_INTERVAL=5000ms`；PAPI refresh `1800000ms`；isolated refresh buffer `300000ms`；socket ping `55000ms` |
| `hl-books-monitor` | books monitor 內嵌 user fills/order updates、賬戶狀態和清算輪詢 | `wss://api.hyperliquid.xyz/ws`；`POST https://api.hyperliquid.xyz/info` `clearinghouseState` | `RECONNECT_INTERVAL=5000ms`；初次/重連延遲 `5000ms`；liq poll `26666ms`；ping `26000ms` |
| `lighter-order-monitor` | `startLighterOrderMonitor @0`；賬戶 orders/trades 私有流 | 認證 account WS；account index、auth token；account REST 使用 `${apiBase}/api/v1/account?by=l1_address&value=` | `RECONNECT_INTERVAL=5000ms`；finalized-order TTL `600000ms`；seen-trade cap `20000`；ping `47000ms` |
| `ondoperps-order-monitor` | `startOndoperpsOrderMonitor @0`；僅確認 fully filled Ondo Perps 訂單 | 只對可用且一腿爲 `ondoperps` 的 pair 調 shared `ensureOndoperpsWs`；API key/secret 由 shared socket 使用 | shared ping `30000ms`；base reconnect `5000ms`，指數重連 capped at `120000ms` |
| `kucoin-spot-monitor` | public books 加 private execution WS；order/fill/account balance | REST `https://api.kucoin.com/api/v1/market/orderbook/level2_100?symbol=`；private `wss://wsapi-push.kucoin.com?token=` | module/execution reconnect literal `5000ms`；公共/private ping interval 來自各自 `pingInterval`/`pingIntervalExecution`；本表不把不同 socket 合併爲一個週期 |
| `kucoin-future-monitor` | public futures books、private execution、position liquidation/ADL | REST `https://api-futures.kucoin.com/api/v1/level2/depth100?symbol=`；private `wss://wsapi-push.kucoin.com?token=` | reconnect literal `5000ms`；position risk refresh `26666ms`；public/private ping interval 分開配置 |
| `bp-books-monitor` | public books 與賬戶訂單流共 socket；order/fill confirmation | `wss://ws.backpack.exchange`；REST `https://api.backpack.exchange/api/v1/depth?symbol=` | `RECONNECT_INTERVAL=5000ms`；收到 ping 直接回 pong；未見獨立 ping timer |

上述入口的“活動”表示 dump 中有調用/導出或由共享 monitor 裝配，不能推導每個配置在運行時都啓用。HTX/MEXC 的兩個訂單 monitor 是訂單確認職責，不應誤稱爲完整錢包 monitor；HL、KuCoin 和 Backpack 的私有執行流分別嵌在 books/execution monitor 中。

## 2. 錢包、倉位和風險基線

### 2.1 Aster、Binance Future、Bybit

Aster 與 Binance Future 使用 Binance 風格 Future listen key。Aster 啓動路徑並行讀取 wallet、position risk 和 ADL rank，並將 position risk 寫入 `asterPositionAccount`；Binance 對應更新 `binanceFutureAccount`、`binancePositionAccount` 及全局 MMR。`riskLevelChange` 中的風險比按代碼的倒數邏輯寫入 MMR，缺失值存在 `0.0001` fallback。兩者都識別 `positionAmt`、`positionSide`（`BOTH|LONG|SHORT`）、mark/liquidation price 和 ADL rank；Aster 還處理 `ACCOUNT_CONFIG_UPDATE`、`ORDER_TRADE_UPDATE`、`ACCOUNT_UPDATE`。

Aster 的 `positionAmt` 是原生合約數量，方向鍵可形成 `symbol-SHORT` 等鍵，再通過 `updateExchangeLiq` 寫統一清算價。Binance Future 使用相同方向語義，並經 `futureLogicalName`/rate 映射邏輯數量。這裏能確認的是原始字段讀取和映射寫入；該發佈包是 JavaScript，金額/數量在這些路徑中以 JS Number 運算，不能據此宣稱定點類型，也不能把賬戶緩存當作交易所永久權威持倉。

Bybit 初始 wallet/linear position 與後續 `wallet`、`position.linear` 事件分別讀取可用餘額、總餘額、MMR 字段，以及 size、side、positionIdx、liqPrice、markPrice、adlRankIndicator。私有登錄後訂閱 `wallet`、`position.linear`、`order`、`execution.linear`；`creationTime`/last-update guard 拒絕較舊 wallet/position。`BustTrade` 路由到 `dealLIQ`，`AdlTrade` 路由到 `dealADL`；缺少有效 `liqPrice` 不被靜態審計推斷爲已清算。

### 2.2 Bitget、Gate、OKX

Bitget 的啓動 REST 讀取 spot/future wallet、positions、position rank 及 margin coin。spot available/equity 經 source rate 歸一化；future 賬戶使用 equity、imr、mgnRatio、isolatedMaxAvailable 等字段，UTA 的 `effEquity-imr` 寫 future wallet，`mgnRatio` 更新全局 MMR。非統一賬戶訂閱 snapshot/fill/order 與 margin channels，統一賬戶訂閱 UTA account/fill/orders。訂單和 fill 使用 orderId、execId、instId、category、status、tradeSide、holdSide、execQty、execPrice、execTime、updatedTime；已登記數量合併後再更新訂單/倉位，避免重複計入。

Gate Unified 連接後以 HMAC-SHA512 訂閱 `unified.assets` 和 `unified.asset_detail`。`asset_detail.result.dts` 的幣種 amount 按映射 rate 更新 `gateWalletAccount`，future USDT 資產更新 `gateFutureWalletAccount`；風險來自 `R/100` 或 `total_maintenance_margin_rate` 的倒數，缺失值有 `0.0001` fallback。position 的 contract、size、liq_price、mark_price、adl_ranking 保留 Gate 合約 unit 語義，經 `futureUnit`/映射層使用。

Gate CrossEx 是獨立於 Unified map 的 `wss://api.gateio.ws/ws/crossex` 協議。登錄後按 `GATE_CROSSEX_EXCHANGES` 訂閱，order 字段含 order id、client id、status、finish_as、size、price、contract，position 字段含 maintenance rate/margin、margin balance、size、entry、liq、mark；ADL rank 是獨立消息。forced order 的 status/finish reason 分到 `dealLIQ` 或 `dealADL`。當前 dump 沒有確認啓動前 REST 全量 wallet/position snapshot，因此不能套用 Unified 的基線敘述。

OKX 讀取 `getOKXSpotWallet` 與 `getOKXFuturePosition`。spot 使用 `adjEq`、`imr`、`mgnRatio`、`totalEq` 和 detail 的 `ccy`、`cashBal`、`availBal`；future position 使用 `pos`、`posSide`、`liqPx`、`markPx`、`adl`、`uTime`、`instId`、`mgnMode`，並通過 `updateExchangeLiq` 維護清算價。私有登錄後訂閱 `balance_and_position`、`orders`；訂單終態檢查 `clOrdId`、`state=filled`、`fillSz`、`fillPx`、`fillFee`、`feeCcy`、`posSide`、`side`、`uTime`。max-loan/auto-loan helper 是 margin 緩存，不是成交事實。

## 3. HTX、MEXC、Binance S 和 Binance Spot

HTX Spot 的認證流訂閱 `orders#*`。trade event 讀取 client id、HTX order id、filled amount/price、fee/currency；fee 不完整時把 order id/client id 放入隊列，由 `FEE_FETCH_INTERVAL_MS=500ms` 的 timer 調 `getHtxSpotOrderMatchResults`。取消事件由 cancellation handler 處理。HTX Future 連接 `wss://api.hbdm.com/ws/v5/notification`，啓動使用 `getHtxFuturePositions`，notification 分倉位和訂單並把強平/ADL 字段送 `dealLIQ`/`dealADL`；其 risk/liq timer 爲 `26666ms`，heartbeat 爲 `60000ms`。

MEXC Spot 創建/續期 listen key 的 REST 是簽名 `POST https://api.mexc.com/api/v3/userDataStream`，WS 爲 `wss://wbs-api.mexc.com/ws`，私有 order 用 `mexc-spot-v3-private-orders.proto` 解碼。symbol、clientId、id、status、quantity、cumulativeQuantity、avgPrice、commission、commissionAsset 進入 terminal/partial fill 邏輯；累計量差用於 `reconcilePartialFill`，fee REST 不可用時保留 WS 數據並告警。listen key renewal 是 `3300000ms` timer。MEXC Future 的 `push.personal.order` 只確認訂單，`externalOid`、state、dealAvgPrice/price、dealVol/vol、symbol 經 `futureUnit` 轉換；當前 dump 未確認獨立 liquidation/ADL 事件。

`binance-s-monitor` 把 Binance S 公共行情和私有 listen-key stream 放在同一模塊。`startPrivateMonitor @0` 調 `getBinanceSListenKey`；helper通過 `binanceSRequest` 對 `BINANCE_S_API_ROOT=https://api.binance.com` 的 `/sapi/v1/equity/listenKey` 發籤名POST。已有key時參數爲 `{listenKey}`，否則爲 `{}`，兩支都會發請求（`getBinanceSListenKey@18..68`），不是本地短路；響應須status=200且data.listenKey爲真才返回key，否則拋錯。monitor每 `1800000ms` 傳當前key再次調用該端點續期。execution report 讀取 clientOrderId、symbol、side、order status、累計 quantity/quote、commission、commissionAsset 和 order id，經過 buffer/dedup 後更新 `TradeData`、數據庫和 strategy queue。`listenKeyExpired`、error、close 會清理私有 socket並按 `RECONNECT_INTERVAL_MS=5000ms` 重連。

`binance-spot-monitor` 同時負責公共 combined stream、WS API、普通 spot account、PAPI user data 和 isolated margin user data。普通 spot wallet 通過 `getBinanceSpotWallet` 初始化；PAPI 使用 `https://papi.binance.com/papi/v1/listenKey` 和 `/pm/ws/`，PAPI refresh 爲 `1800000ms`。isolated margin 使用 `/sapi/v1/userListenToken`、`/sapi/v1/margin/isolated/account?`，按 token expiry 減 `LISTEN_TOKEN_REFRESH_BUFFER_MS=300000ms` 安排 refresh；普通 socket heartbeat 爲 `55000ms`。PAPI `listenKeyExpired` 由 `binance-papi-lifecycle` 廣播給 Future account 和 Spot monitor，各自關閉並重啓自己的 consumer；它不等於 REST 快照已恢復。

## 4. Hyperliquid、Lighter 和 Ondo Perps

`hl-books-monitor` 在 books monitor 內嵌賬戶流。賬戶監測使用 `POST https://api.hyperliquid.xyz/info`，請求 `type=clearinghouseState` 和 account address，讀取 account value、assetPositions、position size/entry/mark/liquidation 寫入 `hlWalletAccount`；`pollHlLiq` 以 `26666ms` 輪詢清算風險。私有 `wss://api.hyperliquid.xyz/ws` 處理 user fills、order updates 和 account subscription，成交按 coin、side、sz、px、fee、order/client identity 更新訂單/倉位。公共 books 與私有賬戶共用 socket cleanup/reconnect；未見獨立賬戶 stop contract。

Lighter 是實際存在的獨立 order monitor。`startLighterOrderMonitor @0` 使用 deployment/account index 和 `createAuthToken` 取得認證信息，在賬戶 WS 上訂閱 `account_all_orders/${accountIndex}` 與 `account_all_trades/${accountIndex}`。消息類型 `update/account_all_orders`、`update/account_all_trades` 由 handler 處理；訂單狀態爲 `filled` 時按 `client_order_id` 匹配 `TradeData`，讀取 `filled_quote_amount`、`filled_base_amount`，再更新訂單、手續費、倉位和 pending。訂單完成後把 client id 寫入 `recentlyFinalizedOrders`（值爲 `Date.now()`），隨後調用 `pruneFeeTracking`：`LIGHTER_RECENT_ORDER_TTL_MS=600000ms` 表示當前時間減該時間戳大於 600000ms 時刪除已完成訂單記錄；`LIGHTER_MAX_SEEN_TRADES=20000` 不是 timeout，而是 `seenTradeIds` 的容量上限，集合超過該值時從迭代器首項開始刪除舊 trade id，直到回到上限。認證 WS 的 ping 爲 `47000ms`，reconnect 爲 `5000ms`。

Ondo Perps 的 order monitor 不自行創建另一套交易協議。`startOndoperpsOrderMonitor @0` 過濾可用且一腿爲 `ondoperps` 的 pair，要求 `API_KEY/API_SECRET`，然後調用共享 `ensureOndoperpsWs`。shared WS 登錄後訂閱 `depthBooksPerps` 和 `ordersPerps`；`ordersPerps` 的 `update` 交給 `handleOrderUpdate @0`。handler 只在 `status === 'fullyfilled'` 且 `clientOrderId` 命中 `TradeData` 時讀取 `filledSize`、`filledCost`、`fee`，調用訂單和倉位更新。shared ping 爲 `30000ms`；base reconnect 爲 `5000ms`，延遲按指數增長並限制到 `120000ms`。該 monitor 沒有獨立的 listen key 或另一個 WS URL。

## 5. KuCoin 和 Backpack：私有執行流嵌在 books monitor

KuCoin Spot 的 public depth 使用 `/market/level2:{symbol}` 與 `https://api.kucoin.com/api/v1/market/orderbook/level2_100?symbol=`。執行 WS 從 `getKucoinSpotBulletPrivate`/`getKucoinProBulletPrivate` 取得 token，連接 `wss://wsapi-push.kucoin.com?token=`；execution handlers 處理 account balance、private order/fill，更新 `TradeData`、數據庫、倉位和 pending。該私有執行流與 public books 的 `startKucoinSpotMonitorIfNotConnected @0` 同模塊存在，不能寫成“沒有 KuCoin private monitor”。

KuCoin Future 的 public depth 使用 `/contractMarket/level2:{symbol}` 與 `https://api-futures.kucoin.com/api/v1/level2/depth100?symbol=`；private execution URL 同樣由 bullet token 生成。訂閱包括 `/contractAccount/wallet`、`/contract/positionAll` 以及 private orders/fills，execution handler 更新訂單、手續費、數據庫、倉位和 pending。`updateKucoinPositionLiq @0` 讀取風險變化並調用 `parseKucoinPositionRiskChange`，將 liquidation/ADL 送 `dealLIQ`/相應處理；risk refresh 爲 `26666ms`。公共和 private execution socket 各自有 ping/reconnect 狀態，不能把一個 ping 數值套到兩個 socket。

Backpack 的 books monitor 連接 `wss://ws.backpack.exchange`，REST snapshot 爲 `https://api.backpack.exchange/api/v1/depth?symbol=`，公共訂閱使用 topics 參數並以 U/u 增量更新。它同時發送簽名的 `account.orderUpdate` 訂閱；private handler 識別 `orders` 和 `orderFill`，終態包括 `orderAccepted`、`orderCancelled`、`orderExpired`、`orderFill`、`orderModified`。`orderFill` 只有匹配的 `TradeData` 才進入訂單/倉位/數據庫/pending 更新。收到 ping 時直接發送 pong；dump 沒有獨立 private ping timer，斷線按 `RECONNECT_INTERVAL=5000ms` 重連。

## 6. 私有事件到訂單、倉位和風險狀態

正常 terminal fill 的共性是先按 client id/order id 找 `TradeData.orders` 或數據庫 order，再用累計數量、CAS 或本地去重邏輯計算 delta，把確認成交送入 `updateOrder`/`casFillOrder` 與 `updateCoinPairPosition`，最後清理對應 pending。各 venue 的字段和 wire unit 不同；KuCoin、Lighter、Ondo、MEXC Future 等必須先做產品單位轉換。訂單 ACK、terminal order、賬戶倉位 snapshot 是三個不同事實，任一事實都不能替代另外兩個。

HTX Spot、MEXC Spot、Binance Spot 會修正 fee；HTX/MEXC 在 fee REST 失敗時保留明確 fallback/warning。Binance Future/Aster、Bybit、Bitget、OKX、KuCoin、Lighter、Ondo 和 Backpack 的私有 fill 直接使用各自事件中的 fee 或成交字段。DB 寫入是 Astro 賬務副作用，詳細 SQL/CAS 與平均價規則見[持久化與賬務](persistence-and-accounting.md)。

`adl-liq-loader.getAdlLiqHandlers` 延遲裝載 `adl-liq`。`parseAdlFill` 識別 Binance/Aster `ORDER_TRADE_UPDATE` 的 `adl_autoclose`；`parseKucoinPositionRiskChange` 識別 KuCoin 風險變更中的 ADL/liquidation 和 CLOSE-LONG/CLOSE-SHORT。已確認的異常路由包括：Binance/Aster `adl_autoclose` 與 settlement/autoclose、Bybit `BustTrade`/`AdlTrade`、Gate CrossEx forced order/ADL rank、HTX Future notification、KuCoin position risk change。MEXC Spot/Future、Binance S、Lighter、Ondo、Backpack 當前 dump 只確認普通 private order/fill 路由，不能補寫獨立 ADL 事實。

`dealLIQ`/`dealADL` 從配置、方向盤口和可確認數量生成補償交易；pending ADL close 有短 TTL、防重複 reserve 和 queue。異常補償不能代替正常雙腿下單，也不是把所有交易所倉位自動歸零的全局目標配平器。

## 7. 失敗語義、定時器和未確認範圍

- **憑證生命週期**：Aster、Binance Future、MEXC Spot、Binance S、Binance Spot PAPI/isolated 各維護自己的 key/token 和 renewal timer。續期成功只延長協議憑證；過期、認證失敗、close/error 會清理當前 socket 並重建 consumer。
- **heartbeat**：Bybit `20000ms`、Bitget `30000ms`、OKX `25000ms`、MEXC `15000ms`、HTX `60000ms`、Lighter `47000ms`、Ondo shared `30000ms`、HL `26000ms`、Binance Spot `55000ms` 是 dump 中可定位的 timer；Gate Unified `55000ms`、Gate CrossEx `25000ms` 也明確出現。KuCoin public/private heartbeat 使用分別保存的 runtime interval；Backpack 是收到 ping 後 pong，不是本地 interval。
- **風險/緩存刷新**：Aster/Binance/Bybit/Bitget/HTX/KuCoin/HL 的 `26666ms` timer、Gate 的 `8666ms` wallet query、OKX/Bitget margin cache 的 `2222ms` 都是後臺基線、風險或可借額度刷新，不創建正常交易批次，也不把缺失賬戶數據變成零。
- **重連**：`5000ms` 是多個 module 的 reconnect 常量，但不是所有 socket 的唯一等待時間；Ondo 會指數退避到 `120000ms`，KuCoin private execution 與 public books 分別清理，HL 賬戶 socket 嵌在 books monitor。清理 socket 不等於證明交易所會 replay 斷線期間全部消息。
- **TTL/舊消息**：Bybit 使用 creationTime/last-update，Binance Spot 維護 depth sequence，訂單模塊按 client id、累計成交和 Map 去重；完整跨 venue replay 或統一賬戶 TTL 在 dump 中未見。

以下內容在本次靜態證據中仍未完全驗證：Gate CrossEx 是否存在隱藏的啓動前 REST 全量快照；KuCoin 各 private/public socket 的配置 interval 實際部署值；isolated token 的服務端有效期與完整 replay；MEXC Future 是否另有交易所 liquidation/ADL 通知；所有 venue 斷線期間的 exactly-once 證明。因此不能把這些部分擴展成 arbitern 的交易合同。

arbitern 的實現仍應以自身 Domain/Ports/Engine/Adapter 邊界和[策略消費與執行合同](../../strategy-consumption.md)爲準。
