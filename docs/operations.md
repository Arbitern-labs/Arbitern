# 運維與排障

v0.1.95 繼續修復 Gate Futures 的普通未完成訂單分頁：`/futures/usdt/orders?status=open` 也必須使用 `limit=100`。生產賬戶只讀 GET 已驗證：普通訂單 1000 返回該錯誤，100 成功；條件單 100 也成功。升級後仍由操作者重試清理，全部成功才解除策略啓用限制。

v0.1.94 修復清理中的 Binance Stock `REST snapshot has no positive last price` 與 Gate Futures `valid limit 1-100`：前者改爲獨立規則查詢，後者修正條件單分頁上限。升級保留失敗結果和停用狀態；待版本更新後由操作者再次點擊“全部平倉並重置”，全產品成功後才清庫重啓並允許啓用策略。

## 開發版本更新後的全賬戶清理

交易所頁 → **全部平倉並重置** → 閱讀範圍後確認賣出。用戶確認這一操作後，程序先停止並 join 所有正常策略和補倉下單者，再依據交易所當前全量掛單撤單、依據權威倉位和餘額執行只減倉；不從本地歷史 pending、`ledger.unresolved` 或非法/過期 client ID 恢復訂單，也不因這些記錄擴展清理範圍或阻止重置。清理包含停用賬戶和產品，會撤銷當前普通掛單、賣出現貨非現金資產並平掉合約多空倉位；保留 USDT、USDC 等計價現金。賬戶憑據及策略配置保留，全部策略停用。全部賬戶產品成功後刪除交易賬本／輪次／目標／調整／日誌／價差歷史並重啓當前程序，不能撤銷；最小交易單位以下零頭會逐產品列出。

按鈕顯示每個賬戶產品的結果。當前產品提示不再默認聲稱正在發生網絡波動。永久查詢錯誤直接顯示實際原因；只有臨時查詢錯誤才退避，不能通過反覆點擊解決參數錯誤。臨時網絡錯誤、HTTP 限流／服務異常或 HTTP 成功信封內的業務拒絕會在當前查詢步驟自動等待並重試，依次退避 5、10、20、40、60、60 秒；無需立即再次點擊。**本次重置新提交的下單或撤單**若結果未知，繼續按本次原始 client ID 確認最多 5 分鐘，不換 ID 重複賣出；舊本地 pending 或歷史非法 ID 不查詢。重試耗盡的當前產品查詢失敗、條件單無法安全處理、模式不支持、資產凍結或缺少賣出交易對，都會阻止重置。已完成的平倉不回滾；修正交易所權限、賬戶憑據或提示的問題後點擊重試。執行期間禁止併發修改交易配置；失敗後允許修正賬戶配置，仍禁止重啓策略。進度保存在控制目錄的 `trading-reset.json`，服務中斷後不會自動繼續賣出；重試重新枚舉交易所當前掛單和權威倉位，只覈對本次操作產生的未知原單。

設置 → 導出與關於 → **初始化** 用於反覆測試首次部署流程：確認後停用下單者，把 `trading-reset.json` 標記爲 `factory` 並重啓；新進程啓動最早階段刪除控制數據目錄中除 `master.key`、`auth.key` 外的全部文件（賬戶與交易所連接、規則、通知、兩步驗證、訪問令牌、界面偏好、賬本、價差歷史和緩存），日誌打印「初始化：已清空控制數據目錄」。停機途中出錯退出或被殺掉時，容器拉起後同樣會清空。清空爲盡力刪除：運維以 root 留下、服務用戶無權刪除的條目（如 `backups/`）會以「初始化：無權限刪除，已跳過 …」記錄後跳過，不阻止其餘清理；回執最後刪除，失敗時下次啓動重試；瀏覽器端同時清空本地存儲並重載，進入首次部署的語言選擇。它**不撤單、不平倉**，交易所上的掛單和倉位保持原樣；需要先平倉時使用上面的「全部平倉並重置」。

卡片顯示零隻代表本卡分賬，不表示交易所賬戶已經歸零。舊版本沒有訂單歸屬的輪次可能持續等待；不要再等待頁面所謂的「已平倉 5 秒」，使用上述清理入口從當前設計重新開始。程序不會自動認領舊倉或猜測舊輪次成交。

合約在交易所通過未關聯本卡的訂單平倉後，卡片可能仍保留非零分賬。顯式人工清倉會檢查當前掛單並重新讀取 REST；確認該腿真實倉位爲零且殘留腿沒有未知原單後，持久清理本卡分賬並停用，原始成交與其他卡片保留。REST 失敗、真實倉位仍非零或原單未知時繼續保留狀態，卡片顯示對應幣對及實際執行阻塞原因；“賬戶可平倉位不足”不代表低於最小下單量。清倉按鈕顯示仍有倉位的腿，已同步的零倉位顯示 `0`，未知值顯示 `--`。

輪次分隔：平倉後“正在確認兩腿歸零滿5秒”表示內置價差循環正在等待後臺確認和上一輪持久化分隔，目標保持零。Settler 每 2 秒檢查，因此實際等待可能略長於 5 秒；許可釋放後仍需新行情 Tick 才能開倉。舊輪次的額外 10 秒權威歷史結算獨立進行；存儲失敗時保留等待，不將新成交累加進舊輪次。

歷史輪次校正（2026-09-14）：本機 3 條合併記錄已按成交真實時間、兩腿累計數量同時歸零的邊界拆分爲 10 輪；歸零後、下一次開倉前記賬的資金費留在前輪，並把前輪賬務結束時間覆蓋到該筆到賬時刻。維護先創建 SQLite 一致性備份，在副本預演並覈對總金額與事實守恆，再只更新 Episode 派生聚合及事實歸屬；不可變賬本、原始成交和控制配置未變。維護源碼和備份僅保存在本機私有 maintenance 目錄，未納入倉庫。

資金費率或週期在正常數值與 `--` 之間反覆切換時，先對照 `/api/v1/debug/stores` 是否已收到數值。2026-09-18 已移除行情展示與 TTL 的耦合：費率、溢價、參考價格及其他輔助字段保留最新收到值；卡片/詳情的 BBO 價差展示也不做過期清空。只有 BBO 交易有效性仍按 2 秒校驗。尚未收到或不適用字段仍顯示 `--`；倒計時已到結算時刻後不虛構下一輪。修復需要更新後端，WS/REST 採集節拍及策略配置不變。

價差歷史爲空但監控行情正常時，檢查是否出現 `spread-history sample batch is empty or invalid`。2026-09-13 實測交易所源時鐘領先本機約 17–24ms，舊歷史校驗誤把負 `timeliness` 當成無效數據而丟棄整批樣本；共享歷史模型已改爲獨立校驗兩個時間非負，原始時間和接收時間 TTL 保持不變。升級後從新的行情繼續積累，先前被丟棄的報價無法補回。

連接退出與斷流（2026-09-13）：WS 控制消息寫入最多 10 秒，停止可打斷認證、隊列背壓和賬戶事件投遞，Close 最多等待 1 秒。Bybit/Bitget/Gate/Hyperliquid/Aster/Kraken 私有流 45 秒沒有入站消息時返回 Supervisor 重連；Binance 私有流採用 600 秒，OKX 保留原 idle/pong 檢測。公共 Hyperliquid/Binance Stock 也使用 45 秒 idle；主動發送心跳不算收到消息。公共其餘管線沿用各自協議節拍。具體檢查與公網限制見[報告](./audits/2026-09-13-adapter-connections.md)。

賬戶風險擴展（2026-09-11，PWA 工作區）：沿用產品 Supervisor 的停止/重連/REST 校正，不另啓動風險服務。Hyperliquid 永續在原私有 WS 使用單個 `allDexsClearinghouseState` 訂閱，重連會恢復全 DEX 賬戶狀態並按精確受管 coin 過濾；classic REST 校正複用舊風險所需狀態，最多 8 路併發。數據斷流後按指標 TTL 失效，不將緩存刷新成新觀測。14:07 已重新編譯並重啓本機服務，風險接口結構已生效；未發佈到生產環境，未完成非零持倉風險指標逐項驗收。覆蓋與只讀驗收見[風險契約](./adapters/account-risk.md)。

## 當前狀態

倉庫支持單鏡像、單容器的 Docker Compose 部署，默認將控制檯綁定到宿主機 `127.0.0.1:8888`（容器內 8787）；源碼開發仍可使用本機 systemd 服務。Docker 方案、可選 TOTP 綁定和數據卷邊界見 [Docker 部署說明](./deployment.md)。應用自身不提供 TLS 或校驗 Cloudflare Access JWT，生產流量必須經啓用 Access Token 校驗的 Cloudflare Tunnel 轉發，不能直接公開 origin 端口。

`arb-engine` 可保存純監控和 arbitern Formula Strategy/Metric/Threshold/Hedging 資源：普通/FR/SR Hedging 由兩腿行情 Watch 驅動並取得精確組合鎖，按當前信號和卡片 pending/AB 狀態規劃；每腿獨立 prepare/place。333ms 掃描器僅查詢原單或執行顯式只減倉，不補普通批次殘量。獨立 Threshold Monitor 每 5 秒評估 `notify` 並通過 Lark、Bark、Telegram 投遞。Cloudflare Access 是控制面的默認身份邊界；同進程 HTTP 層的 TOTP 可以跳過，綁定後纔要求短期 Session 和 CSRF，這些狀態不進入交易 Engine。默認控制面綁定本機 loopback，Docker 僅在認證功能開啓時監聽容器端口；`arbitern_` 訪問令牌資源仍已裝配。添加賬戶時先通過 arbitern 八個邏輯 Venue 的 `create()` 等價 Adapter 發現交易所 UID、身份模式和產品集合，再按 arbitern 錢包拓撲逐錢包執行 5 秒權益探測；單錢包失敗只讓創建響應顯示 `null`，不會阻止保存。成功後憑據進入 schema v3 本地加密庫並註冊 `AccountRuntimeManager`；20 個產品級私有 REST 快照、私有流/輪詢、prepare/place/query/cancel/history 由保存後的運行時執行，單產品失敗保留賬戶並顯示具體狀態。所有 Venue 暫不接入幣本位。每筆 AccountMirror Fill 先進入全局實時 Fill Hub，Order/Fill/Funding 再寫本地 SQLite 並投影和終局對賬 Episode。資金劃轉仍不會啓動。

機會與進階機會在 Core 容器內由 Deno supervisor 運行。在「系統設定 → 插件」查看狀態與授權。工作臺只顯示 SQLite 註冊表中可用的面板，機會榜來源由套件的 `sourceUrl` 設定及網絡批准管理。見 [插件運行時](./plugin-runtime.md#內置套件操作)。

## 已發出訂單的恢復與人工排障（正常執行）

原單確認由獨立 333ms 掃描器推進。submit 前登記精確賬戶產品、client ID、原始方向、數量和卡片歸屬。請求已發出後的 Transport、Protocol、Rejected、Indeterminate 保留 pending；僅確認未受理的 InvalidOrder、Authentication、UnsupportedMarket 才撤銷 Intent；包括 Adapter 按官方協議確認的參數或認證拒絕，查詢報錯不能據此清除已有 pending。

原單發送年齡和重查間隔一般至少 4.8 秒，Gate CrossEx 爲 600ms；查詢始終使用原身份。Tick 超過 8 秒的 pending 重調使用原數量和新 ID，普通包含原調用在內最多 2 次、風險減倉最多 12 次；兩個 pending 或次數耗盡停止卡片。匹配終態或完整成交 ACK 可結束原單，Binance Spot WS 的零成交終態保留 pending，REST 同終態可結束。正成交 delta 等權威倉位覆蓋，倉位幀不能單獨清除未知訂單。

看到 stopTrade/原單確認提示時，按原 client ID 或 venue order ID 覈對交易所訂單和成交。停用或編輯卡片不會清除 stopTrade；一次風險恢復可清除停止狀態並將舊 pending 標爲 superseded，但舊身份仍可查詢和記賬。啓動從賬本恢復有歸屬的未決原單身份供確認，卡片 stop/AB/調用次數不持久化；跨重啓的真實狀態仍需交易所事實覈對。

顯式“全部平倉並重置”先停止並 join 所有下單者，再按交易所當前完整掛單、倉位和餘額清理；不恢復歷史本地 pending 或舊非法 ID。本次新提交結果未知仍確認本次原單，全部成功才清除歷史交易狀態，詳見[維護例外](./strategy-consumption.md#顯式開發清理2026-09-22)。

## 合約提示必須使用雙向持倉

當前支持雙向的合約產品統一在初始化階段檢查模式；不符合時，賬戶產品保持未就緒，在初始化錯誤中提示到交易所切換，不會註冊訂單端口。Bybit 對所有當前受管合約逐個檢查，Bitget Classic 檢查受管合約所屬類別；新增或刪除合約會重建並複查，初始化階段也會響應範圍變動。prepare/place 僅消費已驗證的模式緩存並保留拒絕未初始化調用的校驗。先在交易所完成雙向設置，再停用並重新啓用對應賬戶產品以清除舊模式緩存；本程序不會替用戶切換。已有非零單向倉位保持原始事實且不能繼續走這些產品的套利執行，應先按交易所允許的方式處理，不能通過改本地倉位數據解除。範圍、字段與單向產品例外見[執行契約](./order-execution.md#賬戶模式與方向)。

## 價差達標但未下單

先查看策略卡片/詳情的執行提示，再覈對運行日誌的 `hedging.tick.blocked`。`運行` 只代表策略啓用，不保證每個 Tick 都能下單；目標非零也不代表已經成交。

- `opening-balance-unavailable` / `opening-balance-below-minimum`：只針對採用現金檢查的現貨類產品，分別表示數據缺失與實際可用額不足。合約產品不按訂單全額檢查現金，而是按「名義金額 ÷ 槓桿」檢查緩存可用保證金：額度不夠整批時先縮到最小開倉塊，最小塊也不夠才顯示「可用保證金不足，未開倉」（`margin-insufficient`）並停用卡片，具體規則見[策略消費合同](./strategy-consumption.md)。
- `order-quantity-rounded-to-zero` 表示無法按產品步長得到可執行數量，`opening-amount-below-minimum` 表示未通過產品數量/金額規則，`opening-block-above-capacity` 表示空倉卡片的規模上限放不下一個最小開倉塊（日誌 outcome 同名，帶 minimum_quantity/minimum_notional/capacity_notional/position_limit），需調高規模上限。普通倉位限額和最低預覽均按逐腿口徑，FR/SR 按較大腿；可編輯參考金額塊不保證等於實際成交額，尾量和成本修正按策略規則處理，系統不自動抬高倉位限額。
- `account-not-ready`、過期 BBO、pending Intent、prepare/place 錯誤仍會阻止或延後提交；本地保證金估算之外的不足（手續費、掛單價與標記價差、其他卡片同時佔用）仍可能由交易所拒單，並按資金停用處理。不要通過放寬 TTL、僞造餘額或手動補單來驗證程序。

## 關鍵文件

- [程序入口](/apps/arb-engine/src/main.rs)：只調用 `Application::bootstrap()` 和 `run_until_shutdown()`。
- [應用初始化](/apps/arb-engine/src/application.rs)：一次性讀取並校驗配置、創建共享狀態、恢復賬戶及裝配各運行時。
- [動態配置](/apps/arb-engine/src/dynamic_config.rs)：每秒檢查 `markets.json`，以 last-known-good 語義更新配置 owner 與活動行情路由。
- [運行狀態](/apps/arb-engine/src/runtime_status.rs)：固定策略 Worker、預熱狀態、Adapter 狀態觀測、Ctrl-C/Unix SIGTERM 等運行期行爲。
- [賬戶啓動恢復](/apps/arb-engine/src/account_bootstrap.rs) / [Episode 運行時](/crates/engine/src/episode_runtime.rs) / [行情管線運行時](/apps/arb-engine/src/market_pipeline_runtime.rs)：賬戶持久能力恢復（舊遷移記錄才重發現）、Episode 後臺週期及按 owner 啓停的行情 Producer/Consumer 生命週期。
- [市場配置](/configs/markets.json) / [配置說明](/docs/configuration.md)：需要採集的 Venue、market_type、原生 instrument 與訂閱頻道。
- [固定監控配置](/configs/strategy.json)：`null` 表示關閉，也可配置一個 opportunity ID 與兩條已註冊 BBO 市場腿。
- [OKX Swap 行情生命週期](/crates/adapters/okx/src/market_data/swap/market_data.rs)
- [Binance Spot 行情生命週期](/crates/adapters/binance/src/market_data/spot/market_data.rs) / [Cross Margin 行情生命週期](/crates/adapters/binance/src/market_data/cross_margin/market_data.rs) / [USDⓈ-M 行情生命週期](/crates/adapters/binance/src/market_data/usdm_futures/market_data.rs)
- [Adapter 狀態定義](/crates/ports/src/market_data.rs)
- [項目狀態與已知問題](/docs/project-status.md)
- [控制 API](/docs/control-api.md) / [安全邊界](/docs/security.md)

## 啓動與停止

2026-09-15 本機啓動覈對：當前 `arbitern-engine.service` 的工作目錄已是 `.`，執行該目錄的 `target/debug/arb-engine`，靜態頁面來自 `web/control-ui/dist`。本輪使用 `cargo build -p arb-engine --jobs 1` 後重啓該用戶服務，頁面與健康接口正常；下方 PWA 工作區路徑爲舊階段記錄。

2026-09-11 本機 PWA 工作區覈對：實際編譯目錄是 獨立 worktree `arbitern-pwa-tabs`；先執行 `cargo build -p arb-engine --jobs 1`，成功後執行 `systemctl --user restart arbitern-engine.service arbitern-pwa-tabs.service`。只運行 `start` 不會替換已經運行的舊後端。已構建 PWA 與 API/WS 同源入口爲 `http://127.0.0.1:8787/#trading`；工作區 Vite 另用 `127.0.0.1:5180`。遠程瀏覽器的隨機本地端口是轉發入口，不是服務器監聽端口；服務 HTTP/WS 正常但瀏覽器打不開時，應單獨覈對轉發鏈路，不能據此認定進程崩潰。

開發前端更換圖表等依賴後，應重啓對應 Vite 進程以重新預構建依賴；不要只驗證 `npm run build`。若點擊詳情後黑屏，瀏覽器報告動態導入失敗、依賴腳本返回 504，而 Vite 日誌仍引用已移除包的文件，先重啓前端並刷新頁面；無需重啓交易引擎或清理賬戶/歷史數據庫。

```bash
cargo run -p arb-engine
cargo run -p arb-engine -- configs/markets.json configs/strategy.json
```

不傳路徑時默認讀取 `configs/markets.json` 和 `configs/strategy.json`。檢入的默認值分別是空市場列表和 `null`，因此新運行目錄中實時行情管線爲 0，也不創建固定 PairStrategyWorker。標準輸出會按 1–5 階段顯示配置、共享狀態、行情、Engine 和控制面的啓動結果；控制端口成功監聽後會打印可直接在瀏覽器打開的 `PWA 地址（瀏覽器打開）：http://127.0.0.1:8787`。沒有行情 owner 時還會明確打印“當前沒有行情訂閱，實時行情管線爲 0；系統正在等待配置”。

`SubscriptionRegistry` 只爲存在 owner 的路由啓動行情；22 個 `PipelineSpec` 只是能力清單。9 個物理幣對目錄 Adapter 屬於獨立發現平面，並拆成 19 個子市場刷新任務。啓動先從 SQLite 恢復上次成功目錄，後臺再首刷並每 5 分鐘更新，以支持控制檯立即搜索；這些任務不創建實時 Tick 訂閱。靜態 `markets.json`、界面監控/PairDefinition 、全部已保存 Hedging（含停用）和 Core WebSocket 行情租約是公共行情 owner；保存賬戶或 Episode 不會啓動公共行情。本地已有監控或已保存 Hedging 時，`markets: []` 不等於整個系統沒有 owner。保存監控即使暫時不在目錄緩存中，也按持久化 identity 恢復訂閱並等待實時行情，不會令控制服務啓動失敗。後臺每 1 秒完整替換 watched scope，Core WebSocket 按租約增減其品種。移除最後一個 owner 時退訂並停止空閒管線。Core WebSocket 續租週期與關閉條件見[行情 WebSocket 契約](./core-api-v1.md#行情-websocket)。

源碼運行默認限制爲 loopback；Docker 使用 `ARBITERN_AUTH_REQUIRED=true` 時可將 `ARBITERN_CONTROL_HOST` 設爲 `0.0.0.0`。PWA 的可跳過綁定建議和後續登錄頁面都只處理 TOTP，不再顯示或保存本地用戶名、密碼和初始化 Token。舊 schema v1 啓動時原子升級到 v2：若已綁定 TOTP 則保留加密 Secret，所有舊會話作廢；未綁定時繼續僅使用 Cloudflare Access。

首次運行會在運行用戶數據目錄生成本地賬戶主密鑰、加密賬戶文件、`ledger.sqlite3` 和獨立的 `spread-history.sqlite3`。主 SQLite 包含不可變賬戶事實、幣對目錄緩存、監控定義/tombstone、arbitern 資源、Hedging 控制配置、成交後風險減倉檢查點、插件安裝、授權與敏感設定，以及操作者訪問令牌摘要；逐 Tick Formula 動態目標只存在內存。價差歷史庫只保存明確監控與 active Hedging 的 owner 映射、真實 1 分鐘雙方向聚合、每桶收盤 BBO 和完整 BBO 關鍵點；升級前的 5 分鐘桶僅供 5 分鐘及以上查詢。生產部署應顯式注入獨立保存的 `ARBITERN_CONTROL_MASTER_KEY`，並把兩個 SQLite 及各自 WAL/SHM 與備份作爲敏感數據保護。在“簽發令牌”中生成的明文 token 只顯示一次。通知插件的投遞記錄保存在其獨立 SQLite。面板測試向所選且獲批的目的地發送訊息。見[通知設定](plugin-runtime.md#通知設定)。

如果配置了固定監控，兩腿首次都有有效 BBO 後，控制檯只打印一次“固定策略首次評估完成”。高頻後續評估保留在進程內最新狀態中，不逐 Tick 打印，避免標準輸出進入行情熱路徑。

存在 active 行情市場時，啓動日誌顯示“共享 Store 正在預熱”。每個 active 市場至少收到一個實時 Tick，且 MarketStore 收到對應 Instrument 元數據後，才顯示“預熱完成，交易驅動層可以開始消費”。沒有 active 市場時顯示“系統正在等待配置”，此狀態不是預熱卡住。預熱或等待期間均可用 `Ctrl-C` 或 Unix `SIGTERM` 進入同一優雅停止流程。

如需 Cross Margin 利率，在啓動進程前同時注入：

```bash
export BINANCE_MARGIN_API_KEY='<read-only-margin-key>'
export BINANCE_MARGIN_SECRET_KEY='<secret-from-secret-store>'
cargo run -p arb-engine
```

不要把真實值寫入 shell history、倉庫文件或故障記錄。未設置時公開行情繼續運行，並出現一次 `next-hourly-interest-rate` 憑據缺失 ProtocolError。

運行期修改 `markets.json` 後，動態配置任務會在約 1 秒內讀取、完整校驗並原子替換 configured owner；空市場列表同樣是有效候選。無效 JSON、未知路由，或在已配置固定監控時刪除其 BBO 腿，都會被拒絕，進程繼續使用上一份 last-known-good 配置。PWA 選擇 PairCatalog 新幣對時，SubscriptionRegistry 會同步擴容兩個 Store、MarketChangeHub 和對應 Pipeline desired 集合；運行期 owner 集合每秒全量協調並執行自動退訂。`strategy.json` 仍只在啓動時讀取，修改可選固定監控需要重啓。正常停止使用 `Ctrl-C` 或 Unix `SIGTERM`；程序會取消共享令牌，先等待動態配置、19 個目錄子市場任務、watched scope 與控制 API 行情租約退出，再停止活動行情管線並等待 Producer/Consumer 排空，最後等待策略、賬戶與 Episode 等後臺任務。

不要用強制終止作爲常規停止方式，因爲它會跳過 WebSocket Close、Stopped 狀態和 task join。本機日常啓停使用對應的 systemd 用戶服務。2026-09-11 實際配置爲 `arbitern-engine.service: Restart=no`、主工作區 `arbitern-pwa.service: Restart=always`、PWA 分支 `arbitern-pwa-tabs.service: Restart=on-failure`；應以 `systemctl --user show` 爲準，不能假定所有服務都會自動重啓。跨主機長期運行仍需另行定義部署平臺、健康標準和回滾流程。

## 輸出與可觀測性

當前運行狀態同時通過標準輸出和本地控制 API 提供：

- 標準輸出：中文啓動階段、等待配置/預熱、首次策略評估和停止摘要；AdapterStatus 以中文 message 寫入 tracing `debug`，實時 MarketFrame 不逐幀序列化爲 JSON。交易所原生錯誤碼、endpoint 名和第三方庫錯誤文本保留原值，方便精確排障。
- 幣對目錄刷新默認靜默：啓動、成功、單次或兩次連續失敗、Hyperliquid 目錄統計以及 watched scope 協調都不寫 INFO 日誌。同一交易所子市場連續失敗三次時只寫一條 WARN，包含 `venue_id`、`scope_id`、完整公開端點、連續失敗次數、原因分類、原始錯誤和下次重試時間；後續同一失敗序列不重複刷屏，一次成功會重置計數。啓動時已從 SQLite 恢復上次成功緩存；成功響應只 upsert 本次返回條目，響應中缺少的舊條目不做任何處理，絕不據此停用市場或停止交易。請求失敗仍按 1/2/4/8/16/30 秒指數退避，成功後恢復 5 分鐘刷新週期。19 個範圍按 750ms 錯峯啓動且全局最多同時抓取 2 個；標準 GET 目錄先刷且請求超時爲 60 秒，Binance 大響應範圍後置並允許 180 秒。Gate 標準與 Binance 目錄固定使用 HTTP/1.1；Hyperliquid Info 使用共享 15 秒邊界。交易是否可繼續仍由實時行情是否存在且新鮮決定。
- 新版本不會再出現 `全市場慢檔輪詢失敗`，也不會由保存賬戶觸發 Binance `all bookTicker`、`all ticker24hr` 或 Equity 全市場掃取。若仍看到這些日誌，說明運行的還是舊二進制；重啓新構建後，行情 WARN 只針對明確訂閱的 instrument。幣對目錄仍會獨立訪問 `exchangeInfo`，但只有同一子市場連續失敗三次才輸出一次 WARN。
- 懷疑幣對漏採時不要只比較頁面首屏數量，運行 `scripts/audit-pair-catalog.py`。它併發不超過 2 個公開範圍，以只讀方式打開當前 `ledger.sqlite3`，輸出每個產品範圍的官方支持數、SQLite 數、缺失數和舊緩存數；退出碼 0 表示所有官方支持 instrument 均已落庫，1 表示存在明確差集，2 表示至少一個官方目錄不可用。也可用 `--venue binance --venue bitget` 縮小範圍。Gate Stock 的 `pre_market/after_market` 是交易時段而非下線狀態；Binance `TRADIFI_PERPETUAL` 屬於 USDⓈ-M 永續目錄。
- 標準錯誤：按 Adapter 標識的慢消費者跳過數量，以及日誌落庫/清理自身失敗的兜底錯誤。
- PWA“設置 → 運行日誌”：讀取 SQLite 中統一六字段信封，支持 Fatal/Error/Warn/Info/Debug/Trace、精確 `event`、精確 `trace` 篩選和 `(timestamp,id)` 遊標加載更早記錄。信封固定爲 `timestamp/level/event/trace/message/data`，細節見[交易 Trace 日誌](./trading-trace-logs.md)。tracing 默認啓用 INFO 以上，可由 `RUST_LOG` 顯式調整；持久入口是容量 4096 的有界批次隊列，後臺累計滿 200 條立即批寫、否則最多等待 5 秒，每小時清理並只保留最近 3 天。正常雙腿和補倉在執行 Future 全部返回後才組裝內存記錄，並各用一次 `try_send` 提交整批；不等待隊列或 SQLite。消費者跟不上時整批丟棄，數量同時寫入標準錯誤和持久 `log.dropped` 記錄；SQLite 寫入失敗的條數在下次寫入成功時補記爲 `log.persist_failed`。正常退出會排空已入隊記錄。
- 品種停止交易：`instrument.halted`（WARN）/`instrument.resumed` 由每分鐘的狀態巡檢在狀態變化時各記一條，並發布逐品種的 Core v1 事件。通知插件向獲批且已配置的渠道投遞，進程重啓後對仍停止交易的品種會再提醒一次。Adapter 側“合約已停止交易，暫停該品種的行情輪詢”說明該品種的逐品種行情請求已停止。處理方式是清倉後從自選移除該組合。
- 策略狀態和逐 Tick 診斷：`hedging.status.persisted` 顯示狀態寫入的來源、會話用戶、寫入前/請求/最終狀態；`hedging.runtime.synced` 顯示是否創建 Worker；`hedging.runtime.sync_failed` 顯示失敗階段。`hedging.tick.waiting`/`blocked`/`execution_skipped` 只在結果分類變化時記錄，並且只在本輪組合鎖釋放後寫入；預熱、FR 20ms 限算、盤口新鮮度、下單限頻與組合鎖忙這類逐 Tick 瞬時閘門不記錄，也不參與分類變化判斷；其中組合鎖忙與盤口新鮮度連續阻塞滿 30 秒會記 `hedging.tick.persistent_gate`。
- arbitern 實時事件：`/api/v1/exchange/fills` 輸出每筆私有實時 Fill，`/api/v1/exchange/alerts` 輸出 strategist/executor 的 strategy、book、prepare、place 階段錯誤；Alert 對同一 `(leg,stage)` 執行 5 秒冷卻。這兩個 WebSocket 是進程內實時流，不是歷史回放。
- 狀態枚舉包括 Connecting、Connected、Subscribed、Unsubscribed、Reconnecting、ProtocolError 和 Stopped。對共享公共輪詢管線，收到 desired 命令不會立即產生 Connected/Subscribed：前者要求至少一次 catalog、行情 REST 或 WS 握手真實成功，後者要求該 instrument 的第一幀有效行情已進入隊列。

標準輸出不能視爲穩定日誌或行情下游接口。控制 API 是降採樣投影，不是原始 Tick 流；持久運行日誌用於操作者診斷，不是行情/賬本事件源。交易執行已有進程內 `trace` 關聯，當前仍沒有指標或外部日誌採集。

## 常見排障流程

### Bybit 合約提示單向持倉或未完成模式初始化

賬戶產品同步就緒不代表每個合約都可交易。Bybit 在初始化時逐合約讀取模式：雙向合約可繼續執行，單向合約在卡片顯示具體原因，只阻止涉及該合約的組合；其賬戶倉位、訂單和成交仍正常同步。到交易所切換該合約爲雙向後，停用再啓用對應賬戶合約產品以重新覈實；程序不會自動切換模式，也不在交易熱路徑探測。若整個產品仍處於 starting，查看產品初始化錯誤，認證、網絡或響應字段錯誤仍屬於產品級失敗。

刪除最後一個策略（含停用策略）、監控或靜態訂閱 owner 後纔會清除該合約的 MarketStore 元數據並重建範圍；只停用策略不會退訂。

### 策略點擊運行後又顯示停用，或價差達標卻沒有下單

1. 先按 Hedging ID 查 `hedging.status.persisted`：若出現 `requested_status=disabled`，說明控制 API 確實收到了停用寫入；對照 `actor`、`source` 和時間定位發起頁面或會話。若最終爲 `running` 但緊接 `hedging.runtime.sync_failed`，按 `stage` 修復訂閱或策略準備。
2. 有 `hedging.runtime.synced outcome=worker-started` 後再看最新 `hedging.tick.*`。`entry-threshold-not-met` 中的 `open_spread_bps` 是真實開倉方向 `A.ask/B.bid`，不是圖表上反方向的價差；`target-quantity-rounded-to-zero` 和 `order-quantity-rounded-to-zero` 表示金額經共同 lot step 量化後無可下數量。
3. `pending-intent`、`pair-not-converged`、`stale-bbo`、`missing-account-state`、`execution-port-unavailable` 分別對應等待訂單事實、獨立補倉、新鮮 BBO、權威賬戶快照和產品執行端口。這些運維日誌只是解釋門禁，訂單/成交仍以不可變賬本爲準。

### 無法編譯或啓動

```bash
rustc --version
cargo check --workspace
cargo test --workspace
```

確認工具鏈支持 Rust 2024 edition，並根據 Cargo 的第一處錯誤定位成員；工具鏈邊界見 [開發指南](/docs/development.md)。

### 賬戶一直顯示“等待行情元數據”或“賬戶同步失敗”

1. `waiting_for_market_metadata` 表示該賬戶產品在 MarketStore 中沒有任何 active Instrument；其他 Venue 或產品缺元數據不會阻塞已經具備自身 catalog scope 的賬戶產品。一個邏輯賬戶只要至少一個啓用產品進入 `running` 就顯示綠色，並明確標註運行產品數；沒有運行產品且任一產品啓動失敗時顯示紅色。沒有配置 active instrument 的產品仍會等待，不讓賬戶 Adapter 猜 symbol 或合約 multiplier。
2. `starting` 表示正在構建賬戶/執行 Adapter 或取得初始 REST 快照；任一階段失敗都會按約 1、2、4、8、16、30 秒退避重試，修復臨時網絡問題後無需重啓進程。確定性的憑據、IP 或權限拒絕會保留在脫敏狀態消息中，直到交易所接口恢復成功。
3. `running` 表示初始快照完成且 Supervisor 正在維護 REST/私有流或產品輪詢；私有流斷線會在同一運行時內按 1、2、4、8、16、30 秒退避重連。Binance/Gate Stock 沒有對應私有 WS：餘額/倉位按 30 秒 REST 對賬，啓動只 seed 已完成訂單，隨後每 3 秒輪詢終態成交併按最多 2000 個訂單 ID 去重。
4. API 與 PWA 只顯示脫敏階段和計數，不返回交易所原始錯誤。診斷日誌也不得包含 key、secret、signature、token 或完整私有載荷。

### 已保存賬戶提示驗證失敗

1. 綁定時對 Venue 級賬戶身份/產品能力發現設置 15 秒總超時；驗證失敗也加密保存爲“已保存 · 驗證失敗”，不會啓動同步或執行。可在賬戶詳情查看脫敏原因、重試驗證或刪除後重新填寫憑據。發現階段並對瞬時網絡錯誤執行最多三次請求（250/750 毫秒間隔）；交易所明確返回的 Key、簽名、IP 或權限拒絕不會重試。產品初始快照在保存後由 Supervisor 執行，失敗會記錄狀態並按 1–30 秒退避。
2. 若交易所域名解析到 `198.18.0.0/15`（例如 `198.19.x.x`），說明當前網絡使用 Fake-IP/透明代理。單次 `curl` 成功只能證明該次鏈路可用；若多個交易所同時出現連接重置、響應體截斷或解碼失敗，應優先排查網關代理，而不是把它判斷成多套 API Key 同時失效。
3. 最終錯誤會區分連接超時、代理/上游重置、響應體被截斷、DNS/Fake-IP 和 TLS 握手；此時尚未進入 API Key、IP 白名單或產品權限判斷。持續失敗時應在網關爲交易所 API/WS 域名配置穩定代理或 Fake-IP 排除，再在賬戶詳情重試驗證。
4. 日誌中的重試記錄只包含 Venue、階段、次數和脫敏原因，不記錄請求 URL、簽名或交易所私有響應。
5. 已保存賬戶的權限、模式或可用產品發生變化時，在賬戶詳情點擊“重新拉取賬戶信息”。失敗不會清空上次成功發現結果或停止仍健康的運行時；成功後再從“啓用市場”中確認是否啓用新產品。
6. 創建響應裏的某個錢包 `equity:null` 表示該錢包獨立 5 秒探測失敗，不表示身份發現或保存失敗；賬戶詳情的嚴格權益查詢只有在賬戶已保存、未停用、運行時 Ready 且所有錢包均成功時才返回完整結果。

### OKX Spot 初始快照沒有覆蓋範圍

若賬戶產品提示 `invalid account request: snapshot must declare position or balance coverage`，且沒有配置受管幣對，這是舊版本從空幣對列表推導產品範圍的缺陷，不能據此判斷密鑰無效。2026-10-12 修復讓 OKX Spot/Cross Margin 與 Kraken Spot 使用產品上下文聲明餘額覆蓋；更新運行程序後再檢查快照 revision 和運行階段。衍生品仍按原規則等待其產品元數據。

若賬戶日誌每 30 秒出現 `account private stream ended; reconnecting` 且錯誤爲 `<交易所> private stream request does not match product adapter`，通常是該產品還沒有任何受管幣對。2026-11-09 起 Gate、Kraken 與 Bitget 合約私有流和 Bybit、Hyperliquid 一致，接受空品種列表（訂閱本就是全賬戶頻道，只同步餘額，不認識的品種跳過），不再循環重連。

### 長時間停留在 Connecting/Reconnecting

OKX Spot/Cross Margin、Bybit/Bitget/Gate/Kraken Futures/Spot 的公共 BBO 只由 WS 提供，REST 只更新輔助行情。`public BBO WS <endpoint>` 錯誤屬於該產品 WS 支線：握手/單次寫入最多 10 秒、心跳每 10 秒、45 秒未收到任何消息後重連，失敗沿用 1–30 秒帶抖動退避。Gate Futures 訂閱前需要公開合約 multiplier；Kraken Spot 需要公開 AssetPairs 名稱映射，相關 REST 失敗也會阻止這條 WS 支線訂閱。這裏不需要 API Key。其他產品及同產品既有 REST 輔助任務不隨 WS 重試停止。

僅看到 Connected/Subscribed 或 Store 增長不能證明 WS 成功，因爲 REST 也能報告這些狀態；用[僅 WS 支線煙測](./testing.md#公共-bbo-ws-驗證)單獨驗收。退訂後遲到幀會按最新 desired 身份過濾；取消令牌覆蓋握手、元數據請求、發送、背壓和退避，父運行時繼續負責 join 與隊列排空。

1. 檢查本機 DNS、系統時間、TLS 根證書和到外部 WebSocket 的網絡策略。
2. 查看 Reconnecting 的 reason，區分連接超時、遠端關閉、心跳/空閒超時和協議錯誤。
3. 根據 AdapterStatus 的 Venue/MarketType 判斷具體活動管線；每條活動 Adapter 都是獨立 task，單方重連或輪詢錯誤不應阻塞其他來源。
4. 如懷疑服務商協議或可達性變化，覈對 [外部集成](/docs/integrations.md) 與服務商當前官方文檔。

### 已連接但沒有行情

1. 確認出現對應 Venue 的 Subscribed 狀態。
2. 檢查 [市場配置](/configs/markets.json) 中對應市場的 venue、market_type、instrument 和 channels。
3. 查看是否有 ProtocolError、遠端訂閱錯誤或持續重連。
4. 配置頻道方面，Binance Spot、Cross Margin、USDⓈ-M 當前只接受 BestBidAsk；OKX 接受 BestBidAsk 和 Trades。所有 REST 補充行情都從各自 Adapter 的內部 subscription watch 自動派生；bid/ask 價量四值只來自 WS，REST 不再預熱或補刷盤口。`coinm_futures` 與 OKX inverse Swap 會在啓動前拒絕。
5. 若只有某個 symbol 持續報錯，檢查官方 catalog 中是否不存在、停牌或退市；共享輪詢器會繼續發佈同 Adapter 內其他有效 symbol，不需要移除整個市場管線。

### Spot 或 Cross Margin REST 行情缺失

1. `tickerPrice` / `ticker24hr` 失敗時檢查 `api.binance.com` 的 DNS、TLS、區域可達性與 418/429；這兩個端點是 30 秒慢字段；BBO 使用 WS `bookTicker`。現貨 `exchangeInfo`、行情和下單統一使用該官方 API 主機。
2. Cross Margin 只有利率 Tick 缺失時，檢查兩個 Margin 環境變量是否同時存在、本機時間是否同步，以及 API key 是否允許讀取 Margin 數據。
3. 錯誤日誌不應出現 key、secret、signature 或響應正文；若出現應先停用並輪換憑據。
4. 利率存在不表示資產實際可借；當前沒有 `maxBorrowable` Tick，策略不能據此放大頭寸。

### Futures REST 輔助字段缺失

1. 按 endpoint 名稱查看 `ProtocolError`，區分 HTTP 狀態、超時和 JSON/數字解析錯誤。
2. HTTP 418/429 通常表示當前出口 IP 受到 Binance 限頻或封禁；保留自動退避，不要立即循環重試。
3. `fundingInfo` 缺少某個符號不是錯誤；該端點只返回資費規則被調整的符號。
4. REST 失敗不應讓同市場 WebSocket 斷線。BBO 僅由 WS 更新；REST 輔助成功不能續期盤口，應分別檢查 WS 重連狀態和 REST ProtocolError。
5. REST 請求失敗後會按約 1、2、4、8、16、30 秒（帶隨機抖動）重試，不會繼續固定頻率施壓；請求成功後恢復原字段檔位。持續約 30 秒重試屬於封頂狀態，應排查限頻、區域限制、憑據和協議字段。

### 運行中的策略顯示行情過期或暫無

1. Engine 的交易門禁仍要求兩腿完整 BBO 均在固定 2 秒 TTL 內。啓動等待 WS 首幀；清淡市場或斷流沒有 WS 更新時，不再使用 REST 延長盤口有效期。
2. 先按腿檢查是否同時存在 BidPrice/BidSize/AskPrice/AskSize；只收到價格而缺數量不能交易。Gate Stock 僅在同一幀價格有效且 metadata 提供正 `max_order_volume` 時由 Adapter 補齊兩側 size；其他產品依賴公共 WS 的完整四值。REST ticker 中即使含四值也不寫入盤口。
3. Gate Stock 是用戶批准的已知能力例外：公共 WS 同幀只提供買賣價；只有現有 `/stock/symbols/detail` instrument metadata 已緩存正 `max_order_volume`，且同一幀價格有效、freshness 與 plausibility 通過時，Adapter 才將 bid/ask size 都設爲該值並建立/保留訂閱。metadata 缺失、失效、無效或非正時撤銷/不建立訂閱並 fail closed，不能交易。該 size 只是下單容量假設，不代表實際盤口流動性；不可用的真實流動性仍可能導致部分成交，按正常 pending/repair 確認和修復。不要把此 size 當作可成交深度或填入其他虛假數量繞過檢查。
4. 若支持的路由超過 TTL，檢查該 instrument 的 WS 訂閱確認、消息間隔、重連狀態和隊列背壓。Gate Futures multiplier、Kraken Spot AssetPairs 等訂閱前置元數據仍需 REST 成功。不要通過恢復 REST 盤口覆蓋、延長 TTL 或僞造接收時間掩蓋斷流。
5. REST `received_at` 應對應響應 body 讀完的時間，不是 HTTP 發起時間。底欄“交易所延遲”是獨立 HTTP 探測耗時，不等於某個幣種的 BBO 年齡；定位時應讀取該腿 TickStore 的四個 BBO 字段與時間，不僅看底欄。

升級前保存的幣本位賬戶市場會在賬戶庫打開時清理：混合賬戶保留其他產品，只有幣本位的邏輯賬戶會移除。包含幣本位腿的舊監控和 Hedging 會刪除，不會重啓；不可變歷史賬本保持原樣。

### 行情重複

排查重複行情時，應在診斷消費者中記錄 PairId、TickType、source sequence 和納秒 `time_ns`；生產實時消費者默認不打印每幀。不要直接在下游永久去重來掩蓋上游缺陷。

### 實時行情隊列持續背壓

實時 `MarketFrame` 隊列不會因爲慢消費者覆蓋舊幀；容量 8192 用盡後，WS/REST 生產者會等待 Consumer 釋放容量。當前還沒有隊列深度和等待時長指標，因此症狀可能表現爲行情接收/REST 輪詢變慢。排查 TickStore 寫鎖和固定 PairStrategyWorker 的讀取負載，建立吞吐基準與指標後再調整容量。該隊列不是持久日誌，進程崩潰或斷線期間沒有可靠回放。

ReferenceData 由 REST Producer 通過 `MarketStoreWriter` 直接異步寫入共享 MarketStore，不存在 broadcast `Lagged`。若低頻輪詢變慢，應檢查 REST 端點耗時、錯誤日誌和 MarketStore 寫鎖競爭。

### arb-engine 內存或日誌庫異常增長

1. 先檢查 `RUST_LOG` 是否顯式開啓 `debug`/`trace`，以及 systemd/journal 在短時間內是否出現大量依賴庫事件；正常默認只採集 INFO 以上。
2. 持久日誌隊列固定最多 4096 條，批緩存最多 200 條；標準錯誤出現“操作日誌隊列已滿”表示日誌生產速度超過 SQLite 寫入速度，事件會被丟棄以保護內存；運行日誌中可按 `log.dropped` / `log.persist_failed` 精確篩選丟失記錄。
3. `ledger.sqlite3` 中的歷史日誌不會在啓動時載入內存，但會佔用磁盤；運行時每小時刪除 3 天前的日誌。該清理只作用於日誌表，不刪除訂單、成交、Funding 或 Episode 事實。刪除或壓縮現有賬本屬於數據處置，必須先備份並確認保留要求。
4. `spread-history.sqlite3` 同樣每小時刪除超過 30 天的桶/關鍵點；設置 → 價差歷史中的清理按鈕會顯式刪除全部價差歷史並執行空間回收，但不會刪除監控、Hedging 或主賬本。正常寫入範圍只包含保存的監控與 `running/reduce-only` Hedging，不應隨全市場目錄規模增長。只有這些 owner 的腿會建立按需逐幀緩衝；若日誌出現“價差歷史逐幀通道滯後”，本次會回退到最新原子 BBO，但被跳過的瞬時幀不能恢復，應檢查磁盤寫入延遲和監控組合數。
5. 本機 cargo-watch 服務使用 `CARGO_BUILD_JOBS=1`、`MemoryHigh=1536M`、`MemoryMax=2G`、`MemorySwapMax=512M`。`MemoryHigh` 是編譯期間的軟限流閾值，不是運行時堆目標；若鏈接器長期停滯並伴隨 `memory.events high` 快速增長，先確認是 cgroup 內存壓力而非重複啓動引擎。
6. watched scope 採用全量替換，刪除監控/Hedging 後不會繼續無界積累 fast BBO subscriptions。若內存仍持續增長，先比較 1 秒 scope 中的實際 owner 數、當前活動 pipeline desired 數量和是否存在多個 engine 進程，不要把正常目錄規模誤判爲泄漏。

## 重要約定

- 運行變更必須保留優雅退出和重連期間的命令響應。
- 不在日誌中輸出未來的 API key、簽名、私有請求/響應或賬戶信息。
- 變更超時、重連、隊列或日誌格式時同步 [集成文檔](/docs/integrations.md) 和測試。
- 故障記錄寫症狀、時間範圍、Venue、狀態變化、影響和修復，不復制私有 URL 或敏感載荷。

## 已知問題

- 沒有部署、發佈、回滾和賬本備份機制；本地加密賬戶文件與 SQLite 已是需要保護的持久數據。
- 有公開 `/api/v1/health`，但沒有部署級就緒探針、指標、告警或自動重啓策略。
- 狀態通道仍可能丟消息；實時行情通道使用背壓，ReferenceData 直接等待 Store 寫入，但尚無隊列深度、等待時長、Store 鎖競爭或高水位指標。
- 本地日誌已有結構化級別、持久化、篩選和保留期，但尚無 correlation id、外部採集、容量指標或 SLO。
- 市場配置已經按 1 秒 last-known-good 語義熱重載；網絡端點、超時和隊列容量仍是源碼常量。

## 後續待辦

- 確定運行平臺後補充構建產物、啓動用戶、資源限制、健康檢查、發佈與回滾步驟。
- 在現有已分離的操作日誌之上增加 correlation id、外部採集，以及連接、重連、延遲、解析錯誤、重複與 lag 指標。
- 明確進程崩潰重啓策略、停機窗口和外部服務異常時的降級行爲。
- 建立版本化發佈和可驗證回滾；在此之前不要編造容器或服務命令。

## 待確認事項

- 目標環境、負責人、發佈審批、回滾時限和可接受停機時間。
- 日誌/指標平臺、保留週期、隱私要求和告警接收人。
- 是否需要多實例；若需要，要先明確重複消費、訂閱連接數和下游去重語義。
- 是否需要歷史行情留存或恢復；當前內存 Store 在進程退出後全部丟失。

### 資金費重複投影校正

先用交易所權威接口覈對同筆結算的兩路身份（例如 Bybit transaction-log `tradeId` 與 execution `execId`），不能只憑金額和時間相近認定重複。先修復 Adapter 身份並通過迴歸，再用 SQLite backup 備份，在副本驗證精確 ID 校正與重複執行無變化；本機服務停止後，以單事務移除已確認多計的 `episode_fundings` 投影並按剩餘 `amount_quote` 重算對應腿的 funding。保留 `ledger_events`、成交和策略配置，啓動新版本後經 Episode API 複覈。原始賬本仍保留歷史錯誤身份，不應直接把其重複原始記錄求和當利潤。

### 利潤停留在終局對賬中：成交角色缺失

2026-09-24 線上 OKX 現貨 LSK 的 13 個輪次因 `episode.settlement.blocked` / `immutable ledger conflict` 無法結算：實時成交含 Taker，歷史成交角色爲 Unknown。共享賬本去重將 Unknown 視爲缺失元數據，允許與已知角色匹配；兩個已知且相反的角色、成交數量、價格和手續費衝突仍報錯。保留舊賬本，不清庫、不改盈利狀態；發佈後由原有終局對賬器重試歷史並完成結算。

靜態同類檢查覆蓋 OKX、Binance、Bybit、Bitget、Gate、Hyperliquid、Aster、Kraken 的 REST/WS 成交角色映射；OKX、Hyperliquid、Binance Stock 及部分 Kraken/Gate 路徑會返回 Unknown，共享修復覆蓋這些缺失元數據路徑。該檢查不是各交易所實網驗收。迴歸入口：`cargo test -p adapter-sqlite fill_history_without_liquidity`。

本次發佈驗收：v0.3.0.6 上線後 13 個積壓輪次由現有重試自動完成，Settling 清零。啓動初期執行註冊表尚未就緒時出現的 history unavailable 隨賬戶就緒與下一次重試消失；無需人工改庫。

### 歷史資金費分攤修訂

歸屬尚未恢復完整時保存的分攤，後續可能保留不應存在的 unallocated。新版按原始賬單時點重新覈對已持久化 Intent、Fill 和賬戶數量，通過追加 FundingAllocationFact revision 校正，EpisodeFunding 更新爲同一身份的最新份額。禁止手改原始賬單或把修訂當新增到賬。發佈覈驗應比較目標原生賬單仍爲一條、舊與新分攤均保留、最新 shares + unallocated 等於原賬單，且原輪次資金費與淨收益修正；重複輪詢和重啓後 revision 數及淨收益須保持不變。配置和倉位無需重置。

## 交易所自檢

在「設定 → 交易所自檢」調整每日 UTC 時間與啟用狀態，或選「立即執行」。預設每日 04:00 UTC，手動執行不受定時開關影響。設定與最近 30 次完成的報告會跨重啟保留。服務只安排啟動後的時段，停機錯過的時段不補跑。若手動自檢跨過預定時間，定時自檢會在前一輪完成後執行。

目前報告只呈現 `category=public` 的公開唯讀結果。沒有賬戶或訂閱的新安裝也會檢查每個公開目錄產品。各產品檢查既有訂閱和最多三個額外品種，優先取 24 小時成交額至少 1,000 計價單位者，按成交額及持倉金額降序抽樣。成交額全部不足時保留一個連線診斷樣本。缺少成交額統計時按可用的持倉金額及穩定的品種順序抽樣。自檢分批借用 Core v1 的 BBO 訂閱租約，每批最多三個品種，至多等待 12 秒讀取 `TickStore` 的新鮮 BBO 和即時資金費，隨後釋放租約。抽樣品種在窗口內無盘口更新，且同產品有另一品種收到新鮮完整 BBO 時，記為跳過。整個產品未收到完整 BBO 時，已觀測的 BBO 檢查均判為失敗。卡片與監控各自保有訂閱 ownership。現有 REST 快照只提供最新成交價，因此 `rest_bbo` 會跳過。即時資金費和最近已結算費率均非零且絕對值相差超過十倍時，報告會標記失敗。分鐘線檢查經歷史服務讀取最近已閉合至少 5 秒的 1 分鐘線，產品未提供分鐘歷史時會跳過。`private` 與 `order_chain` 是結果模型預留的類別。Layer 1 的 `data_anomalies` 是相對本進程上一份成功保存報告的增量，重啟後第一份報告從本進程啟動起計數。停止服務會取消仍在執行的自檢並釋放租約。

控制台使用 `GET /api/v1/self-check` 讀報告、`POST /api/v1/self-check/run` 發起檢查，以及 `PUT /api/v1/self-check/settings` 保存 `{enabled, time_utc}`。

通知插件可將完成事件投遞至已批准主機的渠道。已安裝舊版通知插件的實例可從內置套件重新安裝後配置。為渠道設定 `selfChecks: true` 並批准插件的 `read:events`、`read:selfcheck` 權限。命令列或發佈驗收可使用獨立的 [Core v1 令牌與路由](core-api-v1.md#交易所自檢)。
