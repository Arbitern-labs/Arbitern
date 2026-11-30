# Binance USDⓈ-M Futures Adapter

## 接入

支持獨立的按需 1m 成交歷史查詢，讀取 `/fapi/v1/klines` 並按窗口分頁，不啓動行情任務；見[分鐘歷史契約](public-market-pollers.md#按需分鐘成交歷史)。

表單一次性查詢併發讀取公開 `GET /fapi/v2/ticker/price?symbol=...` 與 `GET /fapi/v1/exchangeInfo`，精確篩選 instrument 後返回規則和正數 `price`；不啓動訂閱、不寫 Store/隊列，正常行情週期不變。

| Adapter 名字 | WS 接入 | REST 接入 |
|---|---|---|
| `BinanceUsdmFuturesMarketDataAdapter` | `fstream` `<symbol>@bookTicker` → 同幀 BidPrice、BidSize、AskPrice、AskSize | `exchangeInfo`；watched price、premiumIndex、24hr、OI、fundingInfo、1m K 線、fundingRate 歷史 |

訂閱變化時讀取 `exchangeInfo`。BBO 僅由 WS 提供，無 REST 預熱或兜底；last/mark/index/premium/funding、24h volume、OI、fundingInfo、K 線和歷史資金費率每 30 秒。輔助行情、K 線/歷史費率、全市場 fundingInfo、元數據獨立調度，每個 symbol/端點各自發布、計時和退避，不等待整輪最慢請求。只有 quote OI 的計算保留對本次 mark 的依賴：premiumIndex 與 openInterest 併發請求，premium 響應先發布，再合成 OI；這組依賴不阻塞 BBO 或其他端點。成功週期從各請求開始時間計算，失敗按約 1/2/4/8/16/30 秒帶抖動重試。訂閱變化和退出取消在途請求，響應 body 讀完後記錄接收時間。

## 賬戶模式分流

賬戶發現結果會持久化 `Classic` 或 `Portfolio Margin` 模式，運行時按當前產品選擇端點，不把 Spot 錢包和合約錢包混爲一個賬戶快照：

- Classic USDⓈ-M：`GET /fapi/v3/account`，讀取 `walletBalance`/`availableBalance` 與 `positions`。
- Portfolio Margin USDⓈ-M：併發讀取 `GET /papi/v1/um/positionRisk` 與 `GET /papi/v1/um/positionSide/dual`；前者只讀取 UM 倉位，後者決定倉位鍵是 `OneWay` 還是獨立 `Long/Short`。雙向模式即使當前空倉也必須生成兩側零倉位，不能把 `BOTH=0` 誤投影成單向模式。統一賬戶錢包不投影爲 `MarketType::UsdmFutures` 餘額。
- Binance Spot 無論賬戶是否爲 Portfolio Margin，都由獨立 Spot Adapter 讀取 `GET /api/v3/account`，餘額歸屬 `MarketType::Spot`。

PM UM 快照通過 `covered_positions` 聲明合約產品範圍，`covered_balance_markets` 保持爲空。AccountMirror 接受倉位或餘額覆蓋範圍內的賬戶風險；不會爲了接收 `uniMMR` 擴大錢包覆蓋或清零 Spot 餘額。

Portfolio Margin 的 `/papi/v1/account` 同時提供賬戶級 `uniMMR`。它按原生權益/維持保證金方向寫入 `AccountEquityToMaintenance`，Engine 在 Astro 風控計算時取倒數；私有流 `riskLevelChange.u` 使用同一解析器和同一原生單位。`accountEquity` 仍只用於獨立錢包權益查詢，不進入 USDⓈ-M 產品餘額鏡像。普通 USDⓈ-M 不用 `totalMaintMargin` 等字段推算賬戶風險比例。PM 私有流繼續使用 PAPI ListenKey，並按 `fs=UM/CM` 在 Adapter 邊界只接收當前產品的事件；UM 的賬戶更新只產生倉位、訂單、成交和資金費事實，不把統一錢包餘額當作合約產品餘額。

USDⓈ-M 執行 Adapter 在初始化時讀取並緩存對應賬戶的持倉模式，檢查通過前不註冊執行端口或發佈產品就緒。prepare/submit 只讀取緩存，未初始化即拒絕，不在首筆交易補做模式探測。當前合約執行強制 Hedge Mode，只接受 `positionSide=LONG/SHORT`；One-way Mode 或 `BOTH` 訂單在下單前返回 `InvalidOrder`，提示用戶在交易所切換後停用再啓用賬戶產品；程序不修改持倉模式。Hedge Mode 的平倉仍不發送 Binance 禁止的原生 `reduceOnly` 字段，而由方向與 `positionSide` 表達。

## 風險 brackets 回退

Binance 的賬戶級 leverage brackets 是簽名賬戶數據，且會受到用戶、倉位和槓桿配置影響；公共行情 Adapter 不調用它。統一元數據把公開 `exchangeInfo` 中的 `MARKET_LOT_SIZE.maxQty`、`MIN_NOTIONAL/notional` 等下單過濾器作爲回退，並標記 `risk_limit_source=exchange_filters_fallback`。

這項回退只回答公開下單邊界，不能被解釋爲維持保證金率、強平檔位或真實賬戶最大頭寸。策略/執行層將來接入賬戶 bracket 後必須用獨立來源覆蓋，不能與該回退合併成僞造 bracket。

## 下單

`BinanceUsdmFuturesOrderAdapter` 按賬戶模式使用 `/papi/v1/um/order` 或 `/fapi/v3/order`。Limit
訂單發送 `type=LIMIT`、`timeInForce`、價格和 base `quantity`；Market 訂單發送 `type=MARKET`
與 base `quantity`，省略 `price` 和 `timeInForce`。兩種訂單都保留 Hedge Mode 的 `positionSide`，
`limit_price` 在 Market 請求中只作爲 BBO 參考。

Portfolio Margin 的 `/papi/v1/um/order` 在收到數值錯誤碼 `-4131`（流動性不足）時立即重試一次；重試重新計算簽名和時間戳，但保留原始 `newClientOrderId`。第二次仍爲 `-4131` 即返回拒絕。Classic `/fapi` 路徑以及其他錯誤碼不觸發這條重試。

## 實時值來源、時間和公式

| TickType | 來源 / 公式 | `time` / `timeliness` |
|---|---|---|
| BidPrice / BidSize / AskPrice / AskSize | WS `bookTicker`，四值同一 MarketFrame | 交易所 `T` 優先、否則 `E`，轉納秒 / `received-time` |
| LastPrice | `fapi/v2/ticker/price.price` | response time / `received-time` |
| MarkPrice / IndexPrice | `premiumIndex.markPrice/indexPrice` | response time / `received-time` |
| FundingRateNext | `premiumIndex.lastFundingRate`；字段名雖是 last，當前契約沿用既有 TickType | response time / `received-time` |
| SettleTimeNext | `nextFundingTime × 1_000_000`，value 本身是未來 Unix 納秒 | 幀 time 仍爲 premiumIndex response time / `received-time` |
| BaseVolume / QuoteVolume | `ticker/24hr.volume/quoteVolume` | closeTime / `received-closeTime` |
| BaseOpenInterest | `openInterest`（base 數量） | OI response time / `received-time` |
| QuoteOpenInterest | `openInterest × 本輪 markPrice` | 與 OI 相同；mark 失敗時不產生 |
| FundingRateUpper / Lower | `fundingInfo.adjustedFundingRateCap/Floor` | 端點無時間：本機接收納秒 / 0 |
| SettleInterval | `fundingIntervalHours × 3_600_000_000_000`，value 是納秒時長 | 端點無時間：本機接收納秒 / 0 |

`fundingInfo` 只返回費率上限、下限或週期發生調整的 symbol；沒有返回不能當成零或默認 8 小時。

## ReferenceData

- InstrumentMetadata：`GET /fapi/v1/exchangeInfo`，區分 perpetual/delivery，結算資產取 marginAsset。
- KlineSeries：watched `GET /fapi/v1/klines?interval=1m&limit=100`，僅閉合 K 線。
- Funding 歷史：watched `GET /fapi/v1/fundingRate?limit=100`，正數語義爲 `PositiveLongPaysShort`；週期從相鄰點時間差推導。
