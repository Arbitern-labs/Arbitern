# Binance Cross Margin Adapter

## 接入

按需 1m 成交歷史複用 Spot 公共 `klines`，保持獨立市場身份，不讀取借貸費率或啓動訂閱；見[分鐘歷史契約](public-market-pollers.md#按需分鐘成交歷史)。

表單一次性查詢與 Spot 共用公開 `GET /api/v3/ticker/price?symbol=...` 和單 symbol `exchangeInfo` 請求，保留 Cross Margin 獨立市場身份及規則過濾；返回規則和正數成交價，不啓動訂閱或寫 Store/隊列。

| Adapter 名字 | WS 接入 | REST 接入 |
|---|---|---|
| `BinanceCrossMarginMarketDataAdapter` | 獨立生命週期複用 Spot `<symbol>@bookTicker` → 同幀 BidPrice、BidSize、AskPrice、AskSize | Spot `exchangeInfo`/latest/24h/K 線；簽名 `next-hourly-interest-rate` 與 `interestRateHistory` |

Cross Margin 沒有獨立公共價格簿，價格和成交量來自 Spot API，但 `pair` 使用 `binance:cross_margin:*`，連接、watched、Frame Queue 和 Consumer 均不與 Spot 共享；兩條管線最終按不同市場身份匯入同一個 TickStore 與 MarketStore。元數據只發布已訂閱且 `isMarginTradingAllowed=true` 的 symbol。

輪詢分檔與 Spot 一致：訂閱變化時讀取 exchangeInfo 並只發布 watched 元數據；BBO 僅由 WS 提供，latest、24h volume 與 K 線爲 30 秒。公共 REST 的批次/端點各自異步調度、發佈和重試，BBO 不等待輔助行情、歷史或元數據；訂閱變化與退出可取消請求。獨立的簽名借貸費率與歷史任務每 30 秒讀取；失敗按統一帶抖動序列退避。需要 `BINANCE_MARGIN_API_KEY` 與 `BINANCE_MARGIN_SECRET_KEY`，只讀行情在憑據缺失時繼續運行，利率支線上報 ProtocolError。


## 借貸費率語義
| 輸出 | 上游字段 | 歸一化 | 正負號 |
|---|---|---|---|
| InterestBaseRateNext / InterestQuoteRateNext | `nextHourlyInterestRate` | 已是小時費率，不再縮放 | 正數表示借款人應付成本；不按多空或現金流方向翻轉符號 |
| BaseBorrow / QuoteBorrow 歷史序列 | `dailyInterestRate` | `hourly_rate = dailyInterestRate / 24`，`period_ns=3_600_000_000_000` | `PositiveBorrowerPays`；正數仍表示借款成本 |

歷史點的 timestamp 轉爲 Unix 納秒並升序排列。系列 `time` 是最新歷史點，`timeliness=本機接收時間-time`。`source` 明確記錄 `dailyInterestRate ÷ 24`，防止下游再次小時化。

## 其他實時值的時間

Bid/Ask 價格和數量、Last、BaseVolume、QuoteVolume 與 [Binance Spot](binance-spot.md) 完全相同。下一小時借貸費率端點無業務事件時間，使用本機接收納秒且 `timeliness=0`。

該簽名邊界只獲取利率，不讀取餘額、可借額度、借還、倉位、訂單或劃轉。
