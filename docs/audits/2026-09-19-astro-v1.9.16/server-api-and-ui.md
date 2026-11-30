# Astro v1.9.16 管理 API、認證與管理 UI 審計

返回[總入口](README.md)。

本文還原固定發佈包 `astro-server` 和 `astro-admin/dist` 的管理面行爲。證據來自 `SourceCode/astro/releases/v1.9.16/extracted/astro-server` 的 readable/raw dump、`/tmp/astro-v1.9.16-report` 的函數導出，以及管理 UI 的靜態 bundle。本文沒有啓動服務、登錄賬戶或調用真實交易所；網絡請求和副作用描述是代碼路徑的靜態結論，不是線上可用性保證。`模塊::函數 @N` 中的 `@N` 是函數內部字節碼偏移。

## 路徑、認證和請求管線

管理前綴由 `ADMIN_PREFIX` 控制，默認值是 `admin`，只接受 `^[A-Za-z0-9-]{4,64}$`。因此默認路徑爲：

```text
/admin                 管理 SPA
/admin/api             HTTP API
/admin/ws/logs         管理日誌 WebSocket
```

HTTP server、TLS、WebSocket、UDS 和日誌 tailer 的啓動順序見 [server-and-ui](server-and-ui.md)。本章只補充 API 層的安全邊界。

管理 API 使用 cookie 會話和 JWT。生產 cookie 名爲 `__Host-astro_session`，開發環境爲 `astro_session`；兩者均爲 `httpOnly: true`、`sameSite: "strict"`、`path: "/"`，生產 `secure: true`，開發 `secure: false`。清除 cookie 也使用同樣的 HttpOnly、Strict、`/` 屬性，只按環境切換 Secure。會話文件由 `SESSION_STORE_FILE` 指定，未設置時落在 server 數據目錄的 `sessions.json`。session store 默認最多保留 12 個會話，空閒 5 天、最長 90 天；保存採用 200ms debounce。日誌 WebSocket device ticket 的有效期爲 30000ms，待處理 ticket 上限爲 8。

session store 在加入新 session 前按 `lastActiveAt || 0` 升序排序；當數量達到 12 時持續刪除最舊項直到有空間。session id 使用 18 字節隨機值的 base64url，CSRF token 使用 32 字節隨機值的 base64url。會話過期條件是年齡達到 90 天或空閒達到 5 天；缺少 sid，或 device-bound session 缺少設備公鑰/設備 key id，也會直接判定無效。設備 WS ticket 消費時必須匹配現有 session、ticket 字符串和未過期時間戳，成功後立即刪除，不能重複使用；簽發前會清理過期 ticket，達到 8 個時按最早過期項淘汰。消費時 expiry 必須是有限數，只有 `now > expiry` 才判定過期。設備 nonce 僅在 `keyId` 和 nonce 都爲字符串、nonce 匹配 `^[A-Za-z0-9_-]{16,128}$` 且此前未出現時接受；鍵爲 `keyId:nonce`，TTL 爲 120000ms，重複、非法或已過期 nonce 返回 false。該 store 的 nonce map 與 SDK auth 的獨立 nonce store 分開，後者 TTL 爲 300000ms、上限 50000。

登錄 JWT 的有效期由 `ADMIN_JWT_EXPIRESIN` 控制，默認 72 小時。請求通過 cookie 找到 JWT 後，還要檢查 sid 對應的 session 是否存在、是否過期、是否已撤銷；接受請求會更新可信 IP/UA 的活躍信息，接近 JWT 過期時按實現刷新 token。認證響應設置 `Cache-Control: no-store` 和 `Pragma: no-cache`，不是可長期緩存的公開接口。

瀏覽器登錄後對寫請求還需 `x-csrf-token`。GET、HEAD、OPTIONS 不要求 CSRF；其餘方法必須與當前 session 的 csrf token 相等。啓用設備綁定時，除 session cookie 外還需 `x-device-key-id`、`x-device-timestamp`、`x-device-nonce`、`x-device-signature`：簽名使用註冊的 EC P-256 公鑰和 SHA-256，時間窗 120 秒，nonce 只能消費一次。普通時間戳檢查允許的最大偏差爲 300000ms。請求驗證還限制 JSON body 爲 1MiB 並校驗 JSON content type；xss middleware 會處理 body、query 和 params。

SDK 路徑是另一套認證。`sdkApiAuth` 使用 `x-timestamp`、`x-sign` 和 `x-nonce`，時間偏差上限爲 30000ms，nonce 格式受正則限制且 nonce TTL 爲 300000ms、緩存上限 50000。SDK API 對 POST/OPTIONS 處理 CORS；簽名基於原始 body，不能把瀏覽器 CSRF token 當成 SDK 簽名。不要把這兩套認證合併理解。

## Login router

login router 掛載在 `/admin/api/login`，可還原出以下路由：

| 方法和路徑 | 輸入/輸出與可觀察副作用 |
|---|---|
| `POST /` | body 使用 `pass`、可選 `code`、可選設備 `keyId/publicJwk`。口令或 TOTP 不存在/錯誤返回 400；成功創建 session、設置 cookie，並返回 `{data:{csrfToken}}`。設備公鑰存在時將 session 標爲 device-bound。 |
| `GET /verify-token` | 返回當前認證狀態所需的 `{data:{csrfToken,deviceBound}}`；未登錄或失效會進入認證失敗路徑。UI 用它先取 CSRF。 |
| `POST /device-ws-ticket` | 只接受已認證且綁定設備的 session，返回短期 `{data:{ticket}}`，供日誌 WebSocket 握手；不是可複用的登錄 token。 |
| `POST /get-secret-token` | 校驗 `secretToken/pass` 組合，成功簽發 2 分鐘、scope 爲 sensitive-op 的臨時 JWT。 |
| `POST /set-pass` | 消費 sensitive-op token，更新管理安全碼和 JWT secret，清理 session/cookie，並安排 2222ms 後進程退出以重新加載密鑰。靜態 UI helper 發送 `{secretToken,pass}`。 |
| `POST /set-2fa` | 消費 sensitive-op token，校驗 `new2FaSecret` 和 `newCode`，更新 2FA secret/JWT，清理 session/cookie，並安排 2222ms 後退出。 |
| `POST /sessions` | 列出脫敏 session 元數據：sid、創建/最近活躍時間、UA、IP、device-bound；不返回 cookie、私鑰或 JWT。 |
| `POST /sessions/revoke` | body 可帶 `sid`；撤銷目標 session，撤銷當前 cookie 對應 session 時同時清理 cookie。 |

## Config router：配置和運行控制

config router 的 GET/POST 路徑如下。除明確標爲讀取外，POST 都先經過管理認證、CSRF 和請求驗證。

### 配置讀取

```text
GET  /config
GET  /get-warnings                  GET /get-history-warnings
GET  /get-bind-user                 GET /download
GET  /get-gate-limit-risk           GET /get-max-hold
GET  /get-max-trade-card-count      GET /get-new-trade-card-auto-delete-minutes
GET  /get-hl-close-reverse-position GET /get-gate-crossex-native-market-data
GET  /get-ignore-condition-diff-conflict
GET  /get-mmr-liq-price             GET /get-profit
GET  /get-enable-adl-liq            GET /gate-crossex-transfer-meta
GET  /gate-crossex-account-transfer-meta
GET  /gate-crossex-hl-top-up-meta   GET /gate-crossex-lighter-top-up-meta
GET  /gate-crossex-hl-transfer-meta GET /spot-price
```

`/get-profit` 和 `/spot-price` 讀取或計算行情/收益摘要，不能作爲訂單、成交或權威倉位確認。`/get-warnings` 及歷史 warnings 讀取共享 warning 狀態；該狀態還可由 server 日誌 tailer 的特定日誌觸發，詳見 [server-and-ui](server-and-ui.md)。

### 交易卡片、進程與配置寫入

```text
POST /set-pair-pin             POST /check
POST /start                    POST /stop
POST /restart                  POST /update-pair
POST /action-pair              POST /batch-add-pairs
POST /check-updates            POST /set-api
POST /test-api                 POST /binance-s/disclaimer
POST /set-feishu-url           POST /test-feishu-url
POST /get-notify-config        POST /do-upgrade
POST /set-bind-user             POST /delete-bind-user
POST /set-gate-limit-risk      POST /set-max-hold
POST /set-max-trade-card-count
POST /set-new-trade-card-auto-delete-minutes
POST /set-hl-close-reverse-position
POST /set-gate-crossex-native-market-data
POST /set-ignore-condition-diff-conflict
POST /set-mmr                  POST /set-liq
POST /set-price                POST /set-api-readonly
POST /cleanup-logs             POST /cleanup-datas
POST /force-calc               POST /reset-position
POST /rebalance                POST /enable-adl-liq
POST /coins-map                POST /dex-coins
POST /action-profit            POST /event-action
POST /reduce-position
POST /dev-code
```

`/get-notify-config` 是 POST 讀取通知配置；`/do-upgrade` 也是 POST，由 config router 調用升級腳本，成功後安排 core/server 重啓，因此不能按普通配置查詢理解。`/set-bind-user`、`/delete-bind-user` 修改綁定用戶。`/start`、`/stop`、`/restart` 和 `/action-pair` 通過 PM2/core 控制交易進程或卡片動作；HTTP 成功只表示控制調用返回，不表示訂單已經成交。`/set-api`、`/test-api`、`/set-api-readonly` 寫入或檢查 venue API 配置；`/test-api` 會發起真實的 venue 連通性/憑據檢查，不能當作純本地校驗。`/set-feishu-url` 與 `/test-feishu-url` 分別保存通知 URL 和測試通知；測試接口具有外發消息副作用。

`/update-pair`、`/batch-add-pairs`、`/set-pair-pin`、`/action-profit`、`/event-action` 和 `/reduce-position` 直接影響卡片、利潤事件或倉位動作。`/force-calc`、`/reset-position`、`/rebalance` 是控制/狀態操作；從路由命名和調用的 core/交易 helper 可確認其不屬於只讀 API。`/cleanup-logs`、`/cleanup-datas` 刪除或清理本地數據。`/set-max-hold`、`/set-max-trade-card-count`、自動刪除分鐘數、MMR/liquidation/price 和風險開關會改變後續運行策略。

### 新建無交易卡片自動刪除

`new-trade-card-auto-delete` 使用 settings key `NEW_TRADE_CARD_AUTO_DELETE_MINUTES`。getter 只接受 settings 中的整數且要求 `0 <= minutes <= 20`，否則返回 0；setter `POST /set-new-trade-card-auto-delete-minutes` 對 body 的 `minutes` 使用同一整數範圍，越界或非整數返回 400，成功後寫入 `settings.json`。`minutes=0` 表示關閉，並清除 strategy 中所有 `_noTradeAutoDeleteCreatedAt` 標記；未設置或無效設置的有效值也是 0，因此默認不啓用，20 分鐘是上限而非默認啓用時長。

`update-pair` 在保存更新後的 pair 前調用 `markNewTradeCardForAutoDelete`；`batch-add-pairs` 對每個待加入 pair 調用同一函數。該函數僅在當前有效 minutes 大於 0 時把 `_noTradeAutoDeleteCreatedAt` 寫爲 `Date.now()`；關閉時不會給新卡加標記。server 啓動日誌 WebSocket 時啓動單例監視器，`setInterval` 週期爲 10000ms，並調用 timer 的 `unref`，所以監視器不阻止進程退出。

每次掃描用 `checkRunning` 防止重入；關閉或 strategy 文件不是數組時直接返回。對每個已標記 pair，期限條件是 `Date.now() - Number(_noTradeAutoDeleteCreatedAt) >= minutes * 60 * 1000`，並且 pair 必須存在、`preventAutoDelete !== true`。交易狀態從 `astro-core/cache/<id>.json` 讀取；狀態須爲數組，字段 `aMaxPos`、`bMaxPos`、`aExPosition`、`bExPosition` 會轉成數值，任一非有限值返回未知狀態，任一絕對值大於 0 表示存在交易或倉位，只有四者都爲 0 才表示無交易/倉位。truthy 的交易狀態會保護卡片並記錄當前 marker；靜態調用方對未知/null 狀態沒有單獨的 truthy 保護分支，隨後會繼續無交易候選路徑，這一點不能臆測成“緩存異常必然保留”。

候選項通過 `deletePair(id, onDeleted)` 刪除；成功後從 strategy 數組過濾掉同 id 項並寫回 `strategy.json`，移除內存 marker，記錄 `[auto-delete] deleted no-trade card <id>`，最後調用可選 `onDeleted`。刪除失敗只記錄 `[auto-delete] delete <id> failed: ...`，不執行成功後的 strategy 清理。該流程只刪除滿足期限、無交易/倉位且未設置保護的卡片，不以普通 UI 的刷新 timer 或 HTTP 控制響應作爲刪除成功確認。

### Gate CrossEx 和資金動作

```text
POST /gate-crossex-withdraw
POST /gate-crossex-kraken-usd-withdraw
POST /gate-crossex-kraken-usd-convert
POST /gate-crossex-convert-quote
POST /gate-crossex-convert-order
POST /gate-crossex-account-transfer
POST /gate-crossex-hl-top-up
POST /gate-crossex-lighter-top-up
POST /gate-crossex-hl-withdraw
POST /clear-spot-position
POST /adjust-position-margin
POST /gate-crossex-hl-transfer-meta
```

這些接口不是行情查詢：withdraw、account-transfer、top-up、convert-order、clear-spot-position 和 adjust-position-margin 可能發起真實資金轉移、兌換或倉位/保證金改變。`convert-quote` 是報價路徑；是否產生資金變化取決於調用的後續 order 路徑。UI 爲 Gate CrossEx 的 transfer/withdraw/convert/top-up 設置 20–60 秒級請求超時，反映外部調用可能阻塞，不能據此推斷動作已完成。對應的 `GET ...-meta` 路由只提供參數/賬戶元數據，但仍受管理認證保護。

### SDK 和輔助路由

```text
POST    /sdk-update-pair
OPTIONS /sdk-update-pair
POST    /sdk-send-message
OPTIONS /sdk-send-message
```

這兩條路由走 SDK 簽名認證和獨立 nonce/CORS 管線，不使用瀏覽器設備簽名作爲替代。`sdk-update-pair` 改變卡片/交易配置；`sdk-send-message` 將外部 SDK 消息送入 server/core 處理，成功返回不等於交易所執行確認。

## raw body 字段和驗證器

raw dump 中的字符串常量與 validator 分支還原出以下 body 形狀。這裏列的是發佈包實際讀取或驗證的字段，未出現的字段不會因爲 UI 有同名控件就自動成爲後端契約。

* 登錄讀取 `pass`、`code`、`keyId`、`publicJwk`；設備 key id 要符合 `[A-Za-z0-9_-]{16,128}`，公鑰導入限制爲 P-256/prime256v1。TOTP code 是 6 位數字。`new2FaSecret` 必須是 26–103 個 `A-Z2-7` 字符並符合 base32 分組；`newCode` 與現有安全碼一起校驗。
* `/set-pair-pin` 讀取 `{id,pinned}`；id 必須是 10 位字母數字，`pinned` 必須是 boolean。`/update-pair` 讀取完整 pair object，validator 明確列出 `id`、`name`、`type`、`aExPosition`、`bExPosition`、`buyEx`、`sellEx`、`maxTradeUSDT`、`leverage`、`minNotional`、`maxNotional`、`startTime`、`rateMultiply`、`stopLoss`、`stepOpen`、`stepClose`、`priceAlert`、`priceAlertOnlyRise`、`adjustParams`、`usdcNoTrade`、`spotMarginType`、`aSpotMarginType`、`bSpotMarginType`、`boostMode`、`slowMode`、`abFirst`、`greaterPriceAlert`、`lessPriceAlert`、`fullToDisableOpen`、`regressionValue`、`disableOpen`、`disableClose`、`preventAutoDelete`、`positionValueRatio`、`transferShortAtoB`、`transferLongBtoA`、`aMarketSymbol`、`bMarketSymbol`、`aHlDex`、`bHlDex`、`independentLeverageSide`、`independentLeverage` 等字段。名稱、type、A/B exchange 和 market symbol 在 update 路徑中被標爲不可修改。
* pair `type` 只接受 `SF`、`FF`、`SR`、`FR`、`FS`、`SS`。`id` 必須匹配 10 位字母數字安全正則。`independentLeverageSide` 只能是 `a` 或 `b`，與 `independentLeverage` 必須成對出現；後者是正整數字符串。獨立槓桿只允許出現在對應有期貨腿的 `FS/FF/FR`（a 側）或 `SF/FF/FR`（b 側）組合。`batch-add-pairs` 的 `pairs` 長度爲 1–500，只支持 SF/FF/SS，並檢查 id 和 name/type/A-B exchange 組合重複。
* 主配置的 SF/FF/FS/SS 分支：`openPosition` 和 `closePosition` 若爲字符串，必須是 `parseFloat` 後的 [-10, 10]（含端點），且 open 嚴格大於 close；truthy 的 `stopLoss` 也必須落在 [-10, 10]。SR/FR 分支要求 open、close 均大於 0 且 open 嚴格小於 close；非空 `stopLoss` 必須爲有限正數並按 12 位小數保存。`maxTradeUSDT`（字符串時）至少爲 10；truthy `minNotional` 至少爲 6；`maxNotional`（字符串時）必須不小於解析後的 minNotional。SF/FF/SS 的 `adjustParams` 中 open/close 同樣是 [-10, 10] 且 open > close；字符串 `minNotional` 至少 6，字符串 `maxNotional` 不小於 min。
* `stepOpen` 只用於 SF/FF/FS/SS，長度爲 1–500；第一項 `limit > 0`，後續 limit 嚴格遞增。普通模式後續 position 嚴格遞減，`regressionValue` 模式後續 position 嚴格遞增。`stepClose` 同樣長度爲 1–500；第一項 `limit >= 0`，後續 limit 嚴格遞減；普通模式後續 position 嚴格遞增，regression 模式後續 position 嚴格遞減。比較是嚴格 `<`/`>`，不是允許相等。
* FR 的 `positionValueRatio` 若提供必須是有限數且在 [0.1, 10]；精確爲 1 時歸一化爲 undefined。FR 禁止 stepOpen/stepClose 數組和 `usdcNoTrade: true`。有效倍數爲 `max(1, ratio, 1/ratio)`；默認 minNotional 爲 12、maxNotional 爲 100，並要求 maxNotional 與 maxTradeUSDT（若參與比較）至少達到 `minNotional * multiplier`，比較允許 `Number.EPSILON` 誤差。
* `/set-api` 的 `parseSetApiPayload` 分支按 venue 讀取不同 raw object：普通 venue 需要 `K`、`S`，帶 passphrase 的分支還讀取 `P`，`M` 是前端傳入的額外模式/標記；`astro-signer` 需要 `RU`、`RS`，其中分別是 remote signer URL/secret；`lighter`、`rh-lighter`、`okxdex`、`uniswapv3`、`pancakeswapv3` 走各自 credential 分支。缺少必需字段會返回參數錯誤，不能用一個通用 `{key,secret}` 形狀替代。
* 通知配置讀取/寫入 `feishuUrl`、`feishuEnabled`、`barkUrl`、`barkEnabled`、`barkCritical` 等字段；URL 必須是 `http` 或 `https`，啓用的 channel 必須同時提供 URL。`/set-feishu-url` 和 `/test-feishu-url` 的驗證與發送行爲不能只按字符串保存理解。
* `/action-pair`、`/event-action`、`/action-profit`、`/reduce-position` 和倉位動作讀取 id/動作/數量等字段後轉發給 core 或 venue helper；raw dump 對 id 列表要求 10 位字母數字。`/check-updates` 使用 `bindStr`，並校驗 version 格式；這些響應對象的 `data` 只表示該控制動作已被處理或排入，不替代外部執行確認。

## 其它 router

應用裝配在 `/admin/api` 下還掛載 funding、ex-position、borrow、network、browser-cache 和 ip-whitelist 路由。

* `ex-position` 提供按 exchange 查詢的倉位數據；靜態 UI 使用 `GET /api/ex-position?ex=${exchange}`。
* `borrow` 提供 `POST /api/borrow/borrow-action` 與 `POST /api/borrow/socks5-action`。兩者會發起借貸/代理相關動作，屬於有外部副作用的控制接口。
* `network` 的 `/check-network` 查詢幣種充值/提現鏈狀態，輸入爲coin/exchange；不是連通性或延遲測試。詳見[服務端輔助管理](server-and-ui.md)。
* `browser-cache` 提供 `/upload` 與 `/download`，把字符串鍵值狀態備份到server文件再下載；該路由沒有清緩存或清會話操作。字段/大小邊界見[服務端輔助管理](server-and-ui.md)。
* `ip-whitelist` 讀取和修改訪問白名單；修改後會影響後續 HTTP/WebSocket 握手，屬於安全配置變更。

## 靜態管理 UI 與 API 的實際交互

發佈包 `astro-admin/dist/assets/index-8Yi8AkNZ.js` 是 `dist/index.html` 引用的入口 bundle；它在 dashboard 路由中動態加載 `index-7UXlNyu3.js`，因此後者是實際運行時的懶加載業務 chunk，不是僅憑文件存在推斷的舊包。axios 實例的事實行爲如下：baseURL 爲 `/`，timeout 爲 10000ms，`withCredentials=true`，默認 `Content-Type: application/json`。如果當前頁面位於 `/admin/...` 等前綴，所有 `/api/...` URL 會自動加上 pathname 的第一段，因此實際默認請求爲 `/admin/api/...`，而不是根路徑 `/api/...`。

請求攔截器對除 GET、HEAD、OPTIONS 和登錄 POST 外的寫請求先調用 `GET /api/login/verify-token` 獲取 CSRF，再設置 `x-csrf-token`。瀏覽器支持 IndexedDB 和 Web Crypto 時，還爲 `/api/*` 請求生成設備 ECDSA 證明：簽名原文是

```text
v1
<milliseconds>
<uuid without dashes>
<METHOD>
<pathname+query>
<sha256(body)>
```

併發送 `x-device-key-id`、`x-device-timestamp`、`x-device-nonce`、`x-device-signature`。401 響應清理前端內存中的 token 狀態；bundle 啓動時也清理舊 localStorage 的 token/pass，不能據此推斷 server session 已撤銷。

主要 helper 到 API 的映射包括：

| UI 區域 | 靜態調用 |
|---|---|
| 配置/交易卡片 | `GET /api/config`；`start/stop/restart/update-pair/action-pair`；funding items；`batch-add-pairs` |
| API 與通知 | `set-api`、`test-api`、`astro-signer`、`set-feishu-url`、`get-notify-config`、`test-feishu-url` |
| 更新與收益 | `check-updates`、`do-upgrade`、profit 查詢 |
| 登錄與會話 | `/api/login`、`/api/login/verify-token`、secret/pass/2FA、sessions/revoke、device WS ticket |
| 風險與策略 | max-hold、card-count、`get/set-new-trade-card-auto-delete-minutes`、MMR/liquidation、readonly、warnings |
| 倉位動作 | reset-position、rebalance、reduce-position、clear spot、margin、ADL |
| Gate CrossEx | transfer、withdraw、convert quote/order、account transfer、HL/Lighter top-up/withdraw |
| 市場/映射 | coins-map、dex-coins、action、network、spot price |

登錄輔助組件還會發送 `{pass,code,keyId,publicJwk}` 和 `x-timestamp`；session 列表和設備票據均由 login router 提供。`BorrowTab` 調用上述 borrow 兩條 POST；`ExchangeTab` 使用 `GET /api/ex-position?ex=...`；各venue數量單位、保證金定義及3秒緩存見[倉位查詢](server-position-query.md)。

UI bundle 對交易類型至少顯示六種標籤：`SF`、`FF`、`FS`、`SS`、`SR`、`FR`。入口的懶加載調用在 `index-8Yi8AkNZ.js` 中；六類型映射、SS margin 字段和 zh-TW 文案在實際加載的 `index-7UXlNyu3.js`（`Td`六類型數組、`xT`產品映射及SS獨立margin字段；精確字節定位見[證據](evidence.md)）中。靜態分支證明 UI 有這些模式的展示/配置分支，但沒有證明當前運行配置一定啓用每一種模式，也沒有證明 server 會接受任意客戶端構造的類型。

### UI 中的業務定時器

以下是實際懶加載的 `index-7UXlNyu3.js` 和入口/相關 chunk 中能影響管理操作、狀態刷新或告警的定時器；React/Ant 組件用於動畫、滾動和焦點管理的通用 timer 未列入。它們是瀏覽器行爲，不是 server 的交易調度保證。下表 @ 是解碼後文本的零基字符索引附近（用於搜索），不同於證據章的UTF-8字節偏移；未特別標文件的行均屬於 `index-7UXlNyu3.js`。

| 位置/用途 | 靜態行爲 |
|---|---|
| Google 登錄 popup | `Account-BPS4w9Tl.js`（約 @1938）每 1000ms 輪詢 popup 是否已關閉，關閉後結束輪詢。 |
| ExchangeTab 報價刷新 | `ExchangeTab-DoVNMdGa.js`（約 @22514）報價激活時每 200ms 用當前時間觸發更新，清理組件時停止。借貸/減倉重複動作（約 @34552）按剩餘嘗試次數以 `max(1, attempts) * 1000ms` 動態延遲，不是固定週期。 |
| 餘額動作反饋 | 成功後 16666ms 執行後續回調（約 @527234）；卡片 open/reduce overlay（約 @529664）使用 2000ms 主時長、450ms 清理/淡出延遲。 |
| 實時點批處理 | 收到實時事件後 200ms 批量處理點數據（約 @543849）。 |
| funding rates | 立即請求一次，之後每 12000ms 刷新（約 @544784），卸載時 abort/清理。 |
| 手動調整 | 調整成功後 1500ms 刷新配置（約 @545367）。 |
| 導入與進程狀態 | 導入請求的超時爲 5000ms，停止狀態輪詢標記 15999ms 後重置（約 @558984）；dashboard 初次請求後每 1800000ms 刷新，進程狀態通常每 10000ms 檢查（約 @775227）。 |
| 設置密碼 | 倒計時每 1000ms 遞減，直到歸零（約 @726523）。 |
| 會話撤銷 | 當前會話退出回調延遲 600ms（約 @761343）。 |
| warning 隊列 | `index-8Yi8AkNZ.js`：告警發送要求距上次>5000ms；等待隊列最多20項，排隊計時爲 `max(0,5000-(now-last)+100)`（無上次發送時0）（約 @536584）；ADL/爆倉告警在活躍時每 16000ms 重複，單條告警抑制窗口 300000ms（約 @537310）；靜音倒計時每 1000ms 更新（約 @540537）。 |
| warning/event 掃描 | `index-8Yi8AkNZ.js`：每 9300ms 掃描一次（約 @543032）。音頻預熱對 play() Promise 最多等待150ms，隨後用0ms回調靜音/暫停並歸零播放位置（不是固定播放150ms）（約 @539208）。 |
| 日誌 WebSocket | 每 5000ms 發 heartbeat/檢查連接；靜默達到 45000ms 判定異常，並在 3000ms 後重連（約 @720393）。 |

這些數字來自發布 bundle 的 `setTimeout`/`setInterval` 常量和清理分支；它們不能被解釋爲訂單批次、補倉或交易所確認的時間語義。

## 證據邊界

主要證據文件：

```text
SourceCode/astro/releases/v1.9.16/extracted/astro-server/src/routes/login.jsc
SourceCode/astro/releases/v1.9.16/extracted/astro-server/src/routes/config.jsc
SourceCode/astro/releases/v1.9.16/extracted/astro-server/src/routes/borrow.jsc
SourceCode/astro/releases/v1.9.16/extracted/astro-server/src/routes/ex-position.jsc
SourceCode/astro/releases/v1.9.16/extracted/astro-server/src/routes/network.jsc
SourceCode/astro/releases/v1.9.16/extracted/astro-server/src/routes/ip-whitelist.jsc
SourceCode/astro/releases/v1.9.16/extracted/astro-server/src/utils/sessionStore.jsc
SourceCode/astro/releases/v1.9.16/extracted/astro-server/src/utils/sdkApiAuth.jsc
SourceCode/astro/releases/v1.9.16/extracted/astro-server/src/utils/new-trade-card-auto-delete.jsc
SourceCode/astro/releases/v1.9.16/extracted/astro-admin/dist/index.html
SourceCode/astro/releases/v1.9.16/extracted/astro-admin/dist/assets/index-8Yi8AkNZ.js
SourceCode/astro/releases/v1.9.16/extracted/astro-admin/dist/assets/index-7UXlNyu3.js
```

`/test-api`、`/test-feishu-url`、借貸、Gate CrossEx、清理、倉位和 PM2 路徑的靜態調用表明其可能產生網絡或持久狀態副作用；本文未在真實環境執行這些接口，也未把 HTTP 200、core RPC 返回或日誌廣播當作成交/資金結算確認。UI bundle 只證明編譯後的請求和展示分支，不能替代運行時配置、後端權限或交易所私有響應驗證。
