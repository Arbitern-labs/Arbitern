# 插件運行時

工作臺的「系統設定 → 插件」管理套件、設定與授權。ZIP 及內置套件安裝後初始停用。啓用時需確認批准的網絡地址、Core scope 與授權。設定或授權變更只重啓該插件。停用、刪除及重裝先停止接收面板操作，撤銷實例身份，再回收子進程。重裝內置套件生成新身份、還原預設設定並保留資料。刪除移除快照與資料。持久標記確保首次預裝只執行一次。第 2 步的正式鏡像沒有預裝套件，測試套件只供驗證。

## 套件

ZIP 根目錄包含 `plugin.json`、`main.ts` 及可選的 `panel/`。清單字段如下。

- `id`、`version`、`title`、`description` 描述套件。ID 使用最多 48 個小寫 ASCII 字母、數字和連字符。
- `permissions.net` 列出精確 `host:port`。`permissions.core` 使用 [Core v1 scope 和 grants](core-api-v1.md)，卡片讀、卡片命令與品種授權各自獨立。批准值必須是清單請求的子集。
- `settingsSchema` 按名稱指定 `type`，支援 `string`、`number`、`boolean`。可選 `required`，缺值時顯示待配置。字串可標記 `secret`，禁止內置預設值。管理 API 省略敏感值，控制資料庫保存操作者輸入，備份應與控制資料同級保護。
- `defaults` 指定安裝和重裝的預設設定。`panel.entry` 是 `panel/` 下的 HTML 相對路徑。`panel.operations` 列出可從面板呼叫的操作。

HTTP 串流到暫存檔，壓縮上限 10 MiB，解壓上限 50 MiB，最多 1,000 項。路徑只接受常規檔案、目錄及受限 ASCII 名稱，拒絕連結、重名和逃逸。安裝器語法解析面板目錄以外的所有 TypeScript 檔案。靜態匯入只支援套件內相對 `.ts` 路徑與 `arbitern:plugin`。動態匯入、網絡與套件 specifier、TypeScript 外部載入指令都會被拒絕。原始碼每檔最多 512 KiB，合計 4 MiB。

SQLite `plugins` 表保存身份、版本、來源、安裝時間、啓用、設定與批准值。控制資料目錄的 `plugins/<id>/<token_id>/package/` 保存已校驗快照，`plugins/<id>/data/` 保存插件可寫檔案。啓動按表行清理孤兒快照、暫存檔和實例快取。

## 實例與 SDK

子進程經 stdin 接收啓動訊框。實例 Bearer 的摘要在 Core 內存中保存，租期 30 秒並隨健康探測續期。退出、停用和配置變更會撤銷 Bearer 與相關串流。插件專用 loopback listener 只掛 `/api/core/v1` 並只接受實例 Bearer。普通令牌管理與公開 Core v1 繼續服務操作者和過渡部署身份。

Supervisor 最多啓用 8 個插件，每 5 秒探測健康，管道每訊框最多 64 KiB。啓動逾時、退出或失去響應時按 1 至 60 秒退避重啓。關閉時限時執行 `onStop`，之後強制回收。Deno 環境清空，網絡授權限於批准地址及 Core loopback，讀寫限於插件自己的資料目錄。V8 old-space 暫定 128 MiB。應只安裝操作者信任的程式。網絡權限涵蓋連入與連出，域名可解析至私網。CPU、RSS、磁碟硬配額與敵對程式所需的 OS 隔離待確認。

`main.ts` 預設匯出 `Plugin`，可實作 `onStart(ctx)`、`onEvent(event, ctx)`、`onStop(ctx)` 及具名 `routes`。`events` 指定要按序交給 `onEvent` 的 Core 事件過濾條件。從 `arbitern:plugin` 匯入 SDK 類型。`ctx.core` 提供目錄、行情、BBO 租約、事件 WS 及帶 ETag 和冪等鍵的卡片命令，Core 按批准授權決定結果。`ctx.settings` 提供實例設定，`ctx.storage` 提供最多 16 KiB 的相對路徑儲存，`ctx.log` 提供有界分級日誌。Core 記錄插件 ID 和級別，子進程提供的任意文字不寫入持久日誌。

## 工作臺介面

管理路由沿用工作臺的 Cookie／CSRF 保護。

| 方法與路徑 | 用途 |
|---|---|
| `GET /api/v1/plugin-packages` | 狀態、設定 schema、脫敏設定、請求和有效授權 |
| `POST /api/v1/plugin-packages` | 上傳原始 ZIP 請求體 |
| `PUT /api/v1/plugin-packages/{id}` | 寫入 `enabled`、`approval` 或 `settings`，設定值可用 `null` 移除 |
| `DELETE /api/v1/plugin-packages/{id}` | 回收並刪除插件 |
| `POST /api/v1/plugin-packages/{id}/reinstall` | 從內置套件安裝或重裝 |
| `GET /api/v1/plugin-registry` | 生成面板入口。停用、待配置或無面板的表行使用不啓用標記 |
| `POST /api/v1/plugin-packages/{id}/panel` | 以 `{op,args}` 轉發已聲明操作 |

父頁以不透明來源的沙箱 iframe、nonce 及專屬 MessagePort 綁定插件身份，再用同源 API 轉發。靜態資源從已配置插件的 `panel/` 目錄供應，CSP 限制外連、表單及基底 URL。過渡期保留靜態清單中的舊入口，表中同名記錄優先。

## 本地驗證

Dockerfile 固定 Deno 版本和歸檔摘要。本機若未安裝，將同版已驗證執行檔放在 `.claude/tools/deno/deno`。可用 `ARBITERN_DENO_BIN` 指定本地執行檔，`ARBITERN_PLUGIN_SDK_DIR` 和 `ARBITERN_BUNDLED_PLUGINS_DIR` 可覆寫預設套件路徑。測試使用離線 Core 路由和 `plugins/fixtures/runtime-probe`。

```bash
CARGO_BUILD_JOBS=1 cargo test -p arb-engine --bin arb-engine plugin_runtime::tests -- --include-ignored
```
