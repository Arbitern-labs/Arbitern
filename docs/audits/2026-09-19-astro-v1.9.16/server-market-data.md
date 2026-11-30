# 管理端行情、資金費展示與緩存

本章屬於 **astro-server/src/utils/services**，服務於頁面/管理 API 的展示。它不寫入交易核心的 BBO，不是[歷史資金費落賬](funding-history.md)，也不決定正常下單。特殊 venue 見[特殊展示服務](server-market-special.md)。路由及瀏覽器刷新另見[管理 API 與 UI](server-api-and-ui.md)。

## 返回值、單位和緩存

多數 `fetch*Data(symbol)` 返回二元數組 `[fundingDisplay,indexDiff]`：第一項爲 `費率百分數/週期小時h/上限百分數`，第二項爲標記價相對指數價的百分比偏離。通用異常回退爲 `["--/--/--","--"]`，失敗結果也帶當前時間寫入緩存；不能把無數據變成零費率。

`services/index.formatFundingFee(rate,divisor=0)`：`rate==="0"` 或 parseFloat(rate)===0 返回字符串 `"0"`；其餘將 parseFloat(rate) 按非零 divisor 相除，再乘100、toFixed(3)、parseFloat；原 rate 爲假值且非零特例返回 `"--"`。它有數字/字符串混合返回類型，不應在重建時假定恆爲 Number。

`calculateIndexDiff(mark,index)` 對缺值、非正、NaN 或指數零返回 `"--"`；正常輸出 `parseFloat(((mark-index)*100/index).toFixed(4))`。Backpack/KuCoin 的二元數組第二項固定 `"--"`。

各 symbol 展示緩存默認 **6666ms**，`age<6666` 命中。全市場目錄/輔助快照由 get* helper 緩存並複用在途 Promise：Binance fundingInfo、Gate contracts/tickers、Bitget tickers、Backpack markPrices/markets、KuCoin active contracts 均爲 **30000ms**。這些是請求驅動的 TTL，不能寫成每30秒必定請求。MEXC funding 配置爲 **60000ms**。併發的不同 symbol 可共享全市場目錄，但每個 symbol 展示緩存仍獨立。

## 公共 CEX 字段契約

下表路徑連接各交易所公共 API host；完整 URL 可從相應 fetch* 函數常量複覈。字段缺失時保留函數初始化的 `--` / 默認週期，不從別家或本地當前費率推算。

| venue / 函數 | 請求來源 | rate / 小時週期 / cap | 指數偏離來源 |
|---|---|---|---|
| Binance `fetchBinanceData` | fapi.binance.com `/fapi/v1/premiumIndex?symbol=` 與全市場 `/fapi/v1/fundingInfo`，併發 allSettled | lastFundingRate；匹配 symbol 的 fundingIntervalHours（初始化8）；adjustedFundingRateCap | markPrice、indexPrice |
| Aster `fetchAsterData` | fapi.asterdex.com `/fapi/v3/premiumIndex?symbol=` 與 `/fapi/v3/fundingInfo?symbol=` | lastFundingRate；fundingInfo 首項 fundingIntervalHours；fundingFeeCap | markPrice、indexPrice |
| Bybit `fetchBybitData` | api.bybit.com `/v5/market/tickers?category=linear&symbol=` | result.list[0].fundingRate；fundingIntervalHour；fundingCap | markPrice、indexPrice |
| Gate `fetchGateData` | api.gateio.ws `/api/v4/futures/usdt/contracts/` 與 `/api/v4/futures/usdt/tickers` 全量；coin 轉 `_USDT` 匹配 | ticker.funding_rate；contract.funding_interval/3600；funding_rate_limit | ticker.mark_price、index_price |
| Bitget `fetchBitgetData` | api.bitget.com `/api/v2/mix/market/current-fund-rate?productType=usdt-futures&symbol=` 與全量 `/api/v2/mix/market/tickers?productType=USDT-FUTURES` | data[0].fundingRate；parseInt(fundingRateInterval)；maxFundingRate | 匹配 ticker 的 markPrice、indexPrice |
| Backpack `fetchBpData` | api.backpack.exchange `/api/v1/markPrices` 與 `/api/v1/markets` | 匹配 symbol 的 fundingRate；固定1h；market.fundingRateUpperBound 先除10000再走百分數格式化 | 固定 `--` |
| HTX `fetchHtxData` | api.hbdm.com 的 swap_funding_rate、swap_query_elements、標記價1分鐘K線；指數接口 host 特別爲 api.hbdm.vn 的 swap_index | funding_rate；settle_period 僅在 parseInt 後非NaN且>0 時採用；funding_rate_cap | K線 close、index_price |
| KuCoin `fetchKucoinData` | api-futures.kucoin.com `/api/v1/contracts/active`，過濾開放合約，匹配 USDTM symbol | fundingFeeRate；parseInt(Number(fundingRateGranularity)/3600/1000)；fundingRateCap*100保留3位後去尾零 | 固定 `--` |
| MEXC `fetchMexcData` | api.mexc.com `/api/v1/contract/ticker?symbol=` 與 `/api/v1/contract/funding_rate/` 全量配置 | ticker.fundingRate；collectCycle||8；maxFundingRate | fairPrice、indexPrice |
| OKX `fetchOKXData` | www.okx.com `/api/v5/public/funding-rate?instId=`、`/api/v5/public/mark-price?instId=`、`/api/v5/market/index-tickers?instId=`，併發 allSettled | fundingRate；(Number(nextFundingTime)-Number(fundingTime))/3600000；maxFundingRate | markPx、idxPx |

Binance/Aster 的 premiumIndex 失敗會進入總回退；Binance fundingInfo 被 reject 也進入總回退，即使 premiumIndex 已成功。Bitget 的 funding 響應爲主要結果，ticker 無有效價格可只讓第二項保留 `--`；Backpack/KuCoin 同樣不憑缺少指數數據拋棄費率本身。具體異常不直接透傳第三方私有響應給交易核心。

OKX 分別檢查三項 HTTP/業務狀態，funding 的業務異常會記錄診斷；總異常字符串包含 `code=51001` 時，回退展示的 TTL 延長至 **120000ms**，其他異常仍 **6666ms**（`fetchOKXData@2573..2889`）。這隻緩存“找不到市場”的展示結果，不是全局暫停交易。

## Gate 未平倉額

`gateService` 模塊啓動 **123ms** 後調用 `getGateOpenInterest()` 預熱。後續僅按調用刷新：映射文件讀取間隔 **>33000ms**；公開合約 tickers 刷新間隔 **>180000ms** 且無在途請求。發起刷新後立即返回現有緩存，不等 HTTP；失敗保留舊數據，下一次調用可重試。

`realGetGateOpenInterest@126..244` 把 `Number(last)*Number(total_size)*Number(quanto_multiplier)` 按 contract 寫入內存 Map。`getGateOpenInterest` 默認查詢 ETHUSDT，補 USDT、轉大寫，再按本地幣種 map.source 轉 Gate `_USDT`；沒有值或解析異常返回0。這一展示輔助值不可當賬戶的真實持倉。

## 服務端 HTTP 行爲

`utils/httpDefaults` 與 core 的 Axios 實例不同：HTTP_DEFAULT_TIMEOUT_MS 默認 **15000**，HTTP_MAX_SOCKETS 默認 **64**，HTTP_MAX_FREE_SOCKETS 默認 **16**，來自環境變量 parseInt；創建 HTTP/HTTPS agent 並修改 Axios.defaults。

`utils/fetchBuffered` 同樣默認15000ms（先讀環境並校驗）；將調用者 signal 與 timeout signal 通過 AbortSignal.any 合併。await 響應後先完整讀 text，返回可複用 json()/text() 的包裝，避免消費者重複消費原始響應體。超時範圍包括體讀取，不僅取得響應頭；這也解釋了爲什麼服務代碼可在異常診斷中再次讀包裝後的響應。緩存命中不發起該請求。

## 複覈入口

通用緩存命中位於各 fetch* 入口；輔助目錄緩存入口爲 getFundingInfo/getContracts/getTickers/getMarkets/getActiveContracts/getMexcFundingConfig。字段計算重點：Binance@463..761、Bitget@558..702、Backpack@423..538、Gate@478..615、HTX@718..1336、KuCoin@371..552、MEXC@403..566、OKX@656..735及@2355後。原文件哈希和完整函數索引見[程序清單](program-inventory.json)。

## `/funding-fee` 單項、批量與併發隊列

`routes/funding-fee` 的 POST `/` 接受單項 `{ex,coin,type?,marketType?,dex?}` 或 `{items:[同結構...]}`。`type || marketType` 轉大寫後僅 `S` 表示現貨借幣利率，其他值歸爲 `F`；支持範圍由現貨 helper / Future supportedEx 與 CrossEx helper 判定。批量只取前 **200** 項，併發 `Promise.all`，保持輸入順序，每項失敗或不支持爲 `null`，不壓縮數組。隊列滿的項累計 `dropped`，非零時響應增加該計數和繁忙提示；超過前200項的截斷不計入 dropped。成功信封爲 `{code:0,data}`；單項缺ex/coin或不支持返回 `{code:-1,message:"BAD PARAM"}`；單項隊列滿返回 `{code:-1,msg:"server busy, please retry later"}`，其他總錯誤返回 code=-1及查看日誌提示。

每次路由訪問距上次讀映射 **>33000ms** 才嘗試同步加載 coins-map，失敗沿用舊映射。coin 轉大寫；非交割合約且無 USDT 後綴則追加 USDT。映射按 `exchange===ex && type===marketType && mapped===upperCoin.replace('USDT','')` 找首項，替換爲 source 後再次檢查/追加後綴。只有 ex=hl 才使用 dex，trim/lowercase 後僅接受 `xyz/hyna/para/mkts/io`，其他歸爲 undefined。

路由緩存鍵直接拼接 `marketType+ex+normalizedSymbol+(dex||'')`；命中需 data、ts 爲真且 age **<15550ms**。成功 helper 結果緩存，即使它是 `['--/--/--','--']`；拋異常的批量項直接返回null，不寫入該路由緩存。這個 **15.55s外層TTL** 可遮住上一節6.666s的內部展示緩存，不能把UI請求頻率等同於真實上游訪問頻率。

`fetchMarketRateData` 複用 `createKeyedRequestQueue()`：每個 underlying exchange 最多 **8** 個 active + **200** 個 waiting；同 `[group,requestKey]` 的在途請求共用同一個Promise。requestKey爲JSON數組 `[nativeCrossEx?原ex:underlyingEx,symbol,type,dex||'']`。CrossEx native funding使用 gate 隊列組，其他CrossEx按 underlying歸組；Spot走借幣利率helper，Future先處理native CrossEx，再識別交割，最後分發普通/特殊費率helper。沒有額外固定發起間隔。

隊列從 **run調用時** 計 **9000ms** 截止，包含等待；滿時立即以 `QUEUE_FULL` reject。超時以 `REQUEST_TIMEOUT` reject；尚未啓動的任務從等待隊列及inflight刪除。已啓動任務超時不會取消底層HTTP，也不會提前釋放active或inflight；等其真實完成後finally清timer、刪inflight、active減一併FIFO啓動下一項，空閒組刪除。重建時若把超時等價爲取消HTTP，會改變併發佔用和後續同key請求行爲。證據：`keyedRequestQueue.createKeyedRequestQueue@24..56`、`run@81..228/@293..415`、`start@52..275`及超時閉包。

交割識別：Binance `^[A-Z0-9]+USDT_\d{6}$`、Bybit `USDT-\d{1,2}[A-Z]{3}\d{2}$`、OKX `^[A-Z0-9]+-USD_UM-\d{6}$`、Gate `_USDT_\d{8}$`。`fetchDeliveryData` 不查詢資金費，返回 `['--/--/--',indexDiff]`：Binance premiumIndex取markPrice/indexPrice；Bybit linear tickers取result.list[0]同名字段；Gate `/api/v4/delivery/usdt/contracts/{symbol}`取mark_price/index_price；OKX先 `/api/v5/public/mark-price?instType=FUTURES&instId=` 取data[0].markPx，再剝離到期後綴查詢index-tickers取idxPx。此處formatIndexDiff只要求兩值有限且index>0，計算 `(mark-index)*100/index` 保留4位再parseFloat；不能套用另一個要求mark>0的服務helper。證據：`funding-fee.isDeliverySymbol@0..123`、`fetchDeliveryData@22..621`、`formatIndexDiff@18..97`、`fetchOneFundingFeeForBatch@311..697`、POST閉包@188..440/@853..1141。
