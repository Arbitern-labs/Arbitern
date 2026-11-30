# Task Plan: arbitern 0.0.80 嚴格業務語義移植

## Goal
以 arbitern 0.0.80 爲業務行爲規範，在不改變 arbitern 六邊形架構、逐 tick 驅動和 TTL 決策的前提下，嚴謹還原機會、對沖、策略、調倉、賬本與控制面的離線可驗證語義；需要真實 API 憑證的聯調暫緩。

## Constraints
- 保留用戶現有 `AGENTS.md` 修改，不覆蓋無關工作樹內容。
- arbitern 0.0.80 是業務行爲基線；當前六邊形架構是不可改變的實現邊界。
- 保留逐 tick 驅動與用戶已確定的 TTL-only 行情新鮮度策略，不引入 max_skew。
- 正常下單隻由平衡狀態下的行情 Tick 觸發並要求嚴格雙腿 Ready/prepare；禁止恢復 arbitern 的 500ms 或任何其他固定週期正常 Executor。Tick 不向補倉器移交任務；獨立全局補倉器每 150ms 掃描全部活躍 Hedging，自主鎖定不平衡組合並每輪修復一腿。
- Hedging 滑點新建默認每腿 5 tick，可保存逐腿覆蓋值；監控不產生交易目標，滑點不得混入行情監控或策略表達式。
- 手續費在成交後展示，不預先從機會閾值扣除。
- 跳過需要真實 API 憑證的測試，但使用假 Adapter、夾具和 SQLite 完成離線行爲驗證。
- 架構變化同步更新 JSON、HTML、architecture/integrations 文檔並執行完整架構檢查。

## Phases

### Phase 1: 盤點 Domain、Ports、產品矩陣和參考倉庫
- **Status:** complete

### Phase 2: 明確共享生命週期、協議映射和測試邊界
- **Status:** complete

### Phase 3: 實現八 Venue 私有賬戶流與產品級導出
- **Status:** complete

### Phase 4: 接入 AccountSupervisor → AccountMirror 並強化測試
- **Status:** complete

### Phase 5: 同步狀態、賬戶、集成、測試、運維和架構文檔
- **Status:** complete

### Phase 6: 格式化、workspace 門禁、架構確定性與視覺檢查
- **Status:** complete

### Phase 7: 提取 arbitern 0.0.80 權威行爲證據與差異矩陣
- **Status:** complete

### Phase 8: 按六邊形邊界重建 Strategy / Hedging / Opportunity / Adjustment 模型
- **Status:** complete

### Phase 9: 實現 arbitern 表達式、目標倉位計算和離線持久化語義
- **Status:** complete

### Phase 10: 對齊 Control API / PWA 與交易記錄查詢
- **Status:** complete

### Phase 11: 同步文檔、架構圖並完成離線全量門禁
- **Status:** complete

### Phase 12: 盤點八 Venue 公開幣對目錄與動態訂閱邊界
- **Status:** complete

### Phase 13: 新增 PairCatalog Domain / Port / Engine 內存緩存與搜索契約
- **Status:** complete

### Phase 14: 爲八 Venue 實現交易所級 PairCatalog Adapter
- **Status:** complete

### Phase 15: 裝配目錄刷新、服務端搜索與動態行情訂閱
- **Status:** complete

### Phase 16: PWA 改用服務端目錄搜索並驗證新幣對監控閉環
- **Status:** complete

### Phase 17: 同步 Adapter/控制 API/架構文檔並完成全量門禁
- **Status:** complete

### Phase 18: 按 arbitern 0.0.80 對齊邏輯賬戶與 Episode 核心生命週期
- **Status:** complete

### Phase 19: 補齊通知、Token/會話與 Episode 歷史終局對賬
- **Status:** complete

通知、Token/會話與 20 個 arbitern 產品的 Episode 權威成交/資金費歷史補拉均已完成。

### Phase 20: 按 arbitern 0.0.80 補齊結構化運行日誌閉環
- **Status:** complete

### Phase 21: 按 arbitern 0.0.80 補齊 Episode、腿級事實與 Adjustment 篩選分頁
- **Status:** complete

### Phase 22: 按 arbitern 0.0.80 補齊 Hedging 與 Strategy read model
- **Status:** complete

### Phase 23: 逐 Venue 覈對 arbitern 0.0.80 賬戶 create 與現有發現鏈路
- **Status:** complete

### Phase 24: 修復賬戶發現、保存門禁與產品初始化偏差並補回歸測試
- **Status:** complete

### Phase 25: 同步賬戶文檔與架構圖，完成全量門禁和守護進程驗證
- **Status:** complete

### Phase 26: 固定 arbitern 0.0.80 賬戶 ID、Gate 五產品、Aster 與 account.add 返回語義
- **Status:** complete

### Phase 27: 遷移交易所 UID / alias 分離、Gate 單賬戶五產品與 Aster 兩產品拓撲
- **Status:** complete

### Phase 28: 更新賬戶存儲遷移、Control API、PWA 與兼容讀取
- **Status:** complete

### Phase 29: 同步架構與文檔並完成全量門禁、視覺和運行態驗收
- **Status:** complete

### Phase 30: 固定策略設定到 Episode 終局的 arbitern 0.0.80 縱向證據矩陣
- **Status:** complete

排除 MCP、登錄驗證碼/配對和本項目已經確認的逐 Tick + TTL 差異；逐項固定輸入、狀態、觸發、輸出、失敗與恢復語義，不能用“已有類型”或“Adapter 已實現但未裝配”冒充完成。

### Phase 31: 審計生產裝配並定位策略執行鏈首個真實斷點
- **Status:** complete

### Phase 32: 實現並裝配下一條可離線驗收的 arbitern 縱向切片
- **Status:** complete

### Phase 33: 同步狀態、架構與運行文檔並完成門禁和運行態驗收
- **Status:** complete

### Phase 34: 恢復 arbitern 20 產品 prepare、下單與恢復矩陣
- **Status:** complete

逐產品固定開倉前動作、輸入、狀態變更、失敗語義、訂單字段和查詢恢復窗口；不把現有 23 個協議 Adapter 的存在冒充 arbitern 對齊。

### Phase 35: 實現生產 OrderPreparationPort 與賬戶/產品執行註冊表
- **Status:** complete

### Phase 36: 綁定 Hedging 目標到賬戶、PositionConvergence 與 Indeterminate 恢復
- **Status:** complete

### Phase 37: 實現 Open funding 回填和 Settling→Closed 權威歷史重建
- **Status:** complete

### Phase 38: 最終差異審計、全量門禁與受控運行態驗收
- **Status:** complete

### Phase 39: 重新執行目標級完成審計並建立逐項強證據矩陣
- **Status:** complete

不把綠燈、類型存在或此前總結當作完整證明；從策略設定開始，逐項覈對 arbitern 0.0.80 輸入、狀態、觸發、輸出、失敗、恢復與生產裝配。

### Phase 40: 覈對並修復 Strategy / Hedging / Opportunity / Adjustment 控制語義
- **Status:** complete

### Phase 41: 覈對並修復 Executor / Guardian / Ledger / Episode 終局與重啓恢復語義
- **Status:** complete

### Phase 42: 固定 arbitern 0.0.80 逐產品協議證據與外部驗證邊界
- **Status:** complete

固定版本 arbitern bundle 是本輪業務語義權威；當前官方 API 漂移、地區網絡和賬戶權限屬於運行可用性，不用來篡改 0.0.80 語義。20 產品請求/解析/恢復均由脫敏協議夾具驗證，真實聯網明確留作賬戶級煙測。

### Phase 43: 完成全量門禁、架構判定、運行態和真實證據驗收
- **Status:** complete

### Phase 44: 重新建立“策略設定以後”的 arbitern 源碼級需求清單
- **Status:** complete

從固定 arbitern 0.0.80 bundle 逐一提取 Formula Strategy、Metric、Threshold、Hedging、Strategist、Executor、Guardian、Episode、Adjustment、Ledger、歷史恢復和重啓恢復的輸入、狀態、觸發、輸出與失敗語義；明確排除 MCP、登錄驗證碼/配對，以及用戶批准的逐 Tick + TTL 消費差異。

### Phase 45: 將每項 arbitern 語義映射到 Rust 生產裝配與強測試證據
- **Status:** complete

逐項檢查 Domain、Ports、Engine、Adapters、Apps、SQLite、Control API 與 PWA 的真實調用鏈；類型存在、單元測試綠燈和文檔聲明均不能代替生產裝配證據。

2026-08-23 複覈曾撤銷舊完成聲明，並把賬戶 `create()` 錢包權益、opaque cursor、毫秒時間、
數組 payload、arbitern 專用 DTO、numeric Decimal、Metric `step`、Threshold insert void 返回、Hedging
metric 上限、Hedging 參數校驗、Fill、Formula evaluate、Adjustment 路由與 typed error 納入
Phase 46。最終全部完成；Strategy 創建序經直接二次覈對確認爲舊審計誤判。

### Phase 46: 修復發現的業務語義、失敗處理與恢復偏差
- **Status:** complete

只按 arbitern 0.0.80 或直接官方文檔證據修復，不發明第三套流程；涉及 Adapter 時遵守局部規則並補脫敏協議夾具。

已完成的硬門禁：

- `account.add` 每錢包併發權益查詢、獨立 5 秒 timeout/error→null；`account.equity` 只讀 Ready
  實例且所有錢包嚴格成功；啓動/disabled/empty enabled/race 衝突語義與 arbitern 相同。
- 全部 list RPC 使用 arbitern opaque cursor 並公開毫秒時間；Formula `time.now` 爲整數毫秒。
- Strategy/Metric/Threshold/Hedging/Episode/Fill/Adjustment 使用 arbitern 專用 wire DTO、數組
  payload、numeric Decimal、typed error 與精確路由/返回值。
- SQLite 恢復 arbitern Strategy 創建順序，Hedging 參數只校驗槽位數量/null，不額外執行
  Strategy min/max 門禁。

### Phase 47: 擴充完成性審計爲逐要求可複驗矩陣
- **Status:** complete

每一行同時給出 arbitern 源碼證據、Rust 生產證據、測試證據和偏差說明；任何 missing/partial/audit 行都阻止完成聲明。

### Phase 48: 全量門禁、架構一致性、運行態與最終完成審計
- **Status:** complete

執行 workspace 測試、格式化、Clippy、架構確定性檢查、PWA 構建及受控運行態驗收；只有逐項證據完整且無必要工作殘留時纔可完成目標。

## Architecture impact
- 前一任務結論：changed，已完成八 Venue 私有賬戶流同步。
- 本輪結論：changed。已新增 Episode Domain/Port/Engine/SQLite/API/PWA 路徑，賬戶存儲改爲邏輯賬戶 → 多產品運行時，強平/ADL 會冪等回寫 Hedging；架構 JSON/HTML 與契約必須同步。
- 幣對目錄任務預判：changed。將新增 PairCatalogPort、八 Venue 目錄 Adapter、進程內 PairCatalogStore、控制 API 搜索和動態 subscription ownership；必須同步 Architecture JSON/HTML、architecture.md、integrations.md 與 Adapter 契約。
- 結構化日誌任務結論：changed。新增 OperatorLog Domain/Port、SQLite schema v7、5 秒批寫/30 天保留 runtime、Control API 與 PWA 日誌查詢；架構 JSON/HTML、契約與 architecture.md 已同步。
- Episode 分頁任務結論：unchanged。只擴展既有 Domain/Port/SQLite/API/PWA 查詢契約，不增刪組件、數據源、併發任務、存儲表或依賴方向；最終仍運行完整架構一致性檢查。
- 本輪賬戶遷移修復預判：changed。arbitern 的賬戶 create 只以 Venue 級身份/模式/權限發現決定是否保存，錢包 equity 最多等待 5 秒且失敗記爲 null；當前 Rust 在保存前把所有產品快照做成全有或全無門禁。修復會改變賬戶保存到產品運行時的控制流，需同步架構圖與賬戶文檔。
- 本輪賬戶 100% 對齊預判：changed。將把 arbitern 的交易所賬戶 UID 與用戶 alias 分離持久化，把 Gate Futures/Spot/Stock/CrossEx 收斂到一個 Gate 邏輯賬戶，並補入 arbitern 0.0.80 的 Aster Futures/Spot；需要同步存儲 schema、運行時路由、控制 API/PWA、架構 JSON/HTML 和集成矩陣，同時保留舊賬戶文件的確定性升級路徑。
- 本輪完整後端縱向審計結論：changed。Domain 新增 arbitern 20 產品靜態 capability 單一事實源；Hedging 創建、PositionConvergence 與 Episode dust 共用同一語義。執行控制流改爲僅開倉 prepare，開倉失敗只抑制開倉而不阻斷同輪減倉；必須同步架構 JSON/HTML、architecture.md 與 integrations.md。

## Errors Encountered
| Error | Attempt | Resolution |
|---|---:|---|
| Formula override/變量順序合併補丁按錯誤的 `context.get` 位置匹配失敗 | 1 | 改爲先定位三處實際調用，再拆分 Domain 與 Engine 小補丁；首次補丁未寫入任何文件 |
| Executor 記錄補丁按另一個進度文件的章節位置匹配失敗 | 1 | 讀取三個計劃文件實際尾部後按存在的錨點分別追加；首次補丁未寫入文件 |
| 獨立 Executor 首次迴歸發現新建 Hedging 不允許預置 `written_notional` | 1 | 測試夾具改爲合法的新建記錄；不放寬生產持久化約束 |
| 獨立 Executor 迴歸在提交前發現 37 字符 client order id 超過 32 字符上限 | 1 | 按 arbitern 緊湊 UUID 隨機段生成短 ID，並把該生產故障納入迴歸 |
| 移除 `market_pair_id` 未使用導入時格式化後的 import 行與預期不符 | 1 | 讀取實際 import 區段後用最小補丁刪除；未覆蓋其他改動 |
| 首次綜合讀取輸出被截斷 | 1 | 改爲按主題小批量讀取並把發現寫入 findings.md |
| Domain + Mirror 合併補丁因 `balances_for` 實際簽名不匹配而未應用 | 1 | 拆分爲精確的小補丁，先讀取 Mirror 頂部 API |
| Bybit 大補丁因 `common/mod.rs` 導出形式與預期不同而未應用 | 1 | 先精確讀取模塊聲明，再拆分清單與新文件補丁 |
| `adapter-kraken` 首次編譯缺 `time` parsing feature | 1 | 在 workspace 的既有 `time` 依賴上補 `parsing` feature 後重試 |
| Archify 文檔中點名的 `examples/archify-repo.architecture.json` 在當前安裝中不存在 | 1 | 按實際文件清單改讀完整的 `examples/web-app.architecture.json` |
| 本機未安裝 `jq`，無法篩選架構 JSON | 1 | 改用 `rg` 定位並按區段讀取 JSON，不新增依賴 |
| 綜合 Adapter + `arb-engine` 測試中 2 個架構契約失敗 | 1 | Adapter 全通過；更新已過期的“私有 WS 未實現”斷言，HTML stale 由 Archify deliver 重生成後複驗 |
| 定向 Clippy 報賬戶架構契約測試超過 100 行 | 1 | 抽出 26 個 stream trait 編譯斷言爲獨立 helper，保留完整覆蓋且縮短測試函數 |
| Archify validate 拒絕 private-trading view note 超過 140 字符 | 1 | 僅壓縮該 note，保留未裝配、重連、ListenKey 與賬本邊界 |
| planning completion 腳本未識別自定義 inline phase 格式 | 1 | 改成 skill 模板要求的 `### Phase` + `**Status:** complete` 格式後複驗 |
| `rg` 模式中的反引號被 shell 當作命令替換 | 1 | 後續所有含 SQL 標識符的檢索模式改用單引號包裹或固定字符串模式，不再複用該命令 |
| 新增 Gate CrossEx 兩個 MarketType 後首輪編譯發現 Binance reference match 非窮盡 | 1 | 這是預期的編譯期遷移清單；逐個把 CrossEx 類型限定到 Gate 專屬分支，不用通配符掩蓋新產品 |
| Hedging 市場中文名補丁按舊文案未匹配 | 1 | 讀取當前 `market_label` 精確區段後再做最小補丁，不重複原補丁 |
| Gate legacy product 遷移 helper 標成 const 後無法調用派生的 PartialEq | 1 | 該函數只在啓動遷移使用，移除無意義的 const 限制後繼續 |
| PWA 首輪 v3 構建發現 ArbiternPanels 仍讀取舊 account_id 且缺 CrossEx 標籤 | 1 | 策略腿改用 exchange_account_id，選擇器顯示 alias，並補兩個 arbitern CrossEx 市場標籤 |
| 在 PWA 子目錄執行根路徑 rg 導致三個只讀路徑不存在 | 1 | 同一命令的 PWA 構建已通過；後續代碼檢索切回倉庫根目錄，不重複錯誤路徑 |
| 本輪綜合 inventory 輸出再次被截斷 | 1 | 改爲按 Venue 和窄行號讀取 arbitern/Rust 證據，不再一次輸出全部 diagnostics |
| 本機未安裝 `jq`，賬戶 API 首次篩選失敗 | 1 | 改用系統已有 `json_pp` 讀取響應；未修改環境 |
| 首次追加幣對目錄計劃時使用了不存在的 findings 標題 | 1 | 拆分補丁並按實際“當前倉庫差異”標題追加，不重複原補丁 |
| 首次新增 Catalog 核心文件的合併補丁誤判 engine lib 導出上下文 | 1 | 讀取實際 lib.rs 後拆分 Domain/Ports 與 Engine 補丁，避免重複失敗 |
| arbitern 字符串解碼腳本首次漏傳 bundle 路徑，第二次誤用不存在的 `.js` 文件名 | 2 | 讀取腳本 usage 和實際目錄後改用 `arbitern-bot-0.0.80.bundle.js`，成功解碼 Aster 域、端點與字段 |
| Aster 首次編譯把 `Decimal::abs` 方法引用直接傳給 `Option::map`，接收者簽名不匹配 | 1 | 改爲顯式閉包 `map(|value| value.abs())`，不改變費用正值語義 |
| 新增 Venue 後一次併發 Cargo 構建讀到舊 arb-domain artifact，誤報不存在 `Venue::Aster` | 1 | 確認源文件已修改，清理單個 arb-domain artifact 後重編譯正常；未清理工作區或用戶數據 |
| PWA 首次 Aster 構建發現 ArbiternPanels 的窮盡 Venue 標籤缺少 Aster | 1 | 補 Aster 標籤後重新構建，不用寬鬆 Record 掩蓋新 Venue |
| Aster 公開 WS 首次編譯缺失 `tracing` crate 依賴 | 1 | 在 Aster crate 使用 workspace 已有 tracing 依賴，不改日誌邊界 |
| Aster 目錄 `try_join!` 借用了兩個臨時 `format!` 字符串 | 1 | 先綁定 futures/spot URL 再併發請求，保持相同端點與併發語義 |
| Aster 定向測試在架構圖更新前發現缺少 `market-aster-futures` | 1 | Adapter 8 個測試全部通過；這是預期的架構漂移門禁，補齊 JSON/HTML 後複驗 |
| 合併執行明暗主題 Chrome 截圖時只生成了 light 文件 | 1 | light 已有效生成；dark 改用獨立 user-data-dir 單獨執行，避免第二個 headless 進程複用殘留瀏覽器狀態 |
| 定向測試仍斷言舊的“23 個產品級 Order Adapter”架構卡文案 | 1 | 更新爲“23 個既有協議產品”並顯式斷言 Aster 下單尚未移植，避免把未裝配訂單庫冒充 arbitern 賬戶拓撲 |
| 全倉 Clippy 因 `CrossEx` 枚舉文檔缺反引號而停止 | 1 | 僅按 `doc_markdown` 要求標記代碼術語，不改變枚舉或序列化語義；隨後重跑完整門禁 |
| Aster 首次進入全倉 Clippy 暴露 5 個 `# Errors` 文檔、1 個 clone 賦值與 1 個大 future lint | 1 | 補齊公開 API 錯誤契約，改用 `clone_from`，並只在 Tokio spawn 邊界裝箱 WS session future；不改變網絡或重連語義 |
| Clippy 把 Gate 五個獨立 arbitern 產品能力標誌判爲 excessive bools | 1 | 保留交易所返回的五個正交能力事實，並在該外部協議 DTO 上局部說明/放行；不合併成會丟失產品語義的自造狀態機 |
| Clippy 繼續發現 Gate 兼容 Venue 同分支、UID clone 賦值與一處 `CrossEx` 文檔格式 | 1 | 合併兼容 match pattern、改用 `clone_from` 並標記代碼術語；均爲等價機械修正 |
| Control API 一次性接線補丁因導入區已被並行業務改動改變而未應用 | 1 | 改爲按當前文件的精確區段拆分小補丁，不覆蓋現有 arbitern 遷移修改 |
| 動態訂閱協調器首次編譯無法推斷 `collect` 的集合類型並提示未使用導入 | 1 | 顯式標註 PairId/market-pair 爲 HashSet，並移除多餘 trait 導入後重試 |
| Cargo 定向測試命令誤傳了兩個獨立 TESTNAME 參數 | 1 | 保留已通過的 `cargo check`，改爲運行 arb-engine 完整 bin 單元測試 |
| arb-engine 測試編譯缺 async-trait 測試依賴，3 個 OpportunityRuntime 夾具仍用舊參數 | 1 | 增加 workspace async-trait 依賴併爲測試統一構造目錄 Store/訂閱 Registry |
| Control API 測試輔助函數未限定 Tokio mpsc 路徑，連帶無法推斷消息類型 | 1 | 使用 `tokio::sync::mpsc::channel::<AdapterCommand>` 明確通道實現與類型 |
| 首次重啓主程序在構造目錄 HTTP Client 時因 rustls 未安裝默認 crypto provider panic | 1 | 定位現有 TLS provider 初始化位置，將其提前到任何 reqwest Client 構造之前再啓動 |
| 直接請求瀏覽器舊地址 `127.0.0.1:59037` 已無法連接 | 1 | 檢查當前 Vite 實際監聽端口並用當前地址驗證代理；不把 ambient 舊端口當進程事實 |
| 架構 JSON 快速檢查命令中的 JavaScript 模板字符串被 shell 展開 | 1 | 改用無 `$` 的字符串拼接並重新執行；JSON 文件未被該只讀命令修改 |
| 多文檔合併補丁因 architecture.md 首段是更長完整句而未應用 | 1 | 拆爲逐文檔、逐段精確補丁，避免覆蓋並行的 arbitern 語義文檔修改 |
| operations.md 兩處目標句實際帶有更長後綴，短句替換未匹配 | 1 | 讀取精確行後只改必要的完整段落 |
| 架構契約測試在重生成前檢測到 HTML 仍只有 62 節點、JSON 已爲 65 節點 | 1 | 這是預期 stale artifact 門禁；立即用 Archify deliver 重生成 HTML 後複測 |
| Archify 首次 deliver 拒絕 7 條新/既有邊穿過節點及 2 處標籤重疊 | 1 | 下移目錄節點避開既有 PairWorker 連線，並把跨層控制流路由到右側空白走廊、顯式放置標籤 |
| Archify 第二次 deliver 剩餘 1 條既有邊穿過新目錄節點與 3 個標籤貼住 Store | 1 | 將 PairWorker→ControlState 繞到節點上方/畫布左側，並把三個 reconcile 標籤移到 Store 外側 |
| Archify 第三次 deliver 的最終 artifact checker 拒絕 Registry→Watch 斜直線箭頭 | 1 | 爲該連接增加兩段正交 via 點，保留相同控制流語義 |
| Archify deliver 成功後附帶 Cargo 門禁發現並行 Opportunity 查詢改動與 subscriptions 注入在 destructure 區衝突，且路由先於 handler 落地 | 1 | 以當前文件爲準合併字段構造並保留新查詢路由；不回退並行 arbitern 遷移 |
| PWA 構建目錄中直接調用根目錄架構腳本導致路徑不存在 | 1 | PWA 構建已成功；切回倉庫根目錄單獨執行 `scripts/render-architecture.sh` |
| 全倉門禁檢測到並行新增的 `search_filtered` 調用尚未格式化 | 1 | 運行 workspace formatter 後重新執行完整門禁 |
| 全倉 Clippy 檢測到並行 Formula 代碼的 5 個 needless pass-by-value / unnecessary-wraps | 1 | 精確收緊兩個轉換 helper 與 parser helper 的簽名，再重跑完整門禁；不改變表達式語義 |
| Formula parser 參數改爲 `&str` 後遺留一次 needless borrow | 1 | 刪除多餘借用並繼續 Clippy |
| Clippy 繼續暴露 arbitern 策略/機會模塊與 Catalog 的 8 個 lint | 1 | 保持語義做機械修正：補文檔/`is_empty`、去無效 Result/轉換、調整命名與顯式保留三態返回 |
| Clippy 進入 arb-engine 後發現機會 handler/運行時構造和目錄啓動函數 6 個 lint | 1 | 調整時間變量、測試變量和借用；對集中裝配/查詢函數顯式標註其有意長度與參數面 |
| Clippy 對第一次重命名仍判定 ns/ms 名稱相似，並發現一處雙重借用 | 1 | 改爲 `current_time_ns`/`wall_clock_ms` 並直接克隆借用中的 Arc |
| 最終全倉 Clippy 檢測到測試模塊後的 helper、賦值克隆、手寫 contains 與 unit pattern | 3 | 僅做等價機械修正；隨後 `scripts/check.sh` 完整通過 |
| Archify 日誌節點初次交付檢測到既有/新增連線穿越節點和標籤碰撞 | 1 | 調整正交路由與日誌節點位置，不改變運行時語義；standard deliver 最終 9/9 通過 |
| 全倉 Clippy 檢測到新增日誌斷言使本地控制面架構契約函數超過 100 行 | 1 | 按 Adapter、組件、連接與說明卡拆成四個窄 helper；不削弱任何一致性斷言，重跑總門禁通過 |
| systemd 實際啓動發現早期 v3 賬戶文件缺少 `identity_verified`，後端在初始化前退出 | 1 | 以 `false` 兼容反序列化並立即規範化補寫；新增加密文件重開回歸測試 |
| 舊 Binance 記錄重新發現到已保存的同一 arbitern `(exchange account ID, Venue)` 主鍵，遷移錯誤使進程退出 | 1 | 按 arbitern 聯合主鍵拒絕重複運行時，保留舊記錄爲 `pending_rediscovery` 並在 PWA 顯示紅色可診斷狀態 |
| 本機未安裝 `jq`，賬戶遷移狀態只讀彙總失敗 | 1 | 改用系統已有 Node.js 僅輸出計數和 Venue，不讀取或展示憑據 |
| 兩個 Node.js 只讀彙總腳本首次缺少結尾閉合括號 | 1 | 修正腳本後重新執行，確認 20 條路由和 2 個運行賬戶 |
| Stock 證據追加補丁按不存在的截斷句匹配失敗 | 1 | 讀取 findings.md 實際尾部後按完整現有句追加，並同步記錄該無害失敗 |
| 舊計劃 38 個階段全部標記 complete，但持續目標要求逐項強證據完成審計 | 1 | 新增 Phase 39–43，撤銷“綠燈即完成”的假設並從當前工作樹重新審計 |
| PWA 構建命令誤在倉庫根目錄執行，npm 因缺少根 package.json 報 ENOENT | 1 | 切換到 `web/control-ui` 後構建通過；未修改依賴或生成額外根清單 |
| Formula arbitern 腿 DTO 與 Episode Port 註釋合併補丁因註釋文本已變化而整體未應用 | 1 | 拆爲 Control API、測試和 Port 註釋三個精確補丁；首次失敗未寫入文件 |
| 私有流先於快照的迴歸測試首次斷言了舊的 `AccountDataError` 展示前綴 | 1 | 按實際穩定錯誤契約改爲 `account transport/protocol error`，生產時序實現不變 |
- [x] 爲 arbitern 20 個產品完整實現並註冊賬戶綁定 ExecutionHistoryPort。
- [x] 把 EpisodeSettler/Reconciler 按 arbitern 2s、10s、30s、10s+60s/hourly cadence 接入生產生命週期。
- [x] 更新架構 JSON/HTML、architecture/integrations/execution matrix 文檔並完成全量質量門禁與明暗主題覈對。
