# 多 Venue 公共行情輪詢契約

本文記錄 `adapter-polling` 以及 Bybit、Bitget、Gate、Gate CrossEx、Hyperliquid、Aster、Kraken、OKX Spot/Cross Margin、Binance Stock 的生產數據契約。每個 Venue/MarketType 都是獨立 `MarketDataAdapter`：擁有一個 desired-subscription watch、一條容量 8192 的 `mpsc<MarketFrame[192B]>` 和一個專屬 Consumer。desired 只表達靜態配置、顯式監控與 active Hedging 明確擁有的 instrument；BBO 幀由公共 WS 提供，Gate Stock 的 size 由既有 metadata 受控補全，REST ticker 只輸出非 BBO 字段，純盤口 REST 請求已刪除，量、OI、週期/上下限等輔助字段爲 30 秒，不存在賬戶產品全目錄行情慢車道。Gate Stock 是用戶批准的受控例外：公共 WS 仍只提供雙邊價格；只有在現有 `/stock/symbols/detail` `InstrumentMetadata` 已緩存正 `max_order_volume`、且同一幀價格通過既有校驗時，Adapter 才將兩側 size 都設爲該值並建立/保留 WS 訂閱。metadata 不可用或無效時撤銷/不建立對應訂閱；無效幀不產生 BBO。這個 size 是下單容量假設，不是實測盤口流動性；新鮮度、價格/數量 plausibility 和部分成交後的正常 pending/repair 語義均不放寬。逐 instrument 的輪詢最多 16 路併發；Binance Spot/Cross Margin 改用小批量多 symbol 請求。成功週期從本輪開始時間計算，避免把 HTTP 耗時額外疊加到一秒 cadence；失敗按約 1/2/4/8/16/30 秒退避並帶不突破上限的隨機抖動。Gate CrossEx、Gate Stock 與 Binance Stock 還從同一個 watch 啓動公共 WS Producer；Aster Futures/Spot 使用 `depth20@100ms` WS 和 v3 exchangeInfo 元數據刷新，Futures 同一會話另訂閱 `markPrice`。按需生成的 `InstrumentMetadata` 寫共享 MarketStore。

## 字段與來源

### 表單一次性 REST 查詢

`MarketDataAdapter::fetch_rest_snapshot` 在控制面調用時併發取公開規則和正數最新成交價，不讀取/寫入行情 Store、不註冊訂閱、不發佈幀。共享 Source 默認複用價格檔 REST ticker 的 `LastPrice`；Gate Spot 單次讀取已有 `/spot/tickers`，不使用 order book。Hyperliquid 通過 `POST /info {type: recentTrades, coin}` 取指定 coin 最大 `time` 的 `px`，現貨和永續共用解析，空響應/非正數返回錯誤；請求和響應字段對照[官方 Rust SDK](https://github.com/hyperliquid-dex/hyperliquid-rust-sdk/blob/master/src/info/info_client.rs)。Aster Futures/Spot 分別讀取公開 `/fapi/v3/ticker/price` 與 `/api/v3/ticker/price` 的 `price`，規則複用各自 v3 exchangeInfo。正常行情任務節拍和字段不變。Gate CrossEx 與兩種 Stock 當前沒有可複用的公共 REST 成交價，查詢返回不可用，不拿 BBO 頂替。

### 按需分鐘成交歷史

`MarketDataAdapter::fetch_minute_candles(subscription, from_ns, to_ns)` 返回按開盤時間升序、去重的閉合 1m 成交 OHLC。控制 API 接收毫秒時間窗口 `[from, to)`，單次最多 24 小時；Adapter 內使用納秒和 Decimal。它不註冊訂閱、不寫 TickStore/MarketStore 或價差歷史庫，也不喚醒策略。與常駐參考數據的 100 點緩存不同，該查詢按窗口分頁，不截成最近 100 點。

| 市場 | 公開來源與分頁 |
|---|---|
| Binance Spot / Cross Margin / USDⓈ-M | `/api/v3/klines` / `/fapi/v1/klines`，`interval=1m`，毫秒 `startTime/endTime`，每頁 1000，按最新開盤時間向後翻頁 |
| OKX Spot / Cross Margin / Swap | `/api/v5/market/history-candles`，`bar=1m`，毫秒 `after` 向前翻頁，每頁 300，只收 `confirm=1` |
| Bybit Spot / Futures | `/v5/market/kline`，`category=spot/linear`，`interval=1`，毫秒 `start/end`，每頁 1000，按最早開盤時間向前翻頁 |
| Bitget Spot / Futures | `/api/v3/market/history-candles`，`category=SPOT/USDT-FUTURES`，`interval=1m&type=market`，毫秒 `startTime/endTime`，每頁 100，向前翻頁；`endTime` 使用排他的整分鐘邊界，翻頁直接取最早開盤時間，不能減 1 ms；相鄰頁等待 200ms，爲同屏雙腿請求留出限速餘量 |
| Gate Spot / Futures | `/api/v4/spot/candlesticks` / `/api/v4/futures/usdt/candlesticks`，秒 `from/to`，每段不超過 999 分鐘；不混用 `limit` 與時間窗口 |
| Aster Spot / Futures | `/api/v3/klines` / `/fapi/v3/klines`，毫秒 `startTime/endTime`，`interval=1m`，單次最多 1440 點 |
| Hyperliquid Spot / Futures | `POST /info` 的 `candleSnapshot`，精確 `coin` 與 `interval=1m`，毫秒 `startTime/endTime` |
| Kraken Spot | `/0/public/OHLC`，`interval=1`，秒 `since`，使用 AssetPairs 精確響應別名；丟棄末條未閉合數據 |
| Kraken Futures | `/api/charts/v1/trade/{instrument}/1m`，秒 `from/to`，每頁 1000，按 `more_candles` 繼續讀取 |

上游返回的時間還需落在請求窗口且整分鐘已結束。Bitget 遇到 HTTP 429 只重試當前頁兩次，優先遵守秒數型 `Retry-After`，否則等待 1/2 秒；整次請求仍受控制面 30 秒超時約束。成交 OHLC 不能還原歷史 BBO 或可執行價差；前端只用其收盤價補 A/B 價格線，價差繼續來自實際採樣。Gate Futures 的成交張數按 `quanto_multiplier` 換成 base volume；OKX Spot/Margin 取 `vol`，Swap 取 `volCcy`。Hyperliquid/Kraken 未提供 quote volume，內部佔位不對外輸出，也不寫入 Store。

歷史覆蓋遵從上游保留範圍：[Kraken Spot](https://docs.kraken.com/api-reference/market-data/get-ohlc-data) 最多返回最近 720 條，較早的 `since` 不能突破此限制；[Hyperliquid](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint#candle-snapshot) 只保留最近 5000 條。Gate CrossEx、Gate Stock 與 Binance Stock 尚未接入分鐘歷史，返回明確的不可用錯誤，不拿其他市場數據替代。Bitget 的 100 條分頁上限見[官方歷史接口](https://www.bitget.com/api-doc/uta/public/Get-History-Candle-Data)；Gate 秒窗口與參數互斥見[官方 Spot API](https://github.com/gateio/gateapi-python/blob/master/docs/SpotApi.md#list_candlesticks)。

### 訂閱行情

價格、輔助與元數據檔位獨立運行，共享既有 desired watch 和輸出隊列。`adapter_polling::rest::run_poll_jobs` 爲每個 instrument/端點或原生批次維護獨立週期、退避和在途請求；成功立即發佈並進入自己的下一週期，不再等待全檔最慢請求。併發許可只覆蓋請求與發佈，不覆蓋休眠；同一請求不重疊。訂閱變化取消舊請求集合後按新集合啓動，退出取消所有請求和等待，不遺留後臺任務。Binance、OKX Swap、Aster 和 Hyperliquid 的專用 REST 也複用該調度；Hyperliquid context 保留 Spot 單批與 Futures 原生/HIP-3 DEX 分區。

有真實單位換算依賴的響應組合仍合併解析，例如 Binance OI 需要 mark、Gate Futures 數量需要合約乘數；這些網絡請求併發發起，且不參與 WS BBO 輸出。請求超時、併發上限、輸出背壓、Store 到達覆蓋順序和 BBO 的 2 秒 TTL 保持原有邊界；上游持續慢響應、限流或共享隊列擁塞仍可能導致過期，一秒是目標週期而非交付保證。

| Adapter | 官方來源 | 直接字段 | Decimal 派生 | 官方未提供 |
|---|---|---|---|---|
| OKX Spot | [`bbo-tbt` 公共 WS](https://www.okx.com/docs-v5/en/#order-book-trading-market-data-ws-bbo-tbt-channel) + `GET /api/v5/market/ticker` | WS `bids[0]`/`asks[0]` 的 bid/ask 價量、`ts`、`seqId`；REST last、base/quote 24h volume | — | — |
| OKX Cross Margin | 同一 Spot API 家族的 [`bbo-tbt` 公共 WS](https://www.okx.com/docs-v5/en/#order-book-trading-market-data-ws-bbo-tbt-channel) + `GET /api/v5/market/ticker` | 同 Spot 字段；獨立 market identity、watch、queue、Consumer 與 PairId | — | 借貸利率與可借額度 |
| Binance Stock | NBstream `price` / `<symbol>@quote` | WS last、bid/ask 價量 | — | — |
| Bybit Futures (linear) | [`orderbook.1.<symbol>` 公共 WS](https://bybit-exchange.github.io/docs/v5/websocket/public/orderbook) at `wss://stream.bybit.com/v5/public/linear` + V5 `market/tickers?category=linear` | WS snapshot `data.b[0]`/`data.a[0]`、`cts` 優先於 `ts`、`data.u`；REST last、mark、index、base/quote volume、OI、funding、cap、interval、next time | `premium=(mark-index)/index`；lower=`-fundingCap` | Level 1 只接受 `snapshot`，不把 delta 當 BBO |
| Bybit Spot | [`orderbook.1.<symbol>` 公共 WS](https://bybit-exchange.github.io/docs/v5/websocket/public/orderbook) at `wss://stream.bybit.com/v5/public/spot` + V5 `market/tickers?category=spot` | WS snapshot `data.b[0]`/`data.a[0]`、`cts`/`ts`、`data.u`；REST last、base/quote volume | — | Level 1 只接受 `snapshot` |
| Bitget Futures | [`books1` UTA v3 公共 WS](https://www.bitget.com/docs/uta/websocket/public/Order-Book-Channel) + UTA `market/tickers`/`current-fund-rate` | WS `data[0].b[0]`/`data[0].a[0]`、`data[0].ts`、可選 `data[0].seq`；REST last、mark、index、base/quote volume、OI、funding、upper/lower、interval、next time | `premium=(mark-index)/index`；`quote OI=base OI×mark` | `books1` 每幀按 snapshot 解析，REST 輔助字段仍按原節拍 |
| Bitget Spot | [`books1` UTA v3 公共 WS](https://www.bitget.com/docs/uta/websocket/public/Order-Book-Channel) + Spot `market/tickers` | WS `data[0].b[0]`/`data[0].a[0]`、`data[0].ts`、可選 `data[0].seq`；REST last、base/quote volume | — | `books1` 每幀按 snapshot 解析 |
| Gate Futures | [`futures.book_ticker` 公共 WS](https://www.gate.com/docs/developers/futures/ws/en/) + Futures `tickers`/`contracts/{contract}` | WS `b/B/a/A`、`t`、`u`；REST last、mark、index、base/quote volume、合約 OI、funding limit/interval/next time | WS B/A 與 REST 合約數量均按 `quanto_multiplier` 從合約張數換成 base；`quote OI=base OI×mark`；premium 與對稱 lower；lot step 按 arbitern 使用 `quanto_multiplier × (enable_decimal ? 0.1 : 1)` | WS 訂閱結算域固定爲 USDT |
| Gate Spot | [`spot.book_ticker` 公共 WS](https://www.gate.com/docs/developers/apiv4/ws/en/) + Spot `tickers` | WS `b/B/a/A`、`t`、`u`；REST last、base/quote volume | — | — |
| Gate Stock | 公共 WS `stock.orderbooks` | 同幀 bid/ask 價格；WS 不提供 size | 外層 `time` 毫秒 × 10⁶ 得到來源納秒；現有 `/stock/symbols/detail` metadata 的正 `max_order_volume` 同時填入 bid/ask size | last；size 是 max order volume 假設，不是實測流動性；metadata 缺失或無效時不形成可交易完整 BBO |
| Gate CrossEx Futures | 公共 WS `ticker`、`funding_rate` + 可路由上游的非 BBO 幀 | last、bid/ask 價量、volume；watch 與 scan 均發布 `r` 原生有符號小數費率和 `T` 下次結算時間 | premium；`T` 毫秒 × 10⁶ 得到納秒，來源時間優先取 `result.ts`，其次外層 `time_ms`，兩者均為毫秒 | funding upper/lower；BBO 無公共 REST 快照兜底 |
| Gate CrossEx Spot | 公共 WS `ticker` + 可路由上游的非 BBO 幀 | last、bid/ask 價量及可路由的 volume | — | BBO 無公共 REST 快照兜底 |
| Hyperliquid Futures | Info `metaAndAssetCtxs` + WS `l2Book`；`recentTrades` 只用於一次性 REST 補價，不持續輸出 last | bid/ask 價量、mark、oracle、premium、base/quote volume、base OI、funding | `l2Book.levels[0][0/1]` 的 `px/sz` 原子映射 BidPrice/BidSize/AskPrice/AskSize；元數據按當前 mid/mark 同時應用產品小數上限和五位有效數字規則，輸出當前可執行價格步長；缺少 premium 時由 mark/oracle 派生；`quote OI=base OI×mark`；官方小時規則推導下一個整點；官方固定上限映射 `upper=0.04`、`lower=-0.04` | — |
| Hyperliquid Spot | Info `spotMetaAndAssetCtxs` + WS `l2Book`；`recentTrades` 只用於一次性 REST 補價，不持續輸出 last | bid/ask 價量、base/quote volume | `l2Book.levels[0][0/1]` 的 `px/sz` 原子映射 BidPrice/BidSize/AskPrice/AskSize；Spot universe 稀疏時按 context 的 `coin` 關聯，不能按數組下標對齊；元數據按當前 mid/mark 輸出滿足小數上限和五位有效數字規則的價格步長 | — |
| Aster Futures / Spot | WS `depth20@100ms`；Futures 另訂閱 `markPrice` | bid/ask 價量四字段同幀；Futures 發布 `r` 原生有符號小數費率與 `T` 下次結算時間 | 資金費幀以 `E` 為來源時間，`E` 與 `T` 毫秒 × 10⁶ 得到納秒 | — |
| Kraken Futures | [`ticker` v1 公共 WS](https://docs.kraken.com/exchange/api-reference/futures-websocket/ticker) + Futures `derivatives/api/v3/tickers` | WS 完整 ticker 中的 `bid`/`bid_size`/`ask`/`ask_size`、`time`；REST last、mark、index、base/quote volume、base OI、funding | PF_ 線性合約的 WS size 已按現有 REST 邊界作爲 base 數量；premium；`quote OI=base OI×mark`；funding interval 按官方小時費率語義爲 1h | 公共 ticker 更新由 Kraken 約每 1 秒節流；funding upper/lower、離散 next funding time |
| Kraken Spot | [`ticker` v2 公共 WS](https://docs.kraken.com/exchange/api-reference/spot-websocket-v2/ticker) (`event_trigger=bbo`) + Spot `0/public/Ticker`/`AssetPairs` | WS v2 symbol 使用 AssetPairs `wsname` 歸一化（`XBT/USD→BTC/USD`、`XDG/USD→DOGE/USD`），字段 `bid`/`bid_qty`/`ask`/`ask_qty`、RFC3339 `timestamp`；REST 仍按原生 instrument | `quote volume=base volume×24h VWAP` | WS symbol 歸一化，內部 instrument/PairId 保留 `XBTUSD`/`XDGUSD`；tokenized 後綴 x/X 大小寫保留 |

### 公共 BBO WS 的幀、時間與身份邊界

2026-09-19 起，啓動、斷流和重連均沒有 REST BBO 預熱或兜底；等待 WS 完整首幀，超過原有 2 秒 TTL 即阻止新訂單。REST ticker 即使包含 bid/ask 字段也不映射到 MarketFrame。

除 Gate Stock 外，上述產品路由均使用無需賬戶認證的公開頻道，並把同一上游消息的 bid price、bid size、ask price、ask size 放入同一 `MarketFrame`。Gate Stock 的同一上游消息只帶雙邊價格，Adapter 僅在同一幀價格有效且既有 metadata 有正 `max_order_volume` 時，把同一容量假設補成兩側 size；缺少 metadata 不放行完整 BBO。OKX `bbo-tbt`、Bybit `orderbook.1`、Bitget `books1`、Gate 兩個 `book_ticker` 和 Kraken 兩個 `ticker` 的協議解析都在 Adapter 邊界使用 Decimal；Kraken JSON 先啓用 `serde_json` `arbitrary_precision` 保留數字字面量，再轉換 Decimal。Bybit Level 1 只接受 snapshot；Bitget `books1` 和 Gate `book_ticker` 每條消息按一檔 snapshot/BBO 解析，不能把缺少雙邊或非法/非正數值的消息填成零或中間價。

OKX、Bybit、Bitget 和 Gate 的事件時間是毫秒 Unix，分別取 `ts`、Bybit 的 `cts` 優先（無則 `ts`）、Bitget `ts`、Gate `t`，在協議邊界轉爲納秒；Kraken Spot 的 RFC3339 `timestamp` 轉 Unix 納秒，Kraken Futures 的 `time` 毫秒轉納秒。沒有事件時間的 REST snapshot 仍使用本機接收納秒。上游標稱的推送頻率不構成運行時“所有頻道均爲毫秒級”或“永不過期”的保證，`arrival` 覆蓋順序和 TTL 語義維持現狀。

Kraken Spot 通過公開 `AssetPairs` 的 `wsname` 建立原生 instrument 到 WS v2 symbol 的映射：訂閱時將 `XBT/USD`、`XDG/USD` 歸一化發送爲 `BTC/USD`、`DOGE/USD`，收到消息後再映射回原生 `XBTUSD`、`XDGUSD` 作爲幀和 PairId；tokenized 資產的後綴 x/X 大小寫原樣保留。Kraken Futures 當前只接受 `PF_` 線性合約，ticker size 按現有 REST 協議作爲 base 數量；Gate Futures 的 WS B/A 是合約張數，必須乘對應 `quanto_multiplier` 才能進入 base 數量。

Kraken Spot 別名緩存只在短鎖內讀寫；5 分鐘後的按需刷新由獨立鎖限制爲一次，普通調用在其他刷新進行中直接使用已有緩存，不跟着等待 REST。首次無緩存或明確強制刷新仍等待必要的身份數據。regular/tokenized AssetPairs 並行讀取，完整解析成功才替換，失敗保留舊映射；不新增後臺刷新任務。

缺失字段不產生 Tick，並在 Adapter 啓動時用 `ProtocolError` 明確報告能力缺口；禁止用零、中間價或本機猜測值填充。`PremiumIndex` 和 Quote OI 的派生只使用同一響應中的 Decimal，除數爲零或算術溢出時整次解析失敗。

## 時間與單位

- 上游帶毫秒 Unix 時間時在協議邊界乘以 `1_000_000`；沒有事件時間的 snapshot 使用本機接收納秒，`timeliness=0`。 有源時間時保留有符號 `timeliness = received - source`，不得截爲非負；源時間超前也必須精確還原本機到達時刻。共享實時幀及 Bybit Futures/Spot、Bitget Futures/Spot、Gate Stock 規則元數據遵守同一約定。REST 行情接收時間必須在各響應 body 讀完後記錄，不能使用請求開始時間，也不能等另一端點返回後替舊響應刷新時間。
- `SettleTimeNext` 的值始終是 Unix 納秒；`SettleInterval` 始終是納秒時長。
- Bybit linear、Bitget 的 volume/OI 使用響應已聲明的 base/quote 單位。Gate Futures 原始 OI 是合約張數，必須先乘 `quanto_multiplier`。
- 公共 BBO WS 的 OKX/Bybit/Bitget/Gate 事件時間按毫秒轉納秒；Kraken Spot RFC3339 轉納秒，Kraken Futures `time` 按毫秒轉納秒。Kraken JSON 解析啓用 `arbitrary_precision` 後才構造 Decimal，避免浮點中間值。
- Gate Futures 把 ticker `total_size` 當作合約 OI，再乘 `quanto_multiplier` 得到 base OI，不除以 2。2026-08-17 對 quote-volume 前 40 個 USDT 合約做了兩次相隔約 27 分鐘的聯網橫截面對比：`total_size / contract_stats.open_interest` 的中位數分別約爲 `1.000099`、`0.999882`，兩次均有 39/40 落在 1 的 ±2% 內，接近 2 的爲 0。該證據支持當前公式；它是重複橫截面而非長期歷史回測，後續若 Gate 改變字段口徑仍應重新驗證。
- Hyperliquid 的 `oraclePx` 映射統一 `IndexPrice`。Kraken 沒有離散 next funding timestamp，因此不產生 `SettleTimeNext`。
- Kraken Spot quote volume 是成交量與 24h VWAP 的精確 Decimal 乘積，不是交易所直接返回字段。

## 認證與失敗語義

本節涉及的 BBO 快照和公共 WS 均不需要認證。Gate CrossEx BBO 使用官方公共 `ticker` WS；當前公共行情運行時不調用簽名的 `crossex/market/tickers`，非 BBO 慢字段可來自可路由的上游公開行情，Futures 的公共 `funding_rate` WS 也直接提供費率與下次結算時間。

新增十條 BBO WS 與 REST poller 共讀同一個 desired watch、使用同一容量 8192 的有界 `MarketFrame` 隊列；REST 不再輸出 BBO，也不覆蓋低流量、稀疏或停滯 WS；剩餘 ticker/輔助檔沿用其原節拍。Gate Spot 只保留 30 秒 ticker，Gate Stock 不再輪詢盤口；Hyperliquid 的結算週期/下次結算時間隨 30 秒 context 更新。共享 `adapter_polling::public_ws` 會話的連接、發送、訂閱準備和等待均可取消，訂閱準備最長 10 秒，心跳間隔 10 秒，空閒 45 秒判定，重連退避 1–30 秒；重連使用最新 desired，只有首個有效 frame 入隊後才報告 `Subscribed`。這些參數描述實現邊界，不代表每個頻道都保證固定毫秒推送或絕不發生過期。

共享 Source HTTP 使用 8 秒超時。只處理當前 watch 中去重後的原生 instrument，並按 instrument 隔離請求和解析：一個無效、退市或臨時失敗的 symbol 只丟棄自己的結果，不延後其他 symbol 的下一次請求。失敗按最高 30 秒的退避重試，成功後恢復所屬字段檔位；隊列滿時等待背壓，不覆蓋舊幀。

共享生命週期收到命令時只更新 desired，不立即宣稱已連接或已訂閱。`Connected` 只在 catalog、行情 REST 或 WS 握手至少一次真實成功後產生；某 instrument 的 `Subscribed` 只在該 instrument 的第一幀有效行情已進入隊列後產生。REST 失敗按 instrument 報告 ProtocolError，不用單個請求失敗宣稱整個產品正在重連；公共 BBO WS 初始握手或訂閱失敗仍進入 `Reconnecting`。行情可用性繼續由完整 BBO 與 TTL 決定，不以曾經 Connected/Subscribed 替代新鮮度檢查。

Gate CrossEx 與 Gate Stock WS 使用 5 秒連接超時、500 毫秒起步且最高 30 秒的指數退避和最多 25% 抖動；訂閱集合在連接、會話和退避期間持續更新，重連後恢復訂閱。CrossEx 每 10 秒發送協議 Ping；Gate Stock 每 10 秒發送 `stock.ping`。CrossEx BBO 的價格和數量在同一個四值幀中提交；Gate Stock 上游只提供最優價、不提供數量，只有同一幀的有效價格與現有 metadata 正 `max_order_volume` 同時存在時，才把該值填入雙邊 size 並建立/保留訂閱；metadata 失效或不可用時撤銷訂閱。既有新鮮度與 plausibility 門禁不變，且該 size 不代表真實流動性。部分成交仍按正常 pending/repair 確認，不以假設 size 推斷成交。

Gate Stock 的公開 REST `GET /stock/market/{symbol}/orderbook` 亦只提供價格及訂單標記，不作 size 來源；size 僅來自既有 `/stock/symbols/detail` instrument metadata 的正 `max_order_volume`。CrossEx 股票快照屬另一產品，不能替代 Gate Stock metadata 或流動性。收到缺少價格、缺少有效 metadata 或不通過既有 plausibility 的更新不產生 BBO；公開自檢只在已配置品種的窗口內沒有完整 BBO 時判定失敗，臨時抽樣品種只有在同產品沒有任何其他品種通過時才不能標記為跳過。[Gate Stock REST](https://www.gate.com/docs/developers/apiv4/en/stock/) · [Gate CrossEx WS](https://www.gate.com/docs/developers/crossex/ws/en/)


## 官方元數據 catalog

15 條共享 Source 都必須實現遠程 catalog；trait 不再提供本地佔位回退。訂閱變化時及默認每 30 分鐘精確匹配 symbol 並寫入 MarketStore；停牌、結算或退市產品照常發佈 `trading_status=halted` 的元數據並暫停其行情輪詢（見 [規範化交易狀態](./README.md#規範化交易狀態2026-10-14)），不存在的產品仍報錯，錯誤按 instrument 隔離並沿統一退避序列重試。固定響應夾具覆蓋狀態、tick/lot/min/max/notional、合約乘數及資產語義。

| 市場 | 官方 catalog |
|---|---|
| OKX Spot / Cross Margin | `/api/v5/public/instruments?instType=SPOT`；內部 MarketType 與 PairId 分離 |
| Binance Equity Stock | Equity BAPI `symbol/get-exchange-info` 與 `asset/get-tokenised-asset` 的交集 |
| Bybit Futures / Spot | `/v5/market/instruments-info` 的 `linear` / `spot`；`inverse` 暫不請求 |
| Bitget Futures / Spot | `/api/v3/market/instruments` 的 `USDT-FUTURES` / `SPOT` |
| Gate Futures / Spot / Stock | Futures `contracts/{contract}` / Spot `currency_pairs/{pair}` / Stock `symbols/detail`（Stock 的正 `max_order_volume` 供 BBO size 假設） |
| Gate CrossEx Futures / Spot | `/api/v4/crossex/rule/symbols`，同時校驗 business type |
| Hyperliquid Futures / Spot | Info `metaAndAssetCtxs` / `spotMetaAndAssetCtxs` |
| Kraken Futures / Spot | `derivatives/api/v3/instruments` / `0/public/AssetPairs` |

單個訂閱取得的 metadata 在該訂閱不變化時不會週期刷新；端點未提供的規則保持 `None`，不能當作零或無限制。獨立完整 PairCatalog 每 5 分鐘刷新，只服務搜索與目錄緩存，不產生實時 Tick，也不會替代執行前對當前 InstrumentMetadata 的規則檢查。

行情讀取（2026-09-18 修正）：輪詢分類 `TickType::is_price` 不決定展示是否有效。Binance USDⓈ-M、OKX Swap、Hyperliquid 的部分成交/標記/指數/溢價/費率字段仍由 30 秒任務產生；Bybit/Bitget/Gate/Kraken 合約費率/溢價來自每秒 ticker，Gate CrossEx 掃描模式費率來自 WS 事件。非 BBO 行情不設 TTL，展示直接讀取最新收到值，包括卡片的 BBO 價差；BBO 交易門禁仍爲 2 秒。此次未改變 REST/WS 採集節拍。
