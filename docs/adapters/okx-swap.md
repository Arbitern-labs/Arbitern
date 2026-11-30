# OKX Swap Adapter

## 賬戶風險

賬戶 REST `/api/v5/account/balance` 與私有 `account` WS 的 `mgnRatio` 是交易所定義的
`adjusted equity / maintenance margin`。兩條路徑都保留原始值爲
`AccountEquityToMaintenance`，舊的 `liquidation_probability` 僅繼續使用其倒數兼容語義；字段缺失或爲空時保持不可用，不從倉位或餘額推算。該字段的適用範圍由 OKX 賬戶模式決定，普通現貨賬戶沒有合約維持保證金比率。

## 訂單執行

Swap 的 Limit 請求繼續發送 `ordType=limit`、`px` 和原有時效；Market 請求發送 `ordType=market` 並省略 `px`。執行邊界仍把基礎幣數量按該 instrument 的 `ctVal` 轉爲合約張數，並要求已初始化的雙向持倉模式和 `posSide=long|short`，因此市價請求不會改變合約數量或方向語義。Spot 的現金市價買單由共享訂單編碼發送基礎幣 `sz` 和 `tgtCcy=base_ccy`，不啓用借幣。詳見 [OKX Trade API](https://www.okx.com/docs-v5/en/#rest-api-trade-place-order)。

## 接入

支持獨立的按需 1m 成交歷史查詢，讀取 `history-candles` 並向前分頁，不經過常駐 100 點緩存；Spot/Cross Margin 共用該讀取邏輯並保留成交量單位差異。見[分鐘歷史契約](public-market-pollers.md#按需分鐘成交歷史)。

表單一次性查詢讀取公開 `GET /api/v5/market/ticker?instId=...` 與 `GET /api/v5/public/instruments?instType=SWAP&instId=...`，複用現有解析，返回精確 SWAP 的規則和正數 `last`；不啓動訂閱或寫 Store/隊列。

| Adapter 名字 | WS 接入 | REST 接入 |
|---|---|---|
| `OkxSwapMarketDataAdapter` | `bbo-tbt` → 同幀 BidPrice、BidSize、AskPrice、AskSize；`trades` → LastPrice | 已訂閱 SWAP 的 funding-rate、open-interest、mark-price、index-tickers、instrument metadata、1m history-candles 與 funding-rate-history |

Adapter 內部只有一個 `watch<HashSet<Subscription>>`，WS session 與 REST poller 都讀取它。完整 BBO 只由 WS `bbo-tbt` 提供，無 REST 預熱或兜底；last/mark/index/premium/funding、volume、OI、funding bounds/interval/next time、K 線和資金費率歷史每 30 秒。輔助端點、歷史端點與 metadata 獨立調度，輔助爲 instrument × 5 個端點、最多 16 個請求，歷史爲 instrument × Kline/FundingHistory、最多 8 個請求；每個結果完成就發佈，不等待同幣種其他端點或整輪最慢請求。只有 index-tickers 等待自身 index mapping。`GET /api/v5/public/instruments?instType=SWAP` 在訂閱變化時讀取。各請求獨立計時和帶抖動退避；訂閱變化/退出可取消在途請求，接收時間在響應 body 讀完後記錄。

## 實時值來源與時間

| TickType | 來源 | `time` / `timeliness` |
|---|---|---|
| BidPrice / BidSize / AskPrice / AskSize | WS `bbo-tbt`，價量在同一 MarketFrame；數量爲張數 × `ctVal` 的基礎幣數量 | data.ts 毫秒轉納秒 / `received-time` |
| LastPrice | WS `trades`，buy/sell 都歸一化爲成交價 | trade ts 轉納秒 / `received-time` |
| BaseVolume | REST `/api/v5/market/ticker` 的 `volCcy24h`；SWAP 語義爲 base currency 24h 滾動量 | `ts` 毫秒轉納秒 / `received-time` |
| MarkPrice | REST `/api/v5/public/mark-price` 的 `markPx` | `ts` 毫秒轉納秒 / `received-time` |
| IndexPrice | REST `/api/v5/market/index-tickers` 的 `idxPx`；SWAP instrument 去掉 `-SWAP` 構造指數 instrument | `ts` 毫秒轉納秒 / `received-time` |
| BaseOpenInterest / QuoteOpenInterest | REST `/api/v5/public/open-interest` 的 `oiCcy` / `oiUsd` | `ts` 毫秒轉納秒 / `received-time` |
| FundingRateNext / FundingRateUpper / FundingRateLower | REST `/api/v5/public/funding-rate` 的 `fundingRate` / `maxFundingRate` / `minFundingRate` | 響應 `ts` 毫秒轉納秒 / `received-time` |
| SettleTimeNext / SettleInterval | `fundingTime × 1_000_000` / `(nextFundingTime-fundingTime) × 1_000_000` | 數值本身與幀時間均爲納秒 |
| PremiumIndex | REST funding-rate 的 `premium` | 響應 `ts` 毫秒轉納秒 / `received-time` |

同一 REST 響應最多隻能放四個值，因此資費響應拆成兩個原子幀：費率/上下限/下次結算時間一幀，溢價/結算週期一幀。兩幀使用相同 `time_ns` 與 `timeliness_ns`，最終寫入不同 TickType 固定槽。

OKX SWAP ticker 不提供 24h quote currency 成交額字段（`volCcy24h` 在衍生品中是 base currency，`vol24h` 是合約張數）。因此實時 `QuoteVolume` 保持缺失，不使用 `BaseVolume × LastPrice` 冒充真實 24h 成交額；K 線仍保留交易所直接提供的區間 `volCcyQuote`。

## ReferenceData

- InstrumentMetadata：讀取 base/quote/settle、`ctVal` 合約乘數、`ctValCcy` 乘數資產、tickSz/lotSz/minSz/maxMktSz 和 state；端點無 server time，因此 `time=received`、`timeliness=0`。
- 數量單位：`lotSz/minSz/maxMktSz` 與 `bbo-tbt` 檔位數量都是合約張數，Adapter 統一乘 `ctVal` 輸出基礎幣數量（與 Astro `lotSz×ctVal`、`maxMktSz×ctVal` 一致），和賬戶、執行路徑同單位；缺 `ctVal` 的合約不輸出數量規則。WS 在訂閱前一次讀取完整 SWAP 目錄緩存 `ctVal`，讀取失敗按斷線退避重連，缺乘數的 BBO 視爲協議錯誤而不按張數發佈。修復前 lotSz/minSz/maxMktSz 按張直接使用，`ctVal≠1` 時最小下單塊會被 maxMktSz 截小，導致對腿名義低於 minNotional（如 2026-10-16 dev 的 DOOD 卡片持續 `opening-leg-below-minimum`）。
- KlineSeries：只接受 confirm=`1` 的閉合 1m K 線；`volCcy` 爲 base volume，`volCcyQuote` 爲 quote volume。
- Funding 歷史：`fundingTime` 轉納秒並升序；正數語義爲 `PositiveLongPaysShort`，週期由相鄰歷史點推導。

## 共用執行身份與錯誤碼（2026-09-22）

Spot、Cross Margin、Swap/Futures 包裝共用 `execution/shared/order.rs`。按[官方下單文檔](https://www.okx.com/docs-v5/en/#order-book-trading-trade-post-place-order)，`clOrdId` 爲 1–32 位 ASCII 字母數字；提交和僅用客戶端 ID 的 query/cancel 在網絡調用前校驗，已有 `ordId` 仍優先使用。單單響應同時檢查頂層 `code` 與失敗行 `sCode/sMsg`，不能以 `code=1` 的籠統提示覆蓋具體錯誤。`51000` 是明確參數拒絕，映射爲 `InvalidOrder`；不把查詢參數錯誤當作原單終態。[官方 FAQ](https://www.okx.com/en-ar/help/api-faq)明確 `50004` 結果未知，因此該碼及未分類拒絕繼續保留原 ID，不能當作零成交或換單重發。
