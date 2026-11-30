# 歷史資金費、借款費與價格來源

本章補充 [結算流程](persistence-and-accounting.md)，證據爲 `astro-core/src/utils/funding-fee-history.jsc`。下列 URL 是發佈代碼選用的公共服務地址，不代表當前接口已聯網驗證。樣本的費率統一爲小數，展示才乘 100。

## 請求調度、緩存與匹配

`fetchFundingFeeAndMarkPrice(exchange,coin,targetTs)` 先解析交易所別名；`bp/kraken/deribit` 明確返回空對象。成功條件是 **price 爲有限數且 >0、rate 爲有限數**，零費率合法。

`fetchFundingFeeAndMarkPriceReal@18..150` 補全 coin 的 USDT 後綴；按 `floor(targetTs/3600000)` 維護單小時緩存，目標小時改變即清空；key 爲 `exchange:coin`，返回對象副本。不是每小時主動輪詢，也不是永久保存歷史。請求完成時再次確認緩存小時仍相同，才寫緩存，避免舊請求污染新小時。

各 venue 查詢先輸出 `{price,rate,ts}` 數組；共享選擇器按返回順序取首個 `ts` 非空且 `abs(ts-targetTs)<600000` 的項（嚴格小於 10 分鐘），不是找全數組最近時間。只有成功條件滿足才緩存；不合法結果會交給外層重試。

外層重試規則（`fetchFundingFeeAndMarkPrice@54..703`）：

```text
delayEnabled = now-targetTs < 50000 OR 是 Lighter 部署
第一次查詢 → 成功即返回
若 delayEnabled 等 4444ms → 第二次查詢 → 成功即返回
若 !delayEnabled 到此失敗返回 {}
等 5555ms → 第三次查詢 → 成功即返回
僅 bitget/aster/gate/mexc/Lighter：再等 3333ms → 第四次查詢
仍失敗返回 {}
```

這裏的 delayEnabled 在入口計算一次，不隨各次等待重新判斷。日誌文案“failed for 3 times”不能用來否定代碼裏存在第四次請求。它與整點快照後的 **45111ms** 等待相互疊加，見結算章。

## 交易所歷史端點及價格選擇

下表的 `T` 爲原始 targetTs；傳給 venue 函數的偏移來自 `fetchFundingFeeAndMarkPriceReal@203..618`，保留其經驗取值。

| venue | 費率數據 | price 數據與查詢時間 | 歸一化時間 |
|---|---|---|---|
| Binance | `https://fapi.binance.com/fapi/v1/fundingRate?symbol=…&limit=24` | 同一條記錄 markPrice | fundingTime（ms）；fundingRate → rate |
| Bybit | `/v5/market/funding/history?category=linear&symbol=…&limit=24` | `/v5/market/mark-price-kline?interval=1&limit=1&symbol=…&start=T-15000` | fundingRateTimestamp（ms） |
| Gate | `/api/v4/futures/usdt/funding_rate?contract=…&limit=24` | `/api/v4/futures/usdt/candlesticks?contract=mark_…&limit=24&from=…`；傳入 T-15000，換秒；取首條 o | 記錄 t×1000；r → rate；USDT→_USDT |
| OKX | `/api/v5/public/funding-rate-history?instId=…&limit=24` | `/api/v5/market/mark-price-candles?instId=…&limit=1&after=T+15000` | fundingTime（ms）；USDT→-USDT-SWAP |
| Bitget | `/api/v2/mix/market/history-fund-rate?productType=usdt-futures&symbol=…` | `/api/v2/mix/market/history-mark-candles?productType=usdt-futures&symbol=…&limit=1&endTime=T+61000&granularity=1m` | fundingTime（ms） |
| KuCoin | `/api/v1/contract/funding-rates?symbol=…&from=…&to=…` | `/api/v1/mark-price/<symbol>/current` 的 value；這是當前標記價，不是歷史 K 線 | timepoint（ms）；USDT→USDTM |
| Aster | `/fapi/v3/fundingRate?symbol=…&limit=24` | `/fapi/v3/markPriceKlines?symbol=…&limit=1&endTime=T+15000&interval=1m` | fundingTime（ms） |
| Hyperliquid | POST `https://api.hyperliquid.xyz/info` fundingHistory，startTime 傳 T-15000 | meta/asset context 的 markPx，缺失回退 oraclePx；支持 dex 名解析 | time（ms） |
| HTX | `/linear-swap-api/v1/swap_historical_funding_rate?contract_code=…&t=…` | `/index/market/history/linear_swap_mark_price_kline?contract_code=…&period=1min&size=1&t=…`；字段 close | funding_time；funding_rate → rate；USDT→-USDT |
| MEXC | `/api/v1/contract/funding_rate/history?symbol=…&page_num=1&page_size=24` | `/api/v1/contract/kline/fair_price/<symbol>?interval=Min1&start=…`；取 K 線 open；USDT→_USDT | settleTime（ms） |
| Ondo | 有憑據優先簽名 GET `/v1/perps/funding_fees?market=…&startTime=…&endTime=…&limit=24`，使用 rate/markPrice/time | 回退 `/v1/perps/mark_prices` 的 markPrice 或 price，加 `/v1/perps/funding_rate_history` | parseOndoperpsTime 統一 time |
| Lighter 部署 | `/api/v1/fundings?market_id=…&resolution=1h&start_timestamp=…&end_timestamp=…&count_back=3` | 與 mark-price candles 併發；1m 不滿足時再嘗試 1h；使用當前部署 apiBase | 秒/毫秒通過 toLighterMillis 統一，使用獨立鄰近匹配 helper |

公共 CEX 歷史查詢多數先檢查 HTTP 200 及業務狀態再解析；沒有有效 price 時直接返回空數組，外層決定是否重試。不能把“缺費率”當作 rate=0；後者是合法已取得結果。

## 借款利息

`fetchFundingBorrowInfo` 返回 `{price,rate}`，此 rate 用於 FS 的 B 腿借款費用，不能混用合約 fundingRate：

| 交易所 | price | rate 來源 |
|---|---|---|
| Gate | spot/tickers 的 last | `gateGetCrossHourlyRate` |
| Binance | api/v3/ticker/price | `gateBinanceCrossHourlyRate`，使用對應 Binance 憑據；名字中的 gate 是函數名，不能據此改成 Gate 市場 |
| Bitget | api/v2/spot/market/tickers 的 lastPr | api/v3/market/margin-loans 的 dailyInterest / 24 |
| OKX | api/v5/market/ticker | 簽名 api/v5/account/interest-rate 的 interestRate，代碼直接取值，不除以 24 |
| Bybit | v5/market/tickers?category=spot 的 lastPrice | v5/spot-margin-trade/data?vipLevel=No%20VIP，遍歷 vipCoinList，幣種匹配後取 hourlyBorrowRate |

這裏是程序自身選用的借貸費率來源；真實 VIP 等級、已借本金及交易所實際扣款不由這一組調用校驗。

## 時間窗、列索引與 Lighter 匹配

- Bybit、OKX、Bitget、Aster 的 K 線價格均取返回首行索引 `[1]`，即開盤價列；Gate 取首行 `o`。不能統一替換成當前價格或 close。KuCoin 的 funding 窗口爲 `T-15000` 至 `T+15000`，價格仍爲當前 mark price。
- MEXC 的 K 線 start 爲 `parseInt((T-30000)/1000)`；雖檢查 close 數組存在且非空，實際價格取 `open[0]`。HTX 請求的 `t` 是本機當前時間用於請求參數；遍歷返回 K 線，以 `abs(T-id*1000-60000)` 最小的記錄取 close，即比較 K 線結束時間。
- Ondo 的 funding 起止爲 `max(0,parseInt(T-600000))`、`parseInt(T+600000)`；market 經 URL 編碼。簽名查詢沒有可用行才走公共 mark prices 與 funding history 回退；私有行用自身 markPrice，公共行用當前市場價。
- Lighter funding 窗口爲 `T-7200000` 至 `T+900000`，參數直接使用毫秒，resolution=1h、count_back=3。markPriceCandles 的 1m 查詢窗口是 `T±600000`、count_back=24；回退 1h 查詢窗口 `T±7200000`、count_back=5。
- `findLighterItemNear@0..154` 與普通 CEX 的首個匹配不同：遍歷選擇**嚴格小於容差**且距離最小的記錄，相同距離保留先出現者。funding 容差 600000ms；mark candle 相對選中 funding 時間的容差 120000ms。價格取 candle.o，先嚐試 1m，構造結果爲空才請求 1h。
- `toLighterMillis@0..52`：Number 轉換後非有限或 <=0 返回 0；小於 1e12 乘 1000，否則保持。`parseLighterPublicFundingRate@0..130`：parseFloat(rate)/100，direction 轉小寫等於 short 時再乘 -1，最後 toFixed(10) 轉 Number。funding 時間取 timestamp。

上述閾值來自模塊常量綁定 `@440..454` 與各具名函數，未通過實際交易所響應驗證。部署映射見[特殊行情](market-special.md)，落賬及失敗清理見[結算](persistence-and-accounting.md)。
