# 共享後臺服務、風控顯示與通知

這些組件與[正常交易狀態機](state-machine.md)、[賬戶私有流](accounts-and-private-streams.md)相鄰，但不能把“更新顯示/通知”誤寫成“自動下單”。證據位置默認在 `astro-core/src/`，偏移爲函數內字節碼。

## 公共 HTTP 與時間測量

`utils/axios-client` 建立共享 HTTPS agent：keepAlive=true、keepAliveMsecs=30000、maxSockets=30、maxFreeSockets=5、timeout=10000；Axios 默認 timeout=10000、maxRedirects=3。只有實際引用此實例的調用受這些默認值約束，各 venue 顯式配置與原生 fetch/WS 不自動繼承。

`utils/index.fetchExchangeServerTimeSkew@0..285` 在請求前記 t0，await fetch 和 JSON 後記 t1；HTTP 非成功、異常或 selector 輸出不是 number 返回 null。輸出 `skewMs=serverTs-(t0+t1)/2`、`rttMs=t1-t0`。它是一次測量 helper，本身不安裝定時器，也不修改系統時鐘。

## 平臺幣及手續費折價價格

`monitor/price-monitor` 的緩存對象保存 p、t，初始 t=0：

| 幣 | 初始 p | 請求 |
|---|---:|---|
| ETH | 1966 | Binance `/api/v3/ticker/price?symbol=ETHUSDT` |
| SOL | 81 | 同上，SOLUSDT |
| BNB | 601 | 同上，BNBUSDT |
| GT | 17.4 | Gate `/api/v4/spot/tickers?currency_pair=GT_USDT` |
| BGB | 4.4 | Bitget `/api/v2/spot/market/tickers?symbol=BGBUSDT` |
| MX | 1.88 | MEXC `/api/v3/avgPrice?symbol=MXUSDT` |
| ASTER | 1.5 | Aster `/api/v3/ticker/price?symbol=ASTERUSDT` |

模塊啓動 **2222ms** 後各查詢一次。`getCoinPrice` 補 USDT 後綴，返回已有 p 或 0；僅 t 非零且年齡 **>300000ms** 時，先寫 t=now，再發起異步刷新，本次仍返回舊價。初次請求一直失敗、t 留在 0 時，不觸發這個按需刷新。樣本的 SOL 過期分支調用 **requestETHPrice**（`getCoinPrice@118..130`），這是可觀察代碼行爲，不在還原時悄悄改正。

## 清算距離、ADL、MMR 與顯示緩存

`utils/risk.updateExchangeLiq` 接收 exchange/symbol/direction、標記/清算價格、ADL、可選顯式比例和強制刷新標誌。顯式比例有限時優先；否則兩個價格均正時算 `abs(mark-liq)/mark`，保留 4 位；缺少有效價格時爲 999，並限制最大 999。清算價爲 0 且沒有顯式比例時移除該倉位的 LIQ/ADL 項；其餘寫共享狀態。`getCachedExchangeLiqKeys` 彙總緩存鍵，供賬戶全量刷新刪除已消失倉位。

普通日誌/文件緩存按倉位鍵節流 **8000ms**，強制更新及清空分支可繞過；當配置 `LIQ_WARNING` 有效且 `100*ratio <= threshold` 時告警，告警另受全局 **>8000ms** 間隔約束。display-only 集合爲 **hl、lighter、rh-lighter**；消費者必須保留“展示數值”與“可用於自動風控”的區別，不能將此集合改成交易所不可用。

`updateExchangeMMR` 按交易所 **8000ms** 節流；極小正值 `<0.0001001` 的顯示寫成 0.0001。配置 MMR_WARNING 有效且 `100*ratio >= threshold` 時通知，獨立共享告警間隔 **>8000ms**。更新會寫該交易所緩存文件。自動處理的實際調用和清算成交處理見賬戶章。

`updateFuturePrice/updateSpotPrice/updatePairProfit` 用 **9555ms** 限制輸出；global.fPrices/sPrices/pairProfit 的該層 Map 存的是上次輸出時間，不是可當行情源使用的最新價格。pairProfit 絕對值 >=10 時截斷整數，否則保留一位。

## 頻率窗口與本地下單限流

`utils/frequency-monitor.FrequencyMonitor` 默認窗口 **160** 個時間戳；輸入時間必須嚴格大於最新項，否則忽略。窗口滿後覆蓋最舊項。少於兩項返回 0，否則 `getAverageInterval=(last-first)/(count-1)`；不是固定時間窗口的每秒計數，也不丟棄長時間未更新的舊樣本。

`utils/ring-rate-limiter` 用大小爲 burst 的 Float64Array 環保存下單時間。`canOrder(now)` 在 count<burst 或 `now-timestamps[head]>=windowMs` 時允許；`record(now)` 寫 head、head=(head+1)%burst、count 最大爲 burst。它不等待、不排隊；各 venue 的 burst/window 及調用失敗行爲見對應下單章節。

## 比值價格告警

`utils/ratio-price-alert` 先把 ratio、regressionValue 解析爲有限正數；rateMultiply 無效時回退 1。顯示值爲 `x=ratio*rateMultiply`；無有效 regressionValue 時直接使用 x，否則 `200*(regressionValue-x)/(regressionValue+x)`。greater/less 的閾值也通過同一轉換，再判斷 open 或 close 任一顯示值嚴格 > / < 閾值。正負方向不得直接拿原始 ratio 比較替代。

`evaluateRatioPriceAlerts@0..207` 返回 greater、less 和兩個標籤；迴歸顯示保留 2 位加 `%`，普通值保留至 12 位並去末尾零，無效顯示 `--`。`shouldTriggerPriceChangeAlert` 要求閾值爲有限正數；第四參爲真時任一有效變化量 `>threshold`，否則任一 `abs(change)>threshold`。等於閾值不觸發。

## 持倉上限與 VIP 狀態

`utils/vip.getCurrentHold@0..327` 每 **8000ms** 最多重算一次：遍歷未 deleted 的卡片，累計 `(A_qty*A_avgOpen + B_qty*B_avgOpen)/2`；每腿缺數量或均價時不計該腿。`checkHoldLimit@0..136` 在 MAX_HOLD 爲假值時直接允許；否則比較 **2*getCurrentHold()>MAX_HOLD**，超過返回 false，告警最多每 **120000ms** 一次。這裏用開倉成本價，不是按當前行情估值；卡片暫停不等於 deleted。

`vipBuy@0..1` 在此樣本恆返回 true。`loadVIPInfo` 讀取 `config/google.json` 的 data/sig，校驗簽名後 base64 解碼 data，賦 uid/vip/expire；expire 爲 0 或當前秒數已超過 expire 時 vip=0。文件和解析異常被捕獲。規格保留狀態與失敗語義，不記錄授權材料、賬戶值或簽名密鑰。

## 通知排隊

`utils/rest-api.fsSubscribe(url,text,warning=false)` 可同步輸出 `[uiw]-` 日誌，然後向內存隊列添加飛書/Bark 項。渠道要求 URL 非空且對應 `_ENABLED !== false`；warning 決定 ROBOT/WARNING 配置，Bark 另帶 critical。明確傳入的自定義 URL 與預設渠道 URL 的分支應保留。

距離上次實際發送 **>888ms** 時按 `feishu|URL` / `bark|URL` 合併隊列，同組文字以雙換行連接，warning/critical 取 OR；清空隊列後發起發送。未到間隔且沒有等待定時器時，設 **954ms（888+66）** timeout，再調用 fsSubscribe 消費隊列；並非精確每 888ms 固定輪詢。飛書單條文字長度 >=20480 時截取前18432並加省略號。發送失敗沒有持久 outbox，不能承諾進程重啓補發。`realFsSubscribe` 負責實際 HTTP 和可選官方簽名；完整渠道 URL 不進入本規格。

## 發佈完整性檢查

大量模塊尾部重複 CRC 校驗和 banner 調用。失敗分支可安裝 **111ms** 的持續內存分配，並替換 crypto.createHmac，使部分調用的 key 追加空格。這是完整性失敗分支，不是行情心跳、正常清理或正常業務重試。規格集中記錄一次；重建交易行爲不需要複製每個模塊相同的包裝，但覈對發佈樣本時不能把這條分支作爲正常運行節拍。
