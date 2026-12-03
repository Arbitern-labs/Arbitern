# 插件運行時

工作臺的「系統設定 → 插件」管理套件、設定與授權。首次啓動預裝並啓用機會與進階機會，批准兩者宣告的 `read:catalog` 與 `read:markets`。ZIP 與手動重裝的套件初始停用，啓用時由操作者確認授權。設定或授權變更只重啓該插件。停用、刪除及重裝先停止接收面板操作，撤銷實例身份，再回收子進程。重裝內置套件生成新身份、還原預設設定和空資料庫，保留相對路徑儲存。刪除移除快照與資料。持久標記確保首次預裝只執行一次。正式鏡像預裝機會、進階機會及通知。通知首次啓動即啓用，預設無渠道及授權。測試套件只供驗證。

## 套件

ZIP 根目錄包含 `plugin.json`、`main.ts` 及可選的 `panel/`。清單字段如下。

- `id`、`version`、`title`、`description` 描述套件。ID 使用最多 48 個小寫 ASCII 字母、數字和連字符。
- `permissions.net` 列出精確 `host:port`。`permissions.core` 使用 [Core v1 scope 和 grants](core-api-v1.md)，卡片讀、卡片命令與品種授權各自獨立。批准值必須是清單請求的子集。
- `settingsSchema` 按名稱指定 `type`，支援 `string`、`number`、`boolean`。可選 `required`，缺值時顯示待配置。字串可標記 `secret`，禁止內置預設值。管理 API 省略敏感值，控制資料庫保存操作者輸入，備份應與控制資料同級保護。
- `networkUrlSetting` 可指定一個已宣告的字串設定。非空值必須是無憑據的 HTTP(S) URL，宿主用其主機和端口生成一項待批准的網絡權限。更改來源主機或端口會移除舊授權。
- `channelPermissionsSetting` 可指定一個已宣告的敏感字串設定。其 JSON 字串內每項的 `url`、`cards` 和 `symbols` 只用於產生待批准的精確主機、卡片和品種權限。移除的主體和主機會一併撤銷。
- `defaults` 指定安裝和重裝的預設設定。`panel.entry` 是 `panel/` 下的 HTML 相對路徑。`panel.operations` 列出可從面板呼叫的操作。

HTTP 串流到暫存檔，壓縮上限 10 MiB，解壓上限 50 MiB，最多 1,000 項。路徑只接受常規檔案、目錄及受限 ASCII 名稱，拒絕連結、重名和逃逸。安裝器語法解析面板目錄以外的所有 TypeScript 檔案。靜態匯入只支援套件內相對 `.ts` 路徑與 `arbitern:plugin`。動態匯入、網絡與套件 specifier、TypeScript 外部載入指令都會被拒絕。原始碼每檔最多 512 KiB，合計 4 MiB。

SQLite `plugins` 表保存身份、版本、來源、安裝時間、啓用、設定與批准值。控制資料目錄的 `plugins/<id>/<token_id>/package/` 保存已校驗快照，`plugins/<id>/data/storage/` 保存插件可寫檔案。啓動按表行清理孤兒快照、暫存檔和實例快取。

## 實例與 SDK

子進程經 stdin 接收啓動訊框。實例 Bearer 的摘要在 Core 內存中保存，租期 30 秒並隨健康探測續期。退出、停用和配置變更會撤銷 Bearer 與相關串流。插件專用 loopback listener 只掛 `/api/core/v1` 並只接受實例 Bearer。公開 Core v1 接受操作者簽發的令牌。

Supervisor 最多啓用 8 個插件，每 5 秒探測健康，管道每訊框最多 64 KiB。啓動逾時、退出或失去響應時按 1 至 60 秒退避重啓。關閉時限時執行 `onStop`，之後強制回收。Deno 環境清空，網絡授權限於批准地址及 Core loopback，讀寫限於插件自己的 `data/storage/`。V8 old-space 暫定 128 MiB。應只安裝操作者信任的程式。網絡權限涵蓋連入與連出，域名可解析至私網。CPU、RSS、磁碟硬配額與敵對程式所需的 OS 隔離待確認。

`main.ts` 預設匯出 `Plugin`，可實作 `onStart(ctx)`、`onEvent(event, ctx)`、`onStop(ctx)` 及具名 `routes`。`events` 指定要按序交給 `onEvent` 的 Core 事件過濾條件。從 `arbitern:plugin` 匯入 SDK 類型。`ctx.core` 提供目錄、行情、`history.candles/rates`、BBO 租約、事件 WS 及帶 ETag 和冪等鍵的卡片命令，Core 按批准授權決定結果。`ctx.settings` 提供實例設定，`ctx.approval` 提供實例已批准的網絡地址及 Core grants，`ctx.storage` 提供總計最多 1 MiB 的相對路徑儲存，`ctx.log` 提供有界分級日誌。Core 記錄插件 ID 和級別，子進程提供的任意文字不寫入持久日誌。

`ctx.db.query(sql, params)` 回傳依欄位順序排列的 JSON 標量列，`execute(sql, params)` 回傳變更筆數，`transaction([{sql, params}])` 原子執行最多 8 條寫入語句。SQL 與參數分開傳遞，每項只接受一條語句。Core 經 Supervisor 管道執行，首次呼叫建立 `plugins/<id>/data/plugin.sqlite3`。每條語句限時 100 ms，結果最多 512 列和 48 KiB，資料庫上限 16 MiB。SQLite 授權器只放行指定唯讀 PRAGMA，並阻止附加其他資料庫及載入擴展。刪除插件一併移除檔案，重新安裝會從空資料庫開始。插件只保存自身資料，行情歷史透過 Core 取得。

## 工作臺介面

管理路由沿用工作臺的 Cookie／CSRF 保護。

| 方法與路徑 | 用途 |
|---|---|
| `GET /api/v1/plugin-packages` | 狀態、設定 schema、脫敏設定、請求和有效授權 |
| `POST /api/v1/plugin-packages` | 上傳原始 ZIP 請求體 |
| `PUT /api/v1/plugin-packages/{id}` | 寫入 `enabled`、`approval` 或 `settings`，設定值可用 `null` 移除 |
| `DELETE /api/v1/plugin-packages/{id}` | 回收並刪除插件 |
| `POST /api/v1/plugin-packages/{id}/reinstall` | 從內置套件安裝或重裝 |
| `GET /api/v1/plugin-registry` | 生成面板入口和宣告的管道操作。內置面板另帶宿主操作清單。停用、待配置或無面板的表行使用不啓用標記 |
| `POST /api/v1/plugin-packages/{id}/panel` | 以 `{op,args}` 轉發已聲明操作 |

父頁以不透明來源的沙箱 iframe、nonce 及專屬 MessagePort 綁定插件身份，再用同源 API 轉發。靜態資源從已配置插件的 `panel/` 目錄供應，CSP 限制外連、表單及基底 URL。工作臺只從 SQLite 註冊表取得面板清單（含內置機會、進階機會和通知面板）。內置面板的 `storage.get` 和 `storage.set` 使用按插件 ID 隔離的瀏覽器 KV，每個插件的序列化資料上限爲 16 KiB。

## 內置套件操作

首次啓動後工作臺顯示機會和進階機會入口。操作者可以在「系統設定 → 插件」停用、刪除或重新安裝。機會的 `sourceUrl` 預設留空，面板顯示 `source not configured`。填寫不含憑據的雙榜端點 URL，將設定頁列出的精確 `host:port` 填入網絡批准欄後保存。外部請求禁止 HTTP 重新導向。

機會從價差榜和資金費榜各取前 100 行，用 Core 目錄和規格確認候選。上游比較價按 USDT／標的顯示，資金費差按各腿週期折算爲每 8 小時。面板經有界分頁讀榜，兩腿詳情分別列出 Core 原生報價、規格和資金費。資金費榜失敗時繼續展示價差榜。

進階機會將監控組與偏好保存於宿主按插件 ID 隔離的瀏覽器儲存。按監控組繪圖，經宿主讀 Core 的 5 分鐘線，選定配對後經插件讀兩腿盤口與資金費。兩面板缺新鮮盤口時短租缺失品種，加入自選均由宿主查目錄並確認。進階機會可附窗口起點比值。

### 通知設定

在「系統設定 → 插件 → 通知 → 授權與設定」填入寫入後不回顯的 `channels` JSON 陣列。最多 16 個渠道、合計 128 個不同主體，設定字串最多 4096 位元組。渠道可設 `selfChecks: true` 接收自檢完成事件，所有自檢渠道共用一個主體名額，並需批准 `read:selfcheck`。每項使用穩定的 `id`、顯示用 `name`、`kind`（`lark`、`bark` 或 `telegram`）、精確的 `cards`／`symbols` 陣列和完整 `url`。Telegram 使用含 bot token 的完整 sendMessage URL，另填字串 `chatId`。URL 及 chat ID 都在同一敏感設定內。更新須重新提交整個陣列，填 `[]` 清空。更換目的地時使用新的渠道 ID。

保存渠道會列出待批准的 `host:port`、卡片 ID 及完整品種鍵。批准所需的地址、`read:events`、卡片所需的 `read:cards` 及對應主體，再保存。渠道只接收同時命中自身設定與批准範圍的事件。相同主體共用串流，每連線最多 64 個主體，每實例最多兩條連線。面板顯示渠道狀態和缺口，測試操作向已批准主機發送一條測試訊息。HTTP 重新導向停用。

插件的 SQLite 使用 `stream_progress`（精確篩選的游標）、`deliveries`（每渠道及事件 ID 的已處理標記）、`channel_status`（最近投遞結果）及 `stream_gaps`（回放缺口）。相同篩選重連從最後處理游標續接。收到 `resync_required` 後記錄缺口並省略舊游標重訂閱。篩選集合變動時新分組從當前位置起訂。暫時性 HTTP 失敗最多嘗試三次，耗盡後保存結果並繼續消費。去重保留覆蓋回放窗口的最新 4096 筆，每分組按序處理。移除渠道會清除其去重與狀態記錄。若接收端已收訊息而本地結果尚未提交，重啓後仍可能重複投遞。

## 本地驗證

Dockerfile 固定 Deno 版本和歸檔摘要。本機若未安裝，將同版已驗證執行檔放在 `.claude/tools/deno/deno`。可用 `ARBITERN_DENO_BIN` 指定本地執行檔，`ARBITERN_PLUGIN_SDK_DIR` 和 `ARBITERN_BUNDLED_PLUGINS_DIR` 可覆寫預設套件路徑。測試使用離線 Core 路由、`plugins/fixtures/runtime-probe` 及本機假機會源。用 `npm --prefix web/control-ui run build:plugins` 生成本機預裝套件。

```bash
CARGO_BUILD_JOBS=1 cargo test -p arb-engine --bin arb-engine plugin_runtime::tests -- --include-ignored
deno test --allow-net=127.0.0.1 --import-map=plugins/fixtures/notifications/imports.json plugins/fixtures/notifications/delivery_test.ts
```

機會和進階機會的瀏覽器驗收使用本機假 Core 與實際 Deno 管道。通知的投遞驗證使用本機 WebSocket 和 HTTP 接收端。構建 UI 和插件面板後運行對應腳本。

```bash
npm --prefix web/control-ui run build
npm --prefix web/control-ui run build:plugins
node scripts/test-opportunities-plugin.cjs
node scripts/test-xsec-plugin.cjs
node scripts/test-notifications-plugin.cjs
```
