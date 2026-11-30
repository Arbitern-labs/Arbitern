# Astro v1.9.16 服務端 ex-position 倉位查詢審計

返回[總入口](README.md)。

本文只描述固定發佈包 `astro-server` 的 `GET /admin/api/ex-position?ex=<exchange>` 靜態行爲。證據來自 `SourceCode/astro/releases/v1.9.16/extracted/astro-server` 的 `.jsc` 和 `/tmp/astro-spec-build` readable/raw dump；`模塊::函數 @N` 中的 `@N` 是 V8 字節碼偏移，不是文本行號。沒有啓動服務、登錄賬戶、調用真實交易所或提交交易，因此 HTTP 可用性、權限、限頻和返回字段的線上變化仍未驗證。

## 路由合同和共享狀態

`src/routes/ex-position` 在應用裝配中掛載到管理 API；管理前綴默認是 `/admin`，所以管理 UI 的請求爲 `GET /admin/api/ex-position?ex=...`。路由在 `匿名 handler @0–996` 中讀取 `query.ex`，支持值爲：

```text
binance, bitget, bybit, gate, gate-crossex, okx, htx,
aster, kucoin, mexc, hl
```

缺少 `ex` 或不在這 11 個值中時直接返回 `{}`。Gate CrossEx 在取密鑰時把查詢值映射爲 `gate` 的配置鍵；實際請求仍走 CrossEx 專用賬號/倉位路徑。配置讀取通過 `loadSafeKeys @0–...` 懶加載 `keys.json`/`keys.datav2`，同一進程內維護 `cacheByEx`、`inflightByEx` 兩個 Map。

路由層的可觀察緩存語義如下：

* 已有緩存且 `Date.now() - ts < 3000`、`data` truthy、並且 `isErrorResult(data)` 不爲真時，直接返回緩存數據；TTL 是嚴格小於 3000ms。
* 相同 exchange 已有 in-flight Promise 時等待該 Promise，但該分支把結果包成 `{data: result}`；普通 cache hit 和新請求完成分支直接 `res.json(result)`。這保留了發佈包中不同分支的響應形狀差異。
* 新請求失敗或結果含 `spot: "API error"` / `future: "API error"` 時不寫入緩存；成功結果寫入 `{ts: Date.now(), data}`。路由本身沒有額外的超時/取消或跨進程共享緩存；外部請求仍受 server 全局 HTTP 默認值約束，見文末邊界說明。
* 密鑰缺失通常在 source checker 之前由路由以 HTTP 400 返回 `{error: "Missing API keys"}`。Aster 舊 key 返回 400 `{message: ASTER_OLD_API_KEY_ERROR}`；缺少 Aster signer/wallet 配置返回 400；`passEXCHANGES` 不包含目標交易所時返回 400 `{error: "Unsupported exchange"}`。最外層異常只記錄 `Request failed: ex:` 並以默認狀態返回 `{}`，因此 HTTP 200 不能證明賬戶查詢成功。

對應原始證據爲 `astro-server__src__routes__ex-position.constants.readable.txt`：模塊初始化和支持列表在 @0–550，`isErrorResult @0–40`，Aster/數字解析 helper 在 @0–...，路由 handler 在 @0–996；raw dump 的 handler constant pool 明確列出 11 個 exchange 字符串和 `3000` TTL。

所有正常成功返回對象具有統一外形：

```json
{
  "spot": {"ASSET": 1.0},
  "future": {"BTC-LONG": 0.01, "BTC-SHORT": 0.02},
  "futureMargin": 100.0
}
```

`spot` 是可用現貨數量的稀疏 map，`future` 是按方向拆開的絕對數量；價格輔助值使用 `<symbol>-PRICE` key，部分產品還會放入 `<symbol>-<side>-MARGIN_MODE`。CrossEx 還會返回 `spotAvailable` map；這兩個輔助 key 與持倉 key 共存，不能把 `future` 當成只有交易標的的 map。多數 checker 對絕對數量 `<= 1e-8` 忽略 dust；異常則通常統一返回 `{spot: "API error", future: "API error"}`，是否保留 `futureMargin` 取決於該產品的局部 catch。

## Binance — `checkBinancePosition @0–1476`

先調用 `getActiveSpotAssets("binance")`，失敗只記錄並繼續；隨後按順序發三個簽名 REST 請求：

```text
GET https://api.binance.com/api/v3/account?omitZeroBalances=true&timestamp=...
GET https://papi.binance.com/papi/v1/um/positionRisk?timestamp=...&signature=...
GET https://papi.binance.com/papi/v1/account?timestamp=...&signature=...
```

第一個響應的 `balances[].free` 大於 `1e-8` 才寫入 `spot[asset]`，`locked` 沒有併入可用值。`positionRisk` 中 `abs(positionAmt) > 1e-8` 的項寫入 `future[去掉末尾 USDT 的 symbol-LONG|SHORT]`，`positionSide === "LONG"` 爲 LONG，其餘方向歸 SHORT；數量取絕對值，`markPrice` 寫入 `<symbol>-PRICE`。PAPI account 響應取 `totalAvailableBalance` 作爲 `futureMargin`，缺失時爲 0。任一主要請求拋錯進入 checker 的統一 API error 返回。請求是串行的；checker 沒有設置 endpoint 級 timeout，實際 axios 默認由 server 啓動時的全局 `httpDefaults` 提供。

## Aster — `checkAsterPosition @0–1484`、`parseAsterAccount @0–...`

Aster 不再接受舊 key。V3 請求 helper 各以 `Math.trunc(Date.now()*1000)` 生成 nonce，將 `nonce/user/signer` 編入參數，用 `ethers.Wallet(agentPrivateKey)` 做 EIP-712 `signTypedData`；`signer` 必須與 wallet address 小寫比較相等，否則拋出 signer mismatch。隨後串行請求：

```text
GET https://fapi.asterdex.com/fapi/v3/accountWithJoinMargin?...&signature=...
GET https://sapi.asterdex.com/api/v3/account?...&signature=...
```

futures/spot 響應都取 `.data` 交給 `parseAsterAccount`。現貨讀取 `balances[].free`；symbol 統一大寫並去掉 `_USDT`、`-USDT` 或末尾 `USDT`。期貨 positions 讀取 `positionAmt/amount/size/position` 的第一個可解析值，數量取絕對值；方向優先 `positionSide`，再看 `side`，否則用正負號，`LONG/BUY` 爲 LONG、`SHORT/SELL` 爲 SHORT。合約名經同樣歸一化後寫入 `future`，價格優先 `markPrice`，再 `markPx/entryPrice/avgPrice`。

`futureMargin` 依次嘗試 futures 的 `totalMarginBalance - totalInitialMargin`、futures `availableBalance`、spot `availableBalance`、spot `availableMargin`、spot `marginAvailable` 的第一個有限數；都沒有時爲 0。futures V3 請求失敗進入外層 `Aster position check error` 並返回 API error 對；spot V3 請求有局部 catch，記錄 `Aster spot account check error (v3)` 後仍用已取得的 futures 數據解析，spot 可爲空。請求串行；checker 沒有設置 endpoint 級 timeout。

## OKX — `checkOKXPosition @0–722`

按順序簽名請求賬戶餘額和倉位：

```text
GET https://www.okx.com/api/v5/account/balance
GET https://www.okx.com/api/v5/account/positions
GET https://www.okx.com/api/v5/public/instruments?instType=SWAP   # 僅有倉位時
```

認證使用 ISO timestamp、`GET + path` 預簽名、HMAC-SHA256/Base64 頭。balance 響應必須 `code === "0"` 才解析；`details[].availBal` 大於 `1e-8` 寫入 `spot[currency]`。保證金優先從 `adjEq - imr` 計算，隨後用 USDT detail 的 `availEq` 覆蓋；兩者缺失時爲 0。positions 中 `abs(pos) > 1e-8` 的項寫入；`posSide === "long"` 爲 LONG，其餘爲 SHORT，`instId` 去掉 `-USDT-SWAP`。從 public instruments 匹配 `ctVal`，期貨數量爲 `abs(pos) * ctVal`，無匹配時乘數默認 1；`markPx` 寫 `<symbol>-PRICE`。錯誤進入 API error 對；checker 沒有設置 endpoint 級 timeout。

## Bybit — `checkBybitPosition @0–732`

先串行請求統一賬戶，再請求 USDT linear 倉位：

```text
GET https://api.bybit.com/v5/account/wallet-balance?accountType=UNIFIED&recvWindow=5000&...
GET https://api.bybit.com/v5/position/list?category=linear&settleCoin=USDT&...
```

請求籤名原文爲 `timestamp + apiKey + recvWindow + query`，HMAC-SHA256 hex。wallet `retCode === 0` 時，`totalAvailableBalance` 爲 `futureMargin`；coin 的 `walletBalance - locked` 大於 `1e-8` 才寫入現貨 map。position `retCode === 0` 時，`abs(size) > 1e-8` 的項寫入，`side === "Buy"` 爲 LONG，其餘爲 SHORT，symbol 去掉末尾 USDT，`markPrice` 寫價格輔助 key。異常統一返回 API error 對；請求串行，checker 沒有設置 endpoint 級 timeout。

## Gate 普通 — `checkGatePosition @0–864`

先嚐試 `getActiveSpotAssets("gate")`，失敗只記錄；隨後串行請求：

```text
GET https://api.gateio.ws/api/v4/unified/accounts
GET https://api.gateio.ws/api/v4/futures/usdt/positions?holding=true
GET https://api.gateio.ws/api/v4/futures/usdt/contracts  # futures 非空時
```

unified accounts 的 balance object 中，`available` 大於 `1e-8` 的資產寫入 `spot`；實現還維護 active/non-spot 診斷過濾，但沒有把它們從最終 map 中完全排除。賬戶的 `total_available_margin` 寫入 `futureMargin`，缺失爲 0。倉位 `size` 的絕對值大於 `1e-8` 時匹配 contract 的 `quanto_multiplier`，缺失乘數會跳過該項；size 正爲 LONG，負爲 SHORT；contract 名去掉 `_USDT`，數量爲 `abs(size) * quanto_multiplier`，`mark_price` 寫入價格輔助 key。異常統一返回 API error 對。請求串行；checker 沒有設置 endpoint 級 timeout。

## Gate CrossEx — `checkGateCrossExPosition @0–...` 與解析器

該分支同時發起兩個請求：Gate CrossEx 賬戶 helper 與簽名 `GET /api/v4/crossex/positions`，使用 `Promise.all`。`parseGateCrossExPositionData @0–...` 對賬戶和倉位做統一歸一化：

* 賬戶資產讀取 `balance` 與 `available_balance`，symbol 大寫；`exchange_type` 缺失時用 `CROSSEX`。現貨 key 爲 `${exchangeType}:${symbol}`，可用數累加到 `spot` 和 `spotAvailable` 相關結構。
* 倉位讀取 `position_qty`；絕對值大於 `1e-8` 才保留。symbol 解析出 exchange/base/quote/displaySymbol；顯式 `position_side` 優先，否則按數量正負決定 LONG/SHORT。數量按絕對值累加到 `future[displaySymbol-side]`。
* `margin_mode` 爲 cross/isolated 時額外寫入 `<displaySymbol>-<side>-MARGIN_MODE`；`mark_price` 缺失時回退 `entry_price`，寫 `<displaySymbol>-PRICE`。賬戶 `available_margin` 爲 `futureMargin`，缺失爲 0。

解析失敗或任一併行請求拋錯會記錄 `[ex-position][gate-crossex] check failed` 並返回 API error 對；checker 沒有設置 endpoint 級 timeout。該產品的 `spot` key 帶交易所前綴，與其它 venue 的裸幣 key 不同，不能直接合並。

## Bitget — `getBitgetAccountMode @0–...`、`checkBitgetPosition @0–1025`

先請求賬戶模式 `/api/v3/account/settings`。成功碼 `00000` 且存在數據表示 v3/UTA；錯誤碼 `40084` 選擇 v2；其它錯誤拋出。隨後按模式請求現貨資產：v3 `/api/v3/account/assets` 或 v2 `/api/v2/spot/account/assets`，讀取可用字段 `available`，大於 `1e-8` 才寫入 spot。v3 先用 `usdtEquity - imr` 作爲保證金，v2 默認 0。

之後請求 `/api/v2/mix/account/accounts?productType=USDT-FUTURES` 讀取賬戶數組；首個 `isolatedMaxAvailable` 覆蓋 `futureMargin`。倉位 endpoint 按模式爲 v3 `/api/v3/position/current-position?category=USDT-FUTURES` 或 v2 `/api/v2/mix/position/all-position?productType=USDT-FUTURES&marginCoin=USDT`；成功碼 `00000` 後讀取對應 list，`total` 的絕對值大於 `1e-8` 才寫入。`holdSide`/`posSide` 的 long 爲 LONG，其餘爲 SHORT，symbol 去掉 USDT，`markPrice` 寫價格 key。模式和現貨階段失敗返回 API error；期貨階段有局部 catch，會保留已得的 spot/margin 並返回空 future 或部分 future。請求串行；checker 沒有設置 endpoint 級 timeout。

## HTX — `htxGetSpotAccountId @0–184`、`checkHtxPosition @0–950`

先簽名 `GET https://api.huobi.pro/v1/account/accounts`，要求 HTTP 200、`data.status === "ok"` 且數組中存在 `type: "spot"`、`state: "working"` 的賬戶，取其 id。然後請求現貨 balance `/v1/account/accounts/{id}/balance`，trade 類型餘額按 currency 大寫累加，數值大於 `1e-8` 才寫入 spot。

期貨部分請求 hbdm：

```text
GET https://api.hbdm.com/v5/trade/position/opens
GET https://api.hbdm.com/linear-swap-api/v1/swap_contract_info?contract_type=swap&business_type=swap
GET https://api.hbdm.com/v5/account/balance
```

position 要求 HTTP 200/code 200；`volume` 絕對值大於 `1e-8`，方向 lower-case `buy` 爲 LONG，其餘 SHORT。合約 code 去掉第一個 `-` 後綴並乘 `contract_size`，`mark_price` 寫價格 key。賬戶 balance 的 `available_margin` 爲 futureMargin。期貨倉位、合約或保證金請求各有局部失敗記錄並退回空 future/0 margin；spot/account discovery 失敗才使整個 checker 返回 API error 對。請求順序是串行；checker 沒有設置 endpoint 級 timeout。

## KuCoin — `getKucoinContractMultipliers @0–...`、`checkKucoinPosition @0–890`

現貨先簽名 `GET /api/v1/accounts`，只處理 `type === "trade"` 且 `available > 1e-8` 的資產並按幣種累加。隨後查詢 futures wallet `/api/v1/account-overview?currency=USDT`，讀取 `availableBalance` 爲 futureMargin，再查詢 `/api/v1/positions`。響應錯誤通常拋到外層，返回 API error 對。

合約乘數由 `/api/v1/contracts/active` 懶加載到進程級 `kucoinContractMultiplierMap`；該 map 沒有 TTL。open position 中 `isOpen === false` 跳過，`currentQty` 絕對值大於 `1e-8` 才保留；symbol 去掉 `USDTM`，匹配 multiplier 後數量爲 `abs(currentQty) * multiplier`，缺 multiplier 時至多刷新一次，仍缺失則跳過。`positionSide` 優先，缺失時按 qty 正負決定方向；`markPrice` 寫價格 key。合約 metadata fetch 也串行；checker 沒有設置 endpoint 級 timeout。

## MEXC — `getMexcContractSizes @0–...`、`checkMexcPosition @0–...`

現貨簽名請求 `/api/v3/account?timestamp=...`，balance 的 free 值按 asset 累加，須大於 `1e-8`。期貨賬戶請求 `/api/v1/private/account/assets`，從成功響應中取 USDT `availableBalance` 爲 futureMargin；倉位請求 `/api/v1/private/position/open_positions`。

合約大小由 `/api/v1/contract/detail` 懶加載到進程級 map。倉位 `holdVol` 的絕對值大於 `1e-8` 才處理；symbol 查不到 contract size 時至多刷新一次，仍無效則跳過；數量爲 `abs(holdVol) * contractSize`。`positionType === 2` 爲 SHORT，其餘爲 LONG；symbol 的 USDT/USDTM 尾綴按 helper 規則歸一化；mark price 優先 `holdAvgPrice`，再回退 `openAvgPrice`。現貨、賬戶或主要響應錯誤拋到外層 API error，倉位局部錯誤保留已有 map；請求串行；checker 沒有設置 endpoint 級 timeout。

## Hyperliquid（路由值 `hl`）— `checkHyperliquidPosition @0–3563`

該分支構造 `HyperliquidHelper({accountAddress, agentAddress, agentPrivateKey})`。先調用 `makeInfoRequest({type:"perpDexs"})`，默認DEX列表以 `[null]` 初始化，再從返回數組索引 1 開始追加每個非空 name；這一步不是把同一響應拆成兩個市場結果。隨後對收集到的 dex/name 分別執行兩個獨立的 `map` 閉包：一組用 `{type:"clearinghouseState", user:accountAddress, dex:name}` 獲取各 perp/ HIP-3 clearinghouse state，另一組調用 `fetchMetaAndAssetCtxs(name)` 獲取 universe 與 asset contexts。兩組都各自 `Promise.all`，再與 `getSpotState().catch(() => null)`、`getUserAbstraction().catch(() => null)` 一起放進外層 `Promise.all`。初始請求的 constant pool [9] 原始對象是 `type:"perpDexs"`；後續 map 閉包才使用 `type:"clearinghouseState"`、`user`、可選 `dex` 字段；各 dex 請求失敗的閉包回退爲null，spot/abstraction 也回退爲null。

元數據按 universe 名建立 mark-price Map，並跳過 delisted asset。現貨讀取 `balances[]`，幣種大寫，可用量爲 `max(total - hold, 0)`，大於 `1e-8` 才寫入 spot。各 clearinghouse state 的 `assetPositions[]` 中讀取 `position.coin` 和 `position.szi`；`abs(szi) > 1e-8` 才保留，正數 LONG、負數 SHORT，數量取絕對值。價格優先按對應 universe 的 `markPx` 寫 `<coin>-PRICE`，沒有時回退 position `entryPx`。初始 dex-list 請求失敗會回退null（仍保留默認DEX請求），後續意外異常才進入外層錯誤處理。

`futureMargin` 初始0。當 abstraction 爲 `unifiedAccount` 或 `portfolioMargin` 時，先用 spot balances 的 token→coin映射，在 `tokenToAvailableAfterMaintenance` 的 `[token,value]` 數組中找USDC，若值可解析則取 `max(value,0)`；結果仍<=0時改用所有DEX clearinghouse state中可解析withdrawable之和並鉗製爲非負。其他賬戶模式先彙總各DEX withdrawable，和>0直接採用；否則僅用默認DEX（state數組第0項）的 `marginSummary.accountValue-totalMarginUsed`，兩值均可解析才取非負差。統一賬戶分支不走默認DEX marginSummary回退（`checkHyperliquidPosition@2188..3513`）。外層異常記錄 `Hyperliquid position check error:` 並返回 API error 對。該分支沒有在 checker 調用處覆蓋 HTTP timeout；具體 helper 的簽名、agent 校驗和網絡重試屬於 `hyperliquid-helper`，不在本 route checker 內重複實現。

## 失敗、精度和重建邊界

這組 checker 不是權威倉位賬本，也沒有統一的響應 schema 校驗：不同 venue 對 HTTP/code 錯誤的處理、局部 catch、margin fallback 和 symbol 歸一化各不相同。`future` 數量有的已經乘 contract size/ctVal/quanto multiplier，有的直接使用交易所 position size；消費方必須按 venue 語義使用，不能跨交易所直接比較 map 數值。`futureMargin` 也不是統一定義：可見實現混用了可用餘額、權益減初始/已用保證金、可提餘額和交易所專用 available margin。

各 checker 沒有看到請求級 timeout 覆蓋；但這不等於網絡無截止時間。server app 在啓動時導入 `utils/httpDefaults`，將 `HTTP_DEFAULT_TIMEOUT_MS`（默認 15000ms，可由環境變量覆蓋）寫入 axios defaults.timeout，併爲 HTTP/HTTPS Agent 設置同一 timeout；`utils/fetchBuffered` 也以該值爲默認 `AbortSignal.timeout`。因此 axios 路徑通常繼承全局默認 15 秒，除非請求或 client 另行覆蓋；3 秒只是服務端進程內緩存 TTL，不是外部請求截止時間。`Promise.all` 只見於 Gate CrossEx 兩個請求和 Hyperliquid 的若干輔助請求；其它 checker 主要串行，因而單個外部慢請求會佔住對應 in-flight 條目，直到 axios/fetch 自身結束。

未驗證項：真實 API key/簽名權限、賬戶模式、雙向持倉字段在當前交易所的可用性、contract metadata 與 position 數量單位是否隨交易所當前版本變化、各 endpoint 的 HTTP 限頻/錯誤體、Aster V3 EIP-712 域參數的線上接受度、Hyperliquid helper 的網絡重試以及併發請求的實際耗時。本文不把這些未驗證項推測成正常，也沒有把管理 UI 的刷新行爲當作 route 的服務端輪詢合同。

## 證據文件

```text
astro-server__src__routes__ex-position.txt
astro-server__src__routes__ex-position.constants.readable.txt
astro-server__src__utils__gate-crossex-position.constants.readable.txt
astro-server__src__utils__hyperliquid-helper.constants.readable.txt
astro-server__src__utils__services__binanceService.txt
astro-server__src__utils__services__asterService.constants.txt
astro-server__src__utils__services__okxService.constants.txt
astro-server__src__utils__services__bybitService.constants.txt
astro-server__src__utils__services__gateService.txt
astro-server__src__utils__services__bitgetService.txt
astro-server__src__utils__services__htxService.constants.txt
astro-server__src__utils__services__kucoinService.constants.txt
astro-server__src__utils__services__mexcService.txt
astro-server__src__utils__httpDefaults.constants.readable.txt
astro-server__src__utils__fetchBuffered.constants.readable.txt
```

服務層 route 只讀取密鑰和外部賬戶快照，不寫交易訂單、成交、倉位賬本或本倉庫的 TickStore；返回成功只代表該次查詢函數完成。與當前項目的執行合同、賬戶私有流和權威倉位收斂不可混爲一談。
