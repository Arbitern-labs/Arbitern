# Astro v1.9.16 借幣任務、借貸接口與借款利率審計

返回[總入口](README.md)。

本文還原固定發佈包 `astro-server` 的借幣任務、管理路由、借貸適配器和現貨借款利率服務。證據來自 `/tmp/astro-spec-full` 中與 `borrowTasks`、`exchangeBorrow`、`borrowRateService`、`routes/borrow` 對應的 cachedData 反彙編；沒有啓動 server、登錄管理端或調用真實交易所。文中的 `模塊::函數 @N` 是函數內部字節碼偏移，不是源碼行號。管理認證和前端調用入口見[管理 API、認證與管理 UI](server-api-and-ui.md)。

## 組件邊界與可見狀態

借幣任務由 `utils/borrowTasks` 管理，交易所協議由 `utils/exchangeBorrow` 管理，頁面借款利率由 `utils/services/borrowRateService` 管理；`routes/borrow` 只負責管理操作和 SOCKS5 連通性測試。借幣任務不是交易核心的訂單、成交或賬戶事實。

`borrowTasks` 的狀態分成以下幾類：

| 狀態 | 位置和語義 |
|---|---|
| 任務列表 | `data/borrow.json`；首次 `getBorrowTasks()` 時懶加載。有效 JSON 且頂層爲數組才裝入內存。 |
| 內存列表 | `memoryTasks`；進程內 worker 和路由讀寫同一數組。讀取/解析失敗會打印錯誤並重置爲空數組，同時把 `isLoaded` 置爲 true。 |
| 運行鎖 | `runningSet`，鍵爲 `${exchange}_${id}`；防止同一交易所和任務 id 重疊執行。它不持久化。 |
| 節流時間 | `lastBorrowMap`，同樣按 `${exchange}_${id}` 鍵保存最近開始時間；不持久化。Binance/Bybit/Gate/Bitget/OKX 的開始間隔均爲 **5000ms**（模塊@222的固定對象）；其它鍵缺省60000ms。OKX有間隔項不表示startBorrow有OKX執行分支。 |
| 派生結果 | 成功返回的 `price` 和 `borrowedAmount` 寫回任務爲 `lastBorrowPrice`、`borrowedAmount`；編輯任務時這三個派生字段會從輸入中排除，避免管理編輯覆蓋它們。 |

保存時創建數據目錄，並以 `JSON.stringify(tasks, null, 2)` 同步寫入 UTF-8 `borrow.json`。寫入異常只打印 `Failed to save borrow tasks`，沒有事務、備份或持久化錯誤返回。文件損壞因此會在下一次進程使用時變成空列表，不能把文件當作不可丟失的借款賬本。

## 任務生命週期和調度

模塊啓動後註冊一個 **200ms** 的 `setInterval` worker。worker 讀取任務數組，遍歷並調用內部 `dealWithBorrowTask(...).catch(...)`，**不 await 每個任務**；它只處理有 `id`、`exchange` 且 `status !== false` 的任務。`status: false` 是停止該任務的開關，缺少 status 或其它真值仍會被調度。

每次調度先按任務 id/交易所檢查最近開始時間；距上次開始未達到該交易所間隔時跳過。通過間隔檢查後加入 `runningSet`，調用 `startBorrow(task, updateBorrowTask)`；第2個參數是進度保存回調，代理由venue helper另行選擇，隨後刪除運行鎖。開始時間在調用前寫入，所以一次失敗也會受到該間隔限制；沒有獨立的重試次數、退避狀態或“借款已完成”狀態。

成功結果必須同時有 `price` 和 `borrowedAmount` 纔會通過 `updateBorrowTask` 寫回 `lastBorrowPrice`、`borrowedAmount`。Binance 的 startBorrow 正常返回後均額外等待 **18000ms**，即使未返回有效成功結果也等待，然後 finally 才刪除本任務鎖（dealWithBorrowTask@249–376、@852–865）。其它任務仍能運行；這個等待不是成交確認或全局worker阻塞。

`startBorrow` 異常會記錄任務、請求/響應摘要；響應中 `code === -1021` 有特殊的靜默分支。其它異常在 `onlyNotifySuccess !== true` 時發送飛書失敗通知並調用 `addWarning`，然後清除運行鎖。venue helper 自身對失敗通常還等待 **30000ms** 後重新拋出；worker 下一次是否再次嘗試仍由任務開關和交易所間隔決定。未發現自動把任務改成 false、刪除任務或把失敗寫入獨立持久表的路徑。

新增任務的規範化和限制由 `addBorrowTask` 完成：任務必須爲對象、id 不能重複、`coin` 必須存在；coin 先 `trim().toUpperCase()`，再刪除字符串中的 `USDT`；只有嚴格爲 `true` 的 `onlyNotifySuccess` 才保留爲 true；`parseInt(totalBorrowUsdt)` 必須不少於 **20**。成功後追加到內存數組並保存。編輯沿用 coin 和總額校驗，保留舊任務的 `borrowedAmount`、`depositUSDT`、`lastBorrowPrice`，再調用更新保存。刪除按 id 過濾，只有列表長度變化才保存。

## 管理路由

兩個 POST 路由都掛在 borrow router 下並經過 `commonMiddlewares`；完整管理前綴、認證、CSRF 和實際默認路徑見[管理 API、認證與管理 UI](server-api-and-ui.md)。body 缺省爲空對象；action 不在允許列表時返回 HTTP 400 JSON 錯誤。

| 路徑 | action | 行爲 |
|---|---|---|
| `/socks5-action` | `test` | 從 `data/socks5.json` 讀取代理，按請求 id 選擇配置；以 `socks5h://[編碼後的 username:password@]host:port` 構造 `SocksProxyAgent`，並行請求配置目標 URL，單次超時 **8000ms**，返回失敗代理名稱/錯誤摘要。超時由 AbortController 取消。 |
| `/socks5-action` | `list` | 讀取 `socks5.json`，返回 `{data: ...}`。 |
| `/socks5-action` | `delete` / `add` / `edit` | 按 id 刪除、追加或覆蓋代理配置；add 達到 **20** 條或 id 重複時返回參數錯誤；edit 需要 `obj.id` 且找不到目標時返回參數錯誤；成功後寫 JSON。 |
| `/borrow-action` | `list` | 返回 `{data: getBorrowTasks()}`。 |
| `/borrow-action` | `delete` | 需要 body `id`，調用 `deleteBorrowTask(id)`。 |
| `/borrow-action` | `add` | 需要 body `obj`；路由先限制任務數最多 **50**，然後調用 `addBorrowTask(obj)`。底層還執行 id、coin 和總額校驗。 |
| `/borrow-action` | `edit` | 需要 body `obj.id`，調用 `editBorrowTask(obj)`；底層校驗失敗或 id 不存在時返回參數錯誤。 |

borrow 路由沒有 `test` action；借款測試、借款執行和實際成功結果不是同一件事。HTTP JSON 成功只表示管理函數返回，不表示外部借貸已確認或資金已到賬。路由、任務 worker 和交易所 helper 共享文件和內存狀態，重啓時只恢復 `borrow.json` 中保存的任務字段。

## 借貸執行的共同行爲

`exchangeBorrow::startBorrow` 按嚴格小寫的 `exchange` 分發：`binance + type=vip` 走 Binance VIP 借款；其餘 Binance 走普通 cross/isolated；Gate、Bitget、Bybit 各走自己的 helper；不支持的 venue 只打印日誌並返回。各 helper 會校驗 id、coin、type 和安全 keys，通過代理 id 選擇 SOCKS agent。

四個實際執行 venue 共享這些計算邊界：

* 總額默認按 `parseInt(totalBorrowUsdt)` 取值，缺省爲 20；`minAmountUsdt` 缺省爲 10，`leverageMultiplier` 缺省爲 2。槓桿小於 2 會記錄並返回。
* 需要的最小 USDT 近似爲 `parseInt(1.1 * totalBorrowUsdt / (leverageMultiplier - 1)) + 10`；低於該值時不繼續借款。該檢查是 helper 的本地數值檢查，不是交易所最終風控。
* helper 先取得現貨價格、支持的幣種/交易對、最大可借額、利率和步長，再把目標數量限制在可借額內，按 step 向下取整；缺少或過期數據通常進入 warning/返回路徑。
* `borrowAvaliable5min` 等可借額度緩存超過 **300000ms** 會視爲過期並刷新。餘額、價格、利率、最小借款量或 leverage 請求失敗會在 helper 內記錄；成功返回 `{price, borrowedAmount}`。
* `onlyNotifySuccess: true` 會讓若干“幣種不支持/可借額不足/利率不滿足”的 warning 分支繼續走檢查或減少外發通知；它不繞過簽名、keys、step、最小額或交易所 HTTP 錯誤。

### Gate

Gate 支持 `cross` 和 `isolated` 分支。價格來自 `GET https://api.gateio.ws/api/v4/spot/tickers?currency_pair=${coin}_USDT`；支持幣種來自 `/api/v4/margin/uni/currency_pairs`。cross 使用 `/api/v4/unified/borrowable?currency=${coin}`、`/api/v4/unified/estimate_rate?currencies=${coin}` 和 `/api/v4/unified/loans`；isolated 使用 `/api/v4/margin/uni/borrowable?currency=${coin}&currency_pair=${coin}_USDT`、`/api/v4/margin/uni/estimate_rate?currencies=${coin}` 和 `/api/v4/margin/uni/loans`。

請求使用 Gate HMAC-SHA512 簽名和 `KEY`、`Timestamp`、`SIGN` headers，並可附 SOCKS agent。最小借款量來自 `/api/v4/margin/uni/currency_pairs/${coin}_USDT` 的 `base_min_borrow_amount`。槓桿設置分別 POST `/api/v4/unified/leverage/user_currency_setting` 或 `/api/v4/margin/leverage/user_market_setting`，其調用有約 **300000ms** 的緩存/限速保護。isolated 在需要時通過 `/api/v4/wallet/transfers` 將 USDT 從 spot 轉入 margin，保留本地計算的保證金儲備後才轉移，轉賬金額小於等於 5 時跳過。

### Binance 與 VIP

普通 Binance 支持 cross/isolated。交易對來自 `/sapi/v1/margin/allPairs` 或 `/sapi/v1/margin/isolated/allPairs`；步長來自 `/api/v3/exchangeInfo?symbol=${coin}USDT` 的 `stepSize`，價格來自 `/api/v3/ticker/price?symbol=${coin}USDT`，數量以 `floorToStep` 向下取整。isolated 的 USDT 轉賬 POST `/sapi/v1/margin/isolated/transfer`，最大可借額來自 `/sapi/v1/margin/maxBorrowable`，小時利率來自 `/sapi/v1/margin/next-hourly-interest-rate?asset=${coin}`；cross 借款 POST `https://papi.binance.com/papi/v1/marginLoan`，isolated 借款 POST `/sapi/v1/margin/borrow-repay`，請求含 `asset`、`amount`、`isIsolated=TRUE`、`symbol=${coin}USDT`、`type=BORROW`。

`type=vip` 走獨立 VIP 分支：先調用 `/api/v3/account` 取得賬戶信息，再讀取 `/sapi/v1/loan/vip/loanable/data`、`/sapi/v1/loan/vip/collateral/data`，最後 POST `/sapi/v1/loan/vip/borrow`，帶 `loanAccountId`、`loanCoin`、`loanAmount`。它和普通 marginLoan 的額度/抵押物路徑不同；worker在Binance helper正常返回後等待18秒。

### Bybit

Bybit helper 使用 spot margin cross 路徑。價格來自 `GET https://api.bybit.com/v5/market/tickers?category=spot&symbol=${symbol}`，幣種/利率目錄來自 `/v5/spot-margin-trade/data?vipLevel=No%20VIP`，step 來自 `/v5/market/instruments-info?category=spot&symbol=${symbol}` 的 `lotSizeFilter.basePrecision`。最大可借額通過 `/v5/order/spot-borrow-check` 查詢，借款 POST `/v5/account/borrow`，JSON 至少含幣種和數量；另外按任務槓桿調用 `/v5/account/set-collateral-switch` 和 `/v5/spot-margin-trade/set-leverage`。借款利率使用目錄的 `hourlyBorrowRate`，數量按 step 向下取整。

### Bitget

Bitget 支持 crossed/isolated margin，統一賬戶路徑由 `isBitgetUnifiedAccount` 檢查並明確拒絕。價格來自 `/api/v2/spot/market/tickers?symbol=${symbol}`，幣種借款目錄來自 `/api/v3/market/margin-loans?coin=${coin}`，step 來自 `/api/v2/spot/public/symbols?symbol=${symbol}` 的 `quantityPrecision`。cross 最大借額和借款分別是 `/api/v2/margin/crossed/account/max-borrowable-amount` 與 `/api/v2/margin/crossed/account/borrow`；isolated 對應 `/api/v2/margin/isolated/account/max-borrowable-amount` 與 `/api/v2/margin/isolated/account/borrow`。isolated 的 USDT/資產轉移走 `/api/v2/spot/wallet/transfer`。借款 body 使用 `coin`、`borrowAmount`，isolated 還帶交易對；統一賬戶不因請求 type 改寫爲另一條借貸路徑。

## 借款利率展示服務

`borrowRateService` 暴露 `fetchSpotBorrowRateData(exchange, symbol)` 和 `isSpotBorrowRateSupported(exchange)`。exchange 先轉小寫；symbol 會 trim、轉大寫並補 `USDT`，再通過 `getBaseCoin` 去掉 USDT。支持列表爲 `gate`、`binance`、`bitget`、`okx`、`bybit`。因此 OKX 在此處是利率展示支持項，但 `exchangeBorrow::startBorrow` 沒有 OKX 借款分發。

返回值爲格式化的小時利率字符串，構造爲 `${formatHourlyRate(rate)}/1h/--`。`formatHourlyRate` 對有限數先取 `max(0, rate)`，乘 100 後保留 3 位小數；負零歸一化爲 `0`，非有限值返回 `--`。`toHourlyRate(rate, periodHours)` 要求兩者均爲有限數且 period 大於 0，並返回 `rate / periodHours`；無效輸入拋出 `invalid borrow rate period`。

| venue | 請求與字段 | 週期轉換 |
|---|---|---|
| Gate | 簽名 GET `/api/v4/unified/estimate_rate?currencies=${coin}`，讀取 `data[coin]` | `toHourlyRate(value, 1)` |
| Binance | 簽名 GET `https://api.binance.com/sapi/v1/margin/next-hourly-interest-rate?asset=${symbol}`，讀取 `data[0].nextHourlyInterestRate` | `toHourlyRate(value, 1)` |
| Bitget | GET `https://api.bitget.com/api/v3/market/margin-loans?coin=${coin}`，匹配 data 項的 `dailyInterest` | `toHourlyRate(value, 24)`，把日利率轉成小時利率 |
| OKX | 簽名 GET `https://www.okx.com/api/v5/account/interest-rate?ccy=${coin}`，讀取 `data[0].interestRate` | `toHourlyRate(value, 1)` |
| Bybit | GET `https://api.bybit.com/v5/spot-margin-trade/data?vipLevel=No%20VIP`，匹配 `vipCoinList`/`list` 的 `hourlyBorrowRate` | `toHourlyRate(value, 1)` |

Gate 和 OKX 的簽名分別使用自己的 HMAC 規則；Binance 使用簽名 query 和 `X-MBX-APIKEY`；OKX headers 包含 `OK-ACCESS-KEY`、`OK-ACCESS-SIGN`、`OK-ACCESS-TIMESTAMP`、`OK-ACCESS-PASSPHRASE`。keys 從 `astro-core/config/keys.json` 或加密的 `keys.datav2` 讀取並按60000ms TTL緩存；缺少字段由 `requireExchangeKeys` 拋出，不應把 keys 內容寫進日誌或文檔。

利率結果按 `${exchange}:${symbol}` 緩存在進程內 `borrowRateCache`，新鮮條件爲年齡嚴格小於 **15550ms**。請求、HTTP 狀態、業務字段或數值解析異常都會緩存 `FALLBACK` 並返回該回退值，同時打印 `Borrow rate API error [exchange symbol]`；緩存不是持久化文件，也不表示交易借款暫停。不同於 `exchangeBorrow` 的額度緩存，這個 TTL 只適用於管理端利率展示。

## 複覈入口和證據邊界

主要證據文件及函數如下：

```text
/tmp/astro-spec-full/astro-server__src__utils__borrowTasks.constants.readable.txt
  loadTasks @0, saveTasks @0, getBorrowInterval @0,
  dealWithBorrowTask @0, getBorrowTasks @0, addBorrowTask @0,
  deleteBorrowTask @0, updateBorrowTask @0, editBorrowTask @0
/tmp/astro-spec-full/astro-server__src__utils__exchangeBorrow.constants.readable.txt
  startBorrow @0, startGateBorrow @0, startBinanceBorrow @0,
  startBinanceVipBorrow @0, startBybitBorrow @0, startBitgetBorrow @0
/tmp/astro-spec-full/astro-server__src__utils__services__borrowRateService.constants.readable.txt
  normalizeUsdtSymbol @0, getBaseCoin @0, requireExchangeKeys @0,
  formatHourlyRate @0, toHourlyRate @0, fetchSpotBorrowRateData @0
/tmp/astro-spec-full/astro-server__src__routes__borrow.constants.readable.txt
  /socks5-action and /borrow-action POST closures
```

靜態證據能證明字段讀取、緩存、數量舍入、請求 URL、簽名 header 組裝和異常分支；不能證明賬戶 keys 有效、交易所當前接口仍接受這些版本的參數、額度可用、借款已入賬或管理端 HTTP 200 後資金狀態已經改變。所有上述 endpoint 和借款動作均未在本審計中聯網執行。
