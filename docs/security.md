# 安全邊界

## 當前狀態

當前生產程序連接公開市場數據，並會爲本地已保存賬戶啓動私有賬戶數據面與賬戶綁定的執行能力。一個邏輯賬戶保存一份 Venue 憑據集合、禁用狀態、多個啓用產品市場，以及上一次成功發現的可用產品、賬戶模式、資金權限狀態和驗證時間；全部八個 Venue 都嘗試驗證交易所身份、賬戶模式和實際交易權限；按 2026-10-12 用戶確認的規則，驗證失敗仍以 `unverified` 加密保存，不啓動私有同步或執行，也不僞造交易所 UID。普通啓動和賬戶設置更新只讀取這份持久化能力快照；新增賬戶、未驗證記錄啓動重試、舊記錄遷移或用戶顯式刷新才訪問權限端點，刷新失敗不會清空上一次有效結果。能夠從官方 Key 信息觀察到提現或資金 Transfer 寫權限時，後臺保存該狀態並由前端持續提示，但不阻止保存、同步或交易；Gate 仍拒絕當前運行時無法完整約束的交易對白名單。發現成功與失敗的憑據均進入本地 AES-256-GCM 加密庫，失敗原因只通過脫敏診斷展示。保存後的運行時纔爲各啓用產品分別取得快照並啓動私有流；某個產品暫時不可用會記錄爲該產品運行狀態，不回滾或刪除已經發現並加密保存的邏輯賬戶。只有首次快照成功且仍爲 `running` 的精確賬戶產品才註冊 prepare/place/query/cancel/history 能力，停止時同步註銷。Kraken 因官方 Spot/Futures 憑據彼此獨立，在同一密文中保存兩組 Key/Secret；其他 Venue 繼續保存其協議要求的一組憑據。實時及補拉的 Order/Fill/Funding、派生 Episode、通知配置與訪問令牌摘要寫入同一受保護控制目錄的 SQLite。控制 API 與 PWA 由同一進程提供。控制台支援上游身分准入與獨立 TOTP 兩種模式，認證狀態不進入交易 Engine、Domain 或逐 Tick 熱路徑。資金劃轉仍未接入。

WebSocket 客戶端使用 rustls 與 Web PKI 根證書，依賴配置見 [根 Cargo 清單](/Cargo.toml)。全局 Rust lint 禁止 unsafe code。

## 安全邊界與關鍵文件

- [根 Cargo 清單](/Cargo.toml)：TLS、WebSocket 和序列化等共享依賴及 lint。
- [Cargo.lock](/Cargo.lock)：實際解析的依賴版本。
- [.gitignore](/.gitignore)：本地 `.env` 已被忽略，但項目當前沒有環境加載器或示例文件。
- [Cross Margin 利率輪詢](/crates/adapters/binance/src/market_data/cross_margin/interest.rs)：使用 HMAC-SHA256 對 query string 簽名，只請求下一小時利率與歷史借貸費率；不記錄 header、簽名或響應正文。
- [Gate CrossEx 簽名](/crates/adapters/gate/src/cross_ex/auth.rs)：使用 HMAC-SHA512 簽名，只請求 `market/tickers` 與 `funding_info`；不記錄 key、secret、signature 或響應正文。
- [訂單執行 Port](/crates/ports/src/order_execution.rs) / [執行契約](/docs/order-execution.md)：統一錯誤將超時/未知響應標成 `Indeterminate`，防止把“結果未知”當作“明確失敗”直接重試。
- 各 Venue 的 `src/execution/<market>/`：對外實現已按精確賬戶產品裝配的 prepare/place/query/cancel/history 協議；`src/shared` 只保存同 Venue 可複用且不跨產品共享運行時實例的認證、協議與傳輸輔助。憑據對象的 `Debug` 會脫敏 secret/private key，不提供默認環境變量加載器。
- 各 Venue 的 `src/account/<market>/`：實現已由賬戶運行時裝配的私有 REST 快照和 WS 賬戶流；登錄、訂閱和續期錯誤只返回脫敏類別，不記錄認證幀、完整私有消息、ListenKey/token 或賬戶載荷。
- [Playground](/apps/playground)：可發起外部 HTTP 請求，必須與生產數據路徑隔離。
- [控制 API](/crates/adapters/control-api/src/lib.rs)：固定使用端口 `8787`，默認綁定 `127.0.0.1:8787`。控制台的非 loopback 監聽、會話、CSRF 與首次綁定規則見下方。一般控制請求體上限爲 32 KiB。插件上傳及面板轉發分別使用 10 MiB 與 60 KiB 上限；賬戶驗證只返回產品、交易所錯誤碼、最多 240 個無控制字符的錯誤消息和固定權限摘要，不返回 header、簽名、請求 URL 或完整私有響應。
- [賬戶憑據與能力庫](/apps/arb-engine/src/account_store.rs)：schema v3 分離交易所 `exchange_account_id` 與全局唯一用戶 `alias`，持久化上一次成功發現的產品能力和賬戶模式，並以邏輯記錄 ID、Venue 和交易所 UID 作爲 AES-256-GCM AAD；Kraken 密文包含 Spot/Futures 兩組 Key/Secret，Aster 只保存 EVM 私鑰。v1/v2 記錄原子升級後標記爲待身份重發現，早期缺少身份標誌的 v3 記錄按待重發現兼容讀取並原子補寫，Gate CrossEx 同憑據舊記錄併入 Gate 邏輯賬戶；遷移後與已有 arbitern `(exchange account ID, Venue)` 主鍵碰撞的舊記錄不會啓動重複賬戶運行時。Unix 目錄/文件權限分別爲 `0700`/`0600`，臨時文件落盤後原子替換。
- [賬戶運行時](/apps/arb-engine/src/account_runtime.rs)：向 API 暴露逐市場階段、計數、成功時間與狀態說明；已知錯誤映射爲固定診斷，其他 Adapter 錯誤去控制字符並截斷到 180 字符。Adapter 錯誤類型不得包含 header、簽名、憑據或完整私有載荷，祕密只保留在服務端 Adapter 實例。
- [SQLite 賬本](/crates/adapters/sqlite/src/lib.rs)：由事實/控制/Operator 狀態 Port 注入，默認路徑爲控制目錄下 `ledger.sqlite3`；會話和訪問令牌只存 SHA-256 摘要，插件敏感設定則保存在 `plugins.settings_json`，其中通知渠道可含 webhook URL 或目的地憑據，因此數據庫、WAL、SHM 與備份必須作爲同一高敏感數據集保護。
- 通知 URL 與 Telegram chat ID 只經敏感插件設定寫入。控制 API 和通知面板省略敏感值以及服務商響應。Deno 網絡只批准精確渠道地址及插件用 Core loopback，HTTP 重新導向停用。見[通知設定](plugin-runtime.md#通知設定)。

## 訪問令牌

控制台透過 `/api/v1/tokens` 管理令牌。簽發請求包含 `alias` 及至少一項 `scopes`，支援 `read:catalog`、`read:markets`、`read:events`、`read:cards`、`cmd:cards`、`read:selfcheck` 和 `run:selfcheck`。設定頁可為 `cmd:cards` 填寫可命令卡片 ID（`grants.commandCardIds`）。卡片讀取與事件可見性由 `grants.cardIds` 授權，品種事件由 `grants.symbolKeys` 授權。卡片命令另需 `cmd:cards` 和 `grants.commandCardIds`。新權限預設沒有任何卡片授權。列表與簽發回傳的元資料包含權限和非空授權清單，明文只在簽發回應中顯示一次。修改權限需另行簽發並撤銷舊令牌。見 [Core v1 卡片狀態與命令](./core-api-v1.md#卡片狀態與命令)。

`/api/v1` 一律拒絕 Bearer，並依控制台認證模式校驗會話及寫請求 CSRF。`/api/core/v1` 的只讀 REST 和行情 WebSocket 使用獨立的 Bearer 鑑權。缺少、無效或已撤銷的令牌回傳 401，缺少所需 scope 回傳 403。兩個 scope 的品種授權集合均為當前公開目錄。行情流以令牌 ID 限制連線及品種，撤銷後即取消已有流。見 [Core v1 行情 WebSocket](./core-api-v1.md#行情-websocket)。

MCP 入口 `/api/core/v1/mcp` 預設關閉，由控制台會話開啟。它只接受上述訪問令牌，工具轉發到同一 Core v1 路由，因此權限與 REST 完全相同。入口拒絕帶 `Origin` 的瀏覽器請求，不提供原始下單、賬戶、憑據、資金劃轉、全賬戶清理或插件管理。卡片命令建議使用獨立令牌，並只授權指定卡片。見 [Core v1 MCP](./core-api-v1.md#mcp)。

受管插件使用 Core 簽發的短期實例令牌，僅可連接專用 loopback Core v1 入口。令牌只在進程內保存摘要，退出、停用或重新配置時撤銷。公開 Core v1 使用操作者簽發的持久令牌。見[插件運行時](plugin-runtime.md#實例與-sdk)。

插件面板以 `sandbox="allow-scripts"` 建立 opaque origin。面板操作以已安裝套件的清單爲準，內置套件的宿主操作另由宿主白名單授權，重載及卸載時撤銷舊通道。插件儲存與控制台狀態分開，控制台 Cookie、CSRF 和 Core Bearer 均不透過通道傳送。`watch.add` 只在工作臺確認方向後由宿主送出控制台寫入。部署與協議見 [工作臺插件面板](deployment.md#工作臺插件面板)。

實例 Bearer 明文經 stdin 交付。面板 API 按已批准的清單操作轉發，插件靜態資源路由不含控制端點。敏感設定保存在受保護的控制資料庫，介面省略敏感值。安裝範圍限操作者信任的程式，CPU、RSS、磁碟和更強的 OS 檔案／網絡隔離待確認。見 [插件運行時](plugin-runtime.md)。


SQLite 的 `access_tokens` 建表定義直接增加必要的 `scopes_json` 欄位。P2a 使用新 schema 的資料庫，既有無權限欄位的 ledger 不會自動升級。

## 密鑰與配置規則

- 禁止把真實祕密寫入源碼、受版本控制配置、測試 fixture、日誌、截圖、文檔或提交歷史。
- Cross Margin 利率使用 `BINANCE_MARGIN_API_KEY` 與 `BINANCE_MARGIN_SECRET_KEY`；必須同時注入，代碼只報告已缺失/不完整，不回顯值。優先由部署平臺祕密存儲注入進程環境。
- Gate CrossEx 使用 `GATE_CROSSEX_API_KEY` 與 `GATE_CROSSEX_SECRET_KEY`；必須同時注入並僅授予行情讀取權限。缺失或 header 非法時只報告脫敏錯誤。
- 倉庫只提交不含真實值的配置模板，字段說明密鑰用途、權限範圍和驗證方式；示例值使用明顯佔位符。
- 驗證祕密配置時只報告“已配置/未配置”、權限範圍或脫敏標識，不回顯完整值。
- Margin API key 必須只授予讀取利率所需的最小權限、禁用提現和交易、限制網絡來源（服務支持時）、分環境隔離並有輪換/吊銷流程。
- 下單憑據應與行情只讀憑據、不同 Venue 和測試/生產環境隔離；只授予所需產品的交易權限，建議關閉提現，並在服務支持時限制來源 IP。系統檢測到資金操作權限時只告警，不把它當作交易門禁。
- Hyperliquid 必須使用專用 API wallet/private key，不復用保管資金的主錢包；私鑰不得進入 panic、錯誤鏈、結構化日誌或測試 fixture。
- 控制賬戶庫默認位於 `$XDG_DATA_HOME/arbitern/control` 或運行用戶的 `.local/share/arbitern/control`。生產環境應通過 `ARBITERN_CONTROL_MASTER_KEY` 注入獨立保存的 32 字節 Base64 主密鑰；未配置時程序會生成同目錄 `master.key`，這隻能防止賬戶文件單獨泄露，不能抵禦整個目錄同時被複制。
- 兩種模式共用加密 TOTP 密鑰與 12 小時會話。使用 `ARBITERN_AUTH_MASTER_KEY` 或控制目錄的 `auth.key` 加密，`auth.json` 只保存 Session 與 CSRF 摘要。舊 schema v1 仍會保留已綁定的加密 TOTP、作廢舊會話並移除舊帳密與初始化 Token。

### 控制台認證模式

- `ARBITERN_AUTH_MODE=cloudflare` 是默認設定。Cloudflare Access 負責身分准入，`ARBITERN_AUTH_REQUIRED=true` 允許非 loopback 監聽並開啓可選 TOTP。首次綁定可以跳過，綁定後要求 HttpOnly 會話 Cookie 及寫請求 CSRF，操作者可在設定移除 TOTP。生產 origin 應只允許經可信 Tunnel 或反向代理到達，並在該邊界校驗 Access JWT。應用依賴該校驗結果。
- `ARBITERN_AUTH_MODE=standalone` 允許非 loopback 監聽並強制 TOTP。健康檢查、認證引導及靜態資源公開。所有其他控制 API（包括 WebSocket、插件面板 RPC 及語言設定）需要有效的 HttpOnly 會話 Cookie，寫請求仍需 `X-CSRF-Token`。Core v1 與插件 loopback 監聽器各自校驗 Bearer。
- 尚未綁定時，控制目錄會存放 mode `0600` 的 `setup-code.txt`。初始化碼是 40 位隨機值，格式為 `XXXX-XXXX`。取得並確認 TOTP 綁定都需要此碼。成功綁定後初始化碼作廢並刪除，程序日誌不記錄其內容。啓動時缺少 `auth.json` 會生成新碼。獨立模式的設定頁只顯示綁定狀態，API 拒絕移除 TOTP。
- 獨立模式以實際 TCP 對端 IP 計算失敗次數，成功驗證會清除該 IP 的連續失敗。同一 IP 連續失敗 5 次鎖定 60 秒，之後每次失敗使鎖定時間翻倍，最多 1 小時。全局 10 分鐘內失敗 30 次會暫停驗證 5 分鐘。初始化碼和 TOTP 共用限制，受限請求返回 HTTP 429。各 TOTP 時間步只接受一次，綁定後登入需等驗證器顯示新碼。限制與防重放狀態在重啓時重置。
- 獨立模式可直接使用 HTTP。初始化碼、TOTP 與瀏覽器會話在 HTTP 上沒有傳輸加密，跨不可信網路應經 TLS 反向代理訪問。交易所 API Key 應停用提現權限並配置 IP 白名單。
- `arbitern_` 訪問令牌資源仍只在簽發響應中顯示明文，SQLite 只保存 SHA-256 摘要；它不構成 PWA 的瀏覽器會話。

## 常用檢查

```bash
# 查看依賴來源和特性
cargo tree --workspace

# 確認安全 lint 和代碼質量
cargo clippy --workspace --all-targets -- -D warnings

# 安裝對應工具後執行依賴漏洞審計
cargo audit
```

`cargo audit` 不是當前 workspace 依賴，只有本機安裝後可用。現有 CI 尚未加入祕密掃描；選擇工具時應確保掃描結果本身不在日誌中擴散祕密值。

## 重要約定

- 外部文本和 JSON 一律視爲不可信輸入；限制解析範圍，對缺字段、非法數字、未知頻道和異常 side 返回可控錯誤。
- 錯誤日誌提供 Venue、類別和脫敏上下文即可，不記錄私有載荷。
- 不通過關閉 TLS 校驗、接受無效證書或降級明文連接解決網絡問題。
- 新增 HTTP/WebSocket 端點配置時區分公開與私有地址，避免把內部代理或私有 URL 寫入倉庫。
- 簽名請求依賴本機毫秒時間；持續出現 `timestamp`/簽名錯誤時先修復時鐘同步，不擴大 `recvWindow` 掩蓋偏差。
- 賬戶綁定下單 Adapter 已進入 HedgingRuntime 生產裝配；只能由首次權威快照成功且仍爲 running 的精確賬戶產品註冊，執行前應用交易規則、arbitern 產品 capability、固定 5 tick IOC、僅開倉 prepare、reduce-only/close-only 與樂觀 Intent。仍需由部署方配置組織級名義金額、頻率、總敞口和熔斷政策。
- `Indeterminate` 代表請求可能已到交易所；已發請求的 Transport/Protocol/Rejected/Indeterminate 保留綁定原身份的 pending。既有 150ms 掃描每隔至少 4.8 秒查詢原單，未知結果不換 ID 重發。零成交終態可結束原單；正成交 delta 等待權威倉位覆蓋。pending 與批次只在進程內，SQLite 保存交易事實；重啓後須覈對交易所未決單與倉位，不宣稱持久請求恢復。
- SQLite 包含賬戶 ID、訂單、成交、費用、資金、倉位、Hedging 控制配置/歷史 Adjustment、成交後風險減倉檢查點、Episode、純監控定義/tombstone、通知祕密配置以及會話/訪問令牌摘要；逐 Tick Formula 當前目標、組合鎖、Intent 和補倉器內部活動狀態只存在內存。舊 entry/exit PairTarget 僅作爲遷移讀取後 tombstone。當前生產裝配使用僅運行用戶可進入的 `0700` 控制目錄；數據庫、WAL、SHM 與備份仍應一起加密/受控保存，禁止把賬本文件、轉儲或真實 payload 提交到倉庫或測試 fixture。

## 風險清單

- 當前沒有 CI 祕密掃描、依賴漏洞門禁或自動更新策略。
- 依賴版本有 [Cargo.lock](/Cargo.lock)，但沒有記錄審計頻率和責任人。
- 連接端點寫在源碼中，未來若直接替換爲私有代理地址，可能意外提交內部 URL。
- 控制檯會輸出完整公共行情和協議錯誤；已裝配簽名支線只輸出脫敏 endpoint 錯誤。下單 Adapter 當前不主動記錄私有響應，但未來裝配時仍需集中日誌過濾與審計策略。
- 默認 Cloudflare 模式的 Docker 配置通過宿主機 `127.0.0.1:8888`（容器內 8787）提供 origin HTTP；Cloudflare Access/Tunnel 終止瀏覽器側 HTTPS 並校驗訪問身份。應用默認不再追加驗證，只有綁定 TOTP 後才校驗 HttpOnly Session 和 CSRF。不能把 origin 端口直接暴露到公網，否則會繞過唯一必需的 Cloudflare 身份准入。
- arbitern 20 個產品級賬戶/執行/history 運行時已有確定性協議、裝配和恢復測試，但尚無覆蓋所有交易所的持續真實賬戶集成測試與統一跨產品限頻協調；脫敏 fixture 與單元簽名向量不能替代測試網和故障注入驗證。Coin-M/inverse 當前沒有生產 Adapter。
- [Playground](/apps/playground) 能獨立發起網絡請求，當前沒有出站域名策略。

## 後續待辦

- 在 CI 中增加祕密掃描、依賴審計、format/test/Clippy 門禁。
- 定義依賴更新和漏洞響應責任、嚴重級別與修復時限。
- 在新增可配置端點前實現類型化配置、允許範圍校驗和日誌脫敏。
- 在裝配私有交易能力前建立獨立 threat model、安全測試計劃、測試網驗收和緊急停機流程。

## 待確認事項

- SQLite 已開始接收私有流中的實時財務與交易事實；仍需確定保留、備份、訪問和刪除政策。
- 允許的出站網絡、代理、證書管理和部署祕密存儲方案。
- 漏洞掃描工具、執行頻率、告警渠道和例外審批流程。
- 私有交易憑據的權限、輪換週期、應急吊銷人與審計保留要求。

### 通知插件

通知插件的渠道管理沿用工作臺的 Cookie／CSRF 保護。Core 的插件管理 API 省略敏感渠道設定，實例只接收獲批卡片與品種的事件，且僅可投遞至已批准的精確主機與端口。控制資料卷和備份包含渠道憑據，應按敏感資料保護。HTTP 投遞禁止重導向。見[通知設定](plugin-runtime.md#通知設定)。

## 交易所自檢

`read:selfcheck` 讀取全實例自檢報告，並可配合 `read:events` 訂閱完成事件。`run:selfcheck` 只授權發起唯讀探測。兩項權限各自簽發，皆不受卡片或品種授權清單限制。每日排程透過既有控制台操作權限管理。

目前自檢只執行不需要 API Key 的公開讀取，報告只含公開品種和固定診斷欄位；`account` 可空且目前公開結果為 `null`。`category` 的 `public`、`private`、`order_chain` 值為可擴展結果模型，後兩類目前不會執行或出現在報告中。自檢不發起私有帳戶讀取或下單鏈路，因此不會把私有回應原文、交易所賬戶 ID、訂單定位資訊或簽名寫入報告或完成事件。完成事件只含執行 ID、結果及失敗統計。
