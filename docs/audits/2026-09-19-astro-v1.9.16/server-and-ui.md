# 管理服務、IPC、WebSocket 與日誌

本章還原 `astro-server` 基礎進程；HTTP 業務、認證狀態、瀏覽器交互見 [管理 API 與 UI](server-api-and-ui.md)，交易進程入口見 [運行時](runtime.md)。所有偏移指樣本函數內字節碼。

## 1. 啓動與 HTTP 管線

`astro-server/bin/www` 先 `process.loadEnvFile()`，讀取 package、加載 app 與 wsServer，再選擇 HTTP/HTTPS。`NODE_ENV=development` 使用 HTTP；其他值使用 HTTPS。端口爲 `PORT` 或 **12321**，經過 normalizePort（數字轉端口、非數字保留命名管道字符串、負數爲 false）。WebSocket 共用同一個 server；`WS_MAX_PAYLOAD` 僅接受正安全整數，否則 **65536 bytes**。

生產 TLS：`SSL_KEY_PATH/SSL_CERT_PATH` 可覆蓋，默認 `astro-server/data/private.key`、`selfsigned.crt`。兩者都存在則讀取；否則生成自簽名材料並寫入。生成參數 2048 位、sha256、3650 天，DNS localhost/astro-server.local、IP 127.0.0.1；私鑰寫權限 0600、證書 0644。此處說明路徑與生成行爲，不讀取或記錄證書私鑰內容。證據 `ensureSslMaterial@0..391` 及對象常量。

`src/app` 的裝配順序是可觀察行爲：

1. logger 與 HTTP defaults；創建 Express，設置 trust proxy。
2. 請求日誌 → compression（threshold 1024、level 4）→ JSON body（1mb、保留 raw body 的 verify）→ urlencoded（extended=false、1mb）→ helmet。
3. 非 development 啓用配置的 CORS；隨後 IP 白名單、requestValidation、xssProtection。
4. 在 `adminApiBase` 下掛載 login/config/funding/ex-position/borrow/network/browser-cache/ip-whitelist 路由；API 未匹配時先返回 API 404，不落到 SPA。
5. 在 adminBase 提供 `astro-admin/dist`；index.html 不存在直接拋錯；管理頁面子路徑回退 index.html，再註冊普通 404 與錯誤處理。
6. 註冊 uncaughtException/unhandledRejection/退出信號處理；檢查管理安全碼存在；設置內存監視；啓動 UDS server。

`ADMIN_SECURITY_CODE_B64` 或 `ADMIN_SECURITY_CODE` 缺失時啓動失敗。`TRUST_PROXY` 的解釋及管理前綴、接口校驗見 API 章。server **每 60000ms** 檢查 `heapUsed>398458880`（380MiB）並記錯，**沒有在這個回調中退出**；不要把它和 core 的內存動作混爲一談。

## 2. Core ↔ Server 的換行 JSON 協議

`src/uds-server` 使用 `net.createServer`；Unix `/tmp/astro.sock`，Windows `\\?\pipe\astro-pipe`。Unix 加載模塊時刪除已存在 socket 文件；listen 遇 `EADDRINUSE` 退出 1。只保留一個當前 clientSocket 和一個接收 buffer；連接時重置 buffer。它不是按多客戶端會話隔離的 RPC 服務。

| 操作 | 行爲 |
|---|---|
| `sendMessage(data)` | 有當前 client 則 JSON.stringify + `\n` 寫出並返回 true；無 client 返回 false；pong 是裸文本 `pong\n` |
| `sendRequest(data,timeout=5000)` | 無 client 立即 reject；遞增 requestId，保存 resolve/reject/timer，再寫 `{requestId,...data}\n` |
| 正常響應 | 非空行 JSON 解析，requestId 命中 pending 時清 timer、刪 pending，以響應 `.data` resolve |
| 未匹配消息 | 調用單個 recvMessageFn；心跳 ping 直接回 pong |
| 分包/粘包 | 累積字符串，按換行拆幀，最後未完成的一行留 buffer |
| 斷線/error | 清 clientSocket 和 buffer，取消全部 request timer，並逐個 reject；沒有離線排隊重放 |
| 請求超時 | 刪該 pending，reject `Request timeout after …ms`；不自動重發 |
| 無法解析的行 | 記錯後繼續；不是請求恢復憑據 |

requestId 是管理 RPC 身份，**不是交易所訂單 client ID**。連接一致性校驗與卡片更新/利潤/重置等消息類型見 [運行時 IPC 表](runtime.md)。Core 重連 5 秒、心跳 3 秒屬於客戶端；server 默認請求超時 5 秒屬於另一層，不能合併成一個“5秒刷新”。

## 3. 管理 WebSocket

`src/wsServer` 的入口僅接受 `wsLogsPath`，比較不區分大小寫。握手順序：連接總數 → 按 trust proxy 解析客戶端 IP/白名單 → Origin → URL pathname → session token 與可選 device_ticket。Origin 必須可解析、host 與請求 host 忽略大小寫一致，協議與 socket 是否 TLS 相符；缺少 Origin 也拒絕。

- `WS_MAX_CONNECTIONS` 默認 **50**，必須正安全整數；當前 server.clients.size 大於上限以 **1013/server busy** 關閉。
- IP、Origin、路徑、會話不合法使用 **1008**；成功記 `ts/meta/auth/sid/isAlive`，發送 `type=auth` ACK，並加入已認證客戶端列表。
- **15000ms** 全局廣播 JSON `{type:"heartbeat",data:{ts}}`，屬於應用層心跳。
- **80000ms** 每連接執行協議 ping：若上次 isAlive=false，移除並 terminate；會話已撤銷則 1008 關閉；否則 isAlive=false 並 ping。pong 回調恢復 isAlive。這個檢查是下一次 ping 週期判死，不是每 15 秒 ping。
- 廣播再次檢查連接與會話有效性，撤銷/過期的連接關閉；session 的活躍刷新由共享 sessionStore 完成，具體期限見認證章。
- close 清掉 ping timer 和客戶端條目；timer 使用 unref，不單獨維持進程存活。

`startWsServer` 同時啓動 core 日誌 tailer 與無交易新卡自動刪除監視器；後者實際週期爲 **10000ms**，完整刪除條件見管理 API 章。

## 4. 日誌不僅用於展示

Core 和 server 均把 console 接到 winston。共同格式 `YYYY-MM-DD HH:mm:ss:SSS level: message`，summary 下按日 `all-%DATE%.log`，保留 **3d**，不壓縮；core 單卷 **1024m**，server **500m**。對象走 JSON stringify，Error 優先 stack；無參數忽略。server 的 error 還過濾單個無屬性普通對象，不能據此推定所有業務錯誤被吞。

`wsServer.startWsServer@18..79` 監聽 `astro-core/logs/summary/`。`utils/logTailer.createLogTailer` 默認 **3000ms** tick，並配合 fs watcher 讀取新增字節；維護 filePosition、lineBuffer、fileLock 和讀取代際。發現文件截斷重置位置/半行；日期切換關閉舊 watcher、失效舊讀取並切換文件；watcher 缺失時重建。stop 取消 interval/watcher，並讓舊異步讀取失效。未結束的一行暫存，不能提前按完整消息處理；異常不把舊讀取結果寫進新文件狀態。

`processLogLine` 的分流順序：

1. 包含 `SET-DISABLE-OPEN:` 時按匹配的 pairId 調 `handleSetDisableOpen` 並返回。該函數讀 strategy.json，找到卡片且 disableOpen 尚不爲 true 時，**同步寫回 disableOpen=true**，再發送 `[uin]-freshCard`。因此該日誌串具有持久配置副作用（`handleSetDisableOpen@98..209`）。
2. `[uiw]->` 或 `[uin]->` 進入共享 warning 緩存並可廣播。
3. `TRADE DETAIL->` 可廣播。
4. 其他行只有匹配 LOG_PATTERNS（交易/倉位/利潤等選定模式）才廣播；未匹配丟棄。

廣播封裝爲 `{type:"logs",data:{data:line+"\n"}}`。`addWsMessage` 也複用這一信封。這不是全部 stdout 鏡像，也不是持久交易事實源。

## 5. PM2 控制的生命週期

`routes/pm2-mgr` 實際導出 PM2 工具而非獨立掛載 REST router；config 路由調用它的 list/check/start/stop/restart/restartAll。共享 `isConnecting/isConnected/connectionQueue/activeOperations`：已有連接遞增活躍操作數並執行；連接中把回調入隊，單次 connect 完成後排隊消費。

Windows 在斷連後再次連接前補足 **1800ms** 間隔；其他平臺不走該等待。`disconnectPM2` 隨操作完成遞減 activeOperations，僅無活躍操作時斷連並記 lastDisconnectTime。`pm2StopIfOnline` 先 describe，只有 online 才 stop；未在線直接返回。因此“停止”接口不必等同無條件 kill。具體傳入 appName/啓動路徑/重啓前配置保存順序由 config 路由決定，見 API 章。

## 6. 重建時必須分清的三種確認

| 確認 | 能說明的事 |
|---|---|
| HTTP 保存成功 / PM2 回調成功 | 配置文件或進程控制操作返回 |
| UDS requestId 響應 | core 處理器已返回相應管理響應 |
| 交易所 ACK、私有成交/REST 查詢 | 訂單和倉位事實，詳見訂單狀態機 |

管理保存成功不能代替訂單成交確認；日誌刷新也不能代替訂單恢復。原程序各處確有跨文件、SQL、UDS 的獨立步驟，本規格保留這些順序，不替它虛構統一事務。

## 發佈包升級器

`astro-server/upgrade.jsc` 是單獨執行入口，模塊加載即調用 upgrade；目標版本優先 `TARGET_VERSION`，其次 argv[2]，都沒有則使用 GitHub releases 響應的第一項。指定版本時按 tag 去掉 v 後比較；找不到退出1。它請求 `https://api.github.com/repos/astro-btc/astro/releases`，使用所選 release 的第一個 asset，不按包名排序或從多個 asset 自動判別平臺。

`upgrade@548..1187` 清理並重建 server/install，取 asset.name 的 basename 並驗證名稱，下載 stream 到本地文件，等待 writer finish；僅支持 .zip，以 adm-zip extractAllTo 解壓。隨後從**解壓後的包**移除 core/strategy.json、core/config/keys.json、core/config/settings.json、server/.env，避免複製這些默認配置覆蓋既有安裝。目標原 core/src、server/src 先遞歸移除，再遞歸複製 astro-admin/core/server 到父目錄。目標源目錄缺失時日誌記錄並跳過。

複製後在 core、server 兩目錄分別同步執行 yarn。每次依賴安裝異常分別捕獲並記錄，之後仍可能打印 upgrade completed；不能只憑最後一行判定兩個安裝都成功。外層異常記錄錯誤，沒有可見事務性回滾、目錄交換或自動恢復舊版本的分支。本次調查只讀取字節碼，未執行升級器、下載新包或更改運行安裝。

## IP、瀏覽器狀態備份與充提網絡查詢

這些是 server 管理功能，不能與 core 行情、賬戶倉位或網絡延遲混用。

**IP 白名單**（`utils/ipWhitelist`）：`IP_WHITELIST` 按逗號拆分，trim、刪除IPv6 zone後綴、把`::ffff:`映射回IPv4，再用`net.isIP`驗證並去重；只接受單個IP，輸入CIDR不會通過這裏的normalize。非空列表用proxyaddr.compile生成matcher；列表爲空時middleware直接next。啓用後，不匹配的HTTP返回403 HTML和Cache-Control:no-store。add/remove驗證IP，已有/未變化返回false，變化保存到`.env`並更新內存matcher，不等重啓（normalizeIp@0–122、parseWhitelist@0–207、middleware@0–115）。

`utils/index.getTrustedClientIp@0–229` 先取socket/connection remoteAddress；只有直接peer屬於Cloudflare代理地址段，才採用規範化後的`cf-connecting-ip`。該值屬於pseudo IPv4時優先`cf-connecting-ipv6`。其它情況僅在顯式傳入trust函數時通過proxyaddr解析；最終順序爲有效req.ip、trust解析值、remoteAddress、空串。HTTP/WS調用共享此入口，不能無條件信任轉發頭。

**瀏覽器狀態備份**（`routes/browser-cache`）實際是`POST /browser-cache/upload`、`GET /browser-cache/download`，都經過commonMiddlewares。upload讀取`body.payload`，要求非空對象且非數組，最多200個key，所有value必須是字符串；`JSON.stringify(payload).length`不得大於524288。儘管錯誤文案稱bytes，實際量的是JS字符串長度。保存`{payload,updatedAt:Date.now()}`到server的`data/browser-cache.json`，直接同步覆蓋；寫入失敗返回500。成功響應data含updatedAt/count。download在文件不存在、解析失敗或無payload時返回空結果；存在時返回payload和updatedAt（缺省0）。該路由沒有刪除緩存或清會話的實現；瀏覽器怎樣應用下載結果屬於UI。（upload閉包@0–750、download閉包@0–263。）

**充提網絡狀態**：`POST /network/check-network`接收`{coin,exchange}`，只分發Binance、Bybit、OKX、Gate、Bitget，結果放入`data`。這裏的network指幣種充值/提現鏈，不是ping、網速或API健康檢查。缺輸入/不支持交易所返回400；Bybit/OKX讀取keys供私有資產目錄使用，讀不到時helper返回null。

| helper | 數據來源 | 每鏈返回 `{chain,deposit,withdraw}` |
|---|---|---|
| Binance | `https://www.binance.info/zh-TW/network` HTML中的`__APP_DATA`，遍歷appState.loader.dataByRouteId取depositWithdrawStatus | network、depositEnable、withdrawEnable原字段；成功全表緩存10000ms |
| Bybit | 簽名GET `/v5/asset/coin/query-info` | chain、chainDeposit==="1"、chainWithdraw==="1" |
| OKX | 簽名GET `/api/v5/asset/currencies` | chain、canDep===true、canWd===true |
| Gate | GET `/api/v4/spot/currencies/<coin>` | chains[].name、!deposit_disabled、!withdraw_disabled |
| Bitget | GET `/api/v2/spot/public/coins?coin=<coin>` | chain、String(rechargeable)==="true"、String(withdrawable)==="true" |

Binance的HTML先按script標記切出JSON，parse失敗嘗試處理轉義後再parse；找不到數據/幣種或HTTP錯誤返回null，不僞造充值/提現關閉。其他helper也把請求或匹配失敗返回null，不能把null等同於合法空網絡列表。以上字段和解析順序見`utils/exchangeNetwork.check*Network`與其map閉包；這是按管理請求觸發的查詢，不是後臺定時探測。
