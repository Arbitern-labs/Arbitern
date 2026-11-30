# Progress: arbitern 0.0.80 嚴格業務語義移植

> 歷史記錄聲明（2026-08-28）：本文件按時間保留階段性實現和當時的驗證結論，不是現行生產合同。下文所有“500ms Executor/倉位收斂”記錄均已被後續設計廢止；當前唯一強制流程是[平衡 Tick 嚴格雙腿下單 + 持鎖 150ms 單腿補倉](./docs/strategy-consumption.md)，禁止從本文件恢復舊定時正常下單邏輯。

## 2026-08-22
- 持續目標重新進入完成審計：不再把上一輪全倉門禁和運行健康當作“主要功能全部與 arbitern 對齊”的充分證明；已新增 Phase 39–43，從策略設定到 Episode 終局逐項建立當前代碼、arbitern 源碼和可復現測試證據。
- arbitern 20/20 賬戶產品已完成生產級 Prepare、Place、Query/Cancel、ExecutionHistory 註冊；Episode Settler/Reconciler 已按 2 秒、10 秒終局等待、30 秒失敗退避和 Open funding 調度接入生產生命週期。
- 運行態發現並修正最後一處 Gate Futures 元數據遷移偏差：按 arbitern 0.0.80 僅使用 `quanto_multiplier`、`order_price_round`、`enable_decimal`，不再要求交易所已移除的 min/max order 字段；普通/十進制合約 lot step 均有測試固定。
- 健康接口移除遷移前硬編碼的 `account_binding_and_execution_not_wired`，改爲讀取真實賬戶同步與賬戶產品執行 Registry；實測返回 `trading_ready=true`、5 個執行產品 ready、2/2 賬戶 running、無 blocker。
- systemd Engine/PWA 均 enabled + active，源碼變更由 cargo-watch/Vite HMR 自動重載；PWA HTTP 200，最新 arb-engine RSS 約 161 MiB，未復現 11 GiB 內存問題。
- 最終 `scripts/check.sh` 全部通過：workspace tests/doc tests、format、Clippy `-D warnings`、架構 source/HTML/runtime contract 和 Archify 確定性重生成均通過。架構 artifact SHA-256 `0ac1d11467d1b5be478a549efbb9b475298030b9e9789f7ed32a6dddd9315aed`，9/9、0 error；明暗主題視覺檢查通過。
- PWA 最終生產構建通過（TypeScript + Vite，4,565 modules）；planning-with-files 完成檢查爲 39/39 phases complete。
- Gate Stock Order Adapter 已按 arbitern 路徑落代碼並接入生產註冊：註冊前驗證 user_exists 和分頁規則，place 前刷新 5 分鐘規則並檢查完整買賣能力及 active-order 暫停，請求固定 market/regular/day，恢復端合併 history 與 active orders。`adapter-gate` 29 個測試和 `cargo check -p arb-engine` 已通過。
- 已進入剩餘兩條 Stock 路徑取證，直接恢復了 Binance 的規則/日曆/碎股/暫停/超時撤單後再確認語義，以及 Gate 的 user_exists、分頁 symbol rules、暫停和 active+history 合併確認語義；下一步只按這些路徑實現，不使用普通 Spot Order Adapter 代替。
- Aster Futures/Spot 產品級 Order Adapter 已落代碼並接入生產 build_execution：Futures 註冊前加載 mode/account/brackets，prepare 查詢 OI remaining、選最高合格槓桿並設置；place 爲 RESULT 直返。Spot 註冊前驗證 `canTrade`，place 後走 PollOrder。`adapter-aster` 13 個測試和 `cargo check -p arb-engine` 已通過，Aster 兩條生產執行路徑驗收完成。
- Aster 實現邊界已確定：新增單一產品協議模塊但導出 Futures/Spot 兩個獨立 Adapter；共享現有 EIP-712 簽名函數，不把 Engine 當前倉位或賬戶緩存塞進 Adapter。Futures 採用 DirectResult，Spot 採用 PollOrder；產品初始化失敗時不註冊執行端口。
- 已用倉庫自帶 `decode-qqq-string-map.mjs` 恢復 Aster 0.0.80 精確端點，避免憑 Binance 相似接口猜測：Futures 賬戶初始化實際使用 `/fapi/v3/accountWithJoinMargin`，公開 OI 剩餘額度使用 Aster Web BAPI；現開始按這些直接證據實現 Port。
- Hyperliquid Futures/Spot 訂單路徑已按 arbitern 0.0.80 落地：共享簽名客戶端使用 buy-ceil/sell-floor 的 5 位有效數字價格吸附；Futures 裝載 all-perp DEX 資產索引、margin table、open-interest-cap 與當前槓桿並在 prepare 執行 `updateLeverage`；Spot 使用 `10000 + universe.index`，兩條路徑分別保留 DirectResult / 明確 no-op prepare 語義。`adapter-hyperliquid` 24 個測試與 `cargo check -p arb-engine` 已通過。
- 進入 Aster Futures/Spot 路徑遷移。已確認當前 Aster crate 僅有賬戶、目錄與行情，沒有訂單 Adapter；第一次自動字符串表解碼未產生結果，改爲從 arbitern pretty bundle 的產品實現區和已解碼字符串表交叉讀取，不重複該失敗命令。
- 已把 arbitern `prepare(pair, side, delta, price)` 的關鍵輸入補進 Port：`PrepareOrder` 顯式攜帶當前有符號倉位，Adapter 可按 `abs(current + delta) * price` 選擇風險檔位；Binance Futures 已按標準/Portfolio Margin 兩組端點、精確槓桿上限錯誤碼和降檔重試落地。
- 已新增 arbitern 成交確認裝飾器：直返模式拒絕零成交，查詢模式最多 10 次、間隔 200ms，終態零成交或超時均失敗；PositionConvergence 對所有失敗（含無法確認）回滾樂觀倉位，與 arbitern `Mr` 一致。
- 已新增賬戶 UID + 產品級執行註冊表；產品 Supervisor 只有在首次權威快照成功後才註冊 prepare/place/query，停止時註銷。Hedging Worker 已在同一 Tick 寫入目標後重讀狀態，並只在兩腿賬戶執行能力都存在時調用雙腿收斂，避免單腿開倉。
- 定向驗證通過：賬戶執行註冊表 1/1、Hedging Tick 目標 1/1、arbitern 成交確認 3/3、PositionConvergence 8/8；`cargo check -p arb-engine` 通過。20 產品中其餘 Futures prepare 與 Stock/Aster 下單仍在實現，當前不能宣稱交易鏈全部完成。
- 用戶把目標擴大並固定爲主要後端與 arbitern 0.0.80 縱向全鏈對齊，只保留逐 Tick + TTL 差異並排除 MCP、登錄驗證碼/配對；已新增 Phase 30–33，繼續使用 planning-with-files 保存證據和驗收狀態。
- 已確認賬戶鏈路之外仍有生產硬斷點：health 明確 `trading_ready=false`；Hedging target 尚未綁定賬戶/訂單 Adapter，Indeterminate 自動恢復和 Episode Settling 後權威 history/Closed 重算尚未裝配。開始按 Strategy→Hedging→Executor→Facts→Episode 的順序審計。
- 已讀 `HedgingRuntime`、倉位收斂 Engine 及訂單/歷史 Port：確認公式側已按賬戶 UID 讀取權威倉位，但目標寫入後沒有執行消費；同時發現現有計劃器把 minNotional 錯誤用於減倉，尚未滿足 arbitern 的殘倉關閉語義。
- 已逐行恢復 arbitern executor：prepare 只用於開倉；book/prepare 失敗時開倉被抑制而減倉可繼續；closing 是否豁免 minNotional 由產品級 `reduceExemptMinNotional` capability 決定。當前 Domain 元數據和生產 Preparation Adapter 都缺這條語義。
- 已逐行恢復 arbitern Episode 後半段，糾正文檔中的調度事實：Settler 爲 2 秒週期；另有 60 秒 Open-Episode funding 補拉；Settling 終局會補歷史、換算費用與資金費並全量重建 Closed。當前 Rust 僅有前半段和未裝配的通用 backfill helper。
- 已恢復 arbitern 20 產品靜態 capability 表並發現跨層錯誤：Rust Episode 原先錯誤豁免所有衍生品/Stock，Hedging 創建又額外要求本地賬戶/目錄存在並錯誤允許部分非做空產品作爲 short。下一步以統一 capability 縱向修復 Domain/API/Executor/Episode。
- Phase 30–31 完成：已固定 Strategy/Hedging→Executor→Episode 的觸發、失敗與恢復直接證據，並把首個可實施斷點定位爲缺失的產品 capability 單一事實源及由此造成的創建/執行/dust 三處錯誤；Phase 32 開始實現該縱向切片。
- Phase 32 完成：新增 arbitern 20 產品靜態 capability Domain 單一事實源，並縱向接入 Hedging 創建校驗、PositionConvergence 開倉/減倉計劃和 Episode dust；Binance Futures、Aster Futures 和 Kraken Futures 減倉豁免 minNotional。
- PositionConvergence 已改爲僅開倉 prepare；開倉 stale/prepare 失敗只抑制開倉，同輪減倉仍提交。新增 long/short 腿方向、close-only、產品 minNotional 及開倉失敗不阻斷減倉的迴歸測試。
- 已糾正項目狀態、賬戶收斂、訂單執行、控制 API、賬本、架構、外部集成和 arbitern parity 文檔中的舊語義；Phase 33 開始執行 Archify standard 重生成、架構一致性和全倉門禁。
- Phase 33 完成：Archify standard 9/9 通過，artifact SHA-256 `fc39f983f08bbf2529aa1227d365ff3550a5e2285f0bc96bd615de0fd9008a37`；明暗主題全頁視覺檢查通過。
- 最終 `scripts/check.sh` 全量通過：workspace 通過（Domain 39、Engine 62、arb-engine 83，全部 Adapter 通過，1 個手工性能探針 ignored），format、Clippy `-D warnings` 與架構 source/HTML/runtime contract 全部通過。PWA `tsc -b && vite build` 通過。
- systemd Engine/PWA 均 active/running；健康接口顯示 2/2 賬戶運行時 running，`trading_ready=false` 且真實 blocker 仍爲 `account_binding_and_execution_not_wired`。Phase 34 開始逐產品恢復 arbitern prepare/執行/恢復矩陣。
- Phase 34 二次對照原始 bundle 發現早期摘要把 JavaScript `!0` 誤讀爲 false；arbitern 實際爲 Binance Futures、Aster Futures、Kraken Futures 三個產品豁免減倉 minNotional。Domain、迴歸測試和相關文檔已立即糾正，後續矩陣只記錄原始 bundle 直接證據。

## 2026-08-21
- 用戶要求賬戶鏈路達到 100% arbitern 對齊；已新增 Phase 26–29，並把 Aster、Gate 五產品、交易所 UID/alias 分離納入完成條件。
- 已開始賬戶 Store schema v3：公開視圖和運行時配置分離 `exchange_account_id` 與 `alias`，穩定 ID/AAD 改綁交易所身份；v1/v2 將提供原子兼容升級，Gate CrossEx 舊產品映射到 Gate 邏輯賬戶的新 CrossEx 產品 ID。
- Gate 發現 Adapter 已改爲一次 arbitern `create()` 等價探測 Futures、Spot、Stock、CrossEx，並按各產品精確的軟失敗碼處理；已新增 Gate Stock 簽名賬戶快照 Adapter，使用 arbitern 的 `/stock/users/assets` 與 `/stock/positions`。
- 用戶授權修復賬戶 Adapter 未按 arbitern 遷移的問題，已啓動 Phase 23–25。
- 已完整讀取 Adapter 層規則和 arbitern parity 文檔，並定位八個 Venue 的 arbitern `create()` 直接證據與 `account.add` 保存 handler。
- 已確認首批根因：Rust 保存前全產品快照硬門禁與 arbitern 的 5 秒可空 equity 語義不同；Binance、Bybit、OKX 還存在額外權限字段/端點導致的誤拒絕。
- 已讀取當前 `/api/v1/accounts`：Bybit Futures/Spot 和兩個 Binance 賬戶的現有 REST 快照均持續成功；問題不是所有產品運行 Adapter 都壞，而是創建/發現語義和部分私有流狀態需要分別修復。
- Phase 23 完成：已逐 Venue 固定 arbitern create 的輸入、能力字段、產品映射、失敗語義與保存行爲；Gate CrossEx 在本倉庫仍保留獨立兼容 Venue，已作爲明確拓撲差異記錄。
- Phase 24 首輪實現完成：賬戶保存不再串行硬門禁每個產品快照；Binance 僅按 Spot account/account-info/apiRestrictions 發現 Futures、Spot、Stock，Bybit 只讀取 query-api，OKX 只讀取 account/config，Bitget/Gate/Hyperliquid/Kraken 均保留 Venue 專用發現 Adapter。
- 已爲七個 Adapter crate 與 arb-engine 運行定向綜合測試：257 tests passed、1 ignored，0 failed；新增 arbitern 字段夾具覆蓋 Binance、Bybit、OKX、Bitget、Kraken，並覆蓋 Gate/Gate CrossEx 控制層映射及 Hyperliquid signer 關係。
- Phase 24 完成：賬戶保存門禁、八 Venue 產品發現映射、更新路徑和 UI 語義均已糾正；產品快照改由落盤後的 Supervisor 獨立報告與重試。
- Phase 25 進行中：README、控制 API、賬戶收斂、安全、運維、Adapter/外部集成與 arbitern parity 文檔已同步；架構 JSON 已改爲“發現後保存 → 產品運行時快照”控制流，待重生成 HTML、完整門禁和守護進程驗證。
- Phase 25 文檔與門禁完成：Archify standard deliver 9/9 通過（0 error，artifact SHA-256 `6bd0430b5c23163e7a8a34770c2297a9b4c9f94b40c7b8900f0156c3eb3a4b83`），明暗主題全頁及頂部高分辨率截圖檢查通過；PWA `tsc -b && vite build` 通過。
- 最終 `scripts/check.sh` 全部通過：workspace 381 passed、1 ignored，format、Clippy `-D warnings` 與架構 source/HTML/runtime contract 均通過。守護進程恢復與本機 API 狀態覈對緊隨其後執行。

## 2026-08-19
- 用戶授權實現八 Venue 幣對目錄 Adapter、後端緩存搜索和可實際監控的新幣對閉環。
- 已讀取 planning-with-files 與 Archify 約束並開始 Phase 12；確認該任務會改變運行時組件/控制流，最終必須重新生成並視覺檢查架構圖。
- 已確認現有 21 條行情 Adapter 有統一動態訂閱命令，但 Control API 尚未獲得 pipeline command ownership；現有 InstrumentMetadata 可複用爲統一目錄數據。
- Phase 12 完成：八 Venue 官方目錄端點與複用 parser 已定位；動態訂閱必須同時協調 TickStore、MarketChangeHub、MarketStore 和對應產品管線。
- 已新增統一 `PairCatalogEntry`、`PairCatalogPort`/錯誤契約與版本化 `PairCatalogStore`，包含 arbitern 同款 name/id 包含搜索和穩定遊標分頁測試。
- Phase 13 定向驗證通過：Domain/Ports/Engine 編譯完成，PairCatalogStore 2 個搜索/版本測試通過。
- Phase 14 完成：Binance、OKX、Bybit、Bitget、Gate、Gate CrossEx、Hyperliquid、Kraken 均已實現獨立 PairCatalogPort；七個 Adapter crate 的目錄解析/編譯測試全部通過。
- Phase 15 完成：新增按 Venue 獨立刷新的 PairCatalog runtime、`GET /api/v1/markets` 服務端搜索，以及串行協調 pipeline desired subscriptions、TickStore、MarketChangeHub、MarketStore 的動態訂閱 Registry。
- arb-engine 主程序編譯通過；44 個 bin 單元測試通過，覆蓋目錄刷新、動態 allow-list 擴容、Hub 監聽保留和新幣對機會運行時接線。
- Phase 16 完成：PWA 幣種框改爲 150ms 防抖查詢 `/api/v1/markets`，不再只過濾 21 條靜態配置；選中遠程目錄項會保留原生 venue/market_type/instrument 並進入動態訂閱閉環。
- PWA 生產構建通過；本地 Vite 代理和 Rust API 的 `btc`/`ethus` 模糊搜索均返回真實目錄數據。首輪聯網刷新確認 Binance 2873、Bitget 2035、Bybit 1383 條；不可達 Venue 保留舊快照並退避重試。
- Phase 17 完成：Adapter/控制 API/架構/集成/運維/測試文檔已同步；Archify standard deliver 9/9 通過（0 error、46 warning，SHA-256 `b7e4d86ee30e2021f1269c2525152eba3c43cc40358d7d8fa1998f65fa603262`），明暗主題全頁視覺檢查通過。
- 最終 `scripts/check.sh` 全部通過：workspace 307 passed、1 ignored（手工性能探針），format、Clippy 與完整架構一致性門禁均通過。
- Rust 主程序已用最新二進制重啓在 `127.0.0.1:8787`，Vite 保持在 `127.0.0.1:5173`；直連 `btc` 和經 PWA 代理的 `ethus` 模糊搜索均返回目錄 version 8 的真實匹配項。
- 用戶確認可以使用 arbitern 最新 0.0.80 代碼，並要求嚴謹完整移植。
- 已將 arbitern 0.0.80 確立爲唯一業務行爲基線，現有六邊形架構、逐 tick 驅動和 TTL-only 判定爲實現約束。
- 已確認當前 PairDefinition/PairStrategyWorker 的 entry/exit 簡化模型與 arbitern 0.0.80 不同，不能繼續作爲兼容實現。
- 已啓動 arbitern 0.0.80 schema、RPC、strategist、opportunity、ledger 的逐項證據提取與差異矩陣。
- 已複覈當前項目狀態、控制 API、策略消費文檔和代碼索引，確認錯誤語義跨 Domain、Port、Engine、SQLite、App/PWA 和架構文檔，必須做縱向替換而不是頁面字段修補。
- 已從 0.0.80 遷移和 strategist 主循環覈實單 expression 策略、內置策略 AST、活躍腿唯一性、目標名義到 quantity 的換算與 Adjustment 審計分流。
- 已覈對 0.0.80 Opportunity/Hedging/Episode 的 RPC 輸入面、指標/閾值表達式複用及最終術語遷移；下一步繼續恢復精確 schema 與 handler 校驗。
- 一次 SQL schema 檢索因 shell 反引號展開產生無害命令錯誤，已記錄並改用安全引用；沒有寫入或執行數據庫操作。
- 已恢復 0.0.80 最終 Hedging/Strategy/Metric/Threshold/Adjustment/Episode 的實際 schema 與 public DTO，確認 internal written notional 和 keyword 不屬於前端可編輯資源。
- 已逐行覈對 Hedging insert/update handler、策略參數關聯和 active-leg 衝突校驗；已糾正此前“insert 會同步驗證賬戶存在”的錯誤推斷。
- 已完成當前 Domain/Port/Engine/SQLite/App/PWA 依賴面索引；確認可在保留 TickStore/Watch/TTL 基礎設施的前提下替換業務模型，但 API 和持久化契約必須同步調整。
- 已恢復 0.0.80 Opportunity 候選生成、按 underlying/name 分組、filter/sort/metrics 計算和分頁排序語義。
- 已恢復 0.0.80 Executor 的 500ms 收斂、雙腿 prepare/place、5-tick 價格容忍，以及 Guardian/Episode 的創建、摺疊、空輪次刪除、Settling/Closed 對賬流程。
- 已新增 `docs/arbitern-0.0.80-parity.md`，固定證據邊界、概念所有權、表達式、內置策略、strategist、executor、episode 和完成判定；Phase 7 完成。
- 已從 arbitern 0.0.80 bundle 恢復日誌 schema、六級枚舉、5 秒/200 條批寫、30 天保留與 `(timestamp,id)` 複合遊標語義，並以 Domain → Port → SQLite Adapter → App runtime → 受保護 API → PWA 的縱向閉環移植。
- 日誌定向 Rust 測試與 PWA 生產構建通過；架構圖新增 Operator Log Runtime 與控制查詢流，Archify standard deliver 9/9 通過（0 error、119 warning，SHA-256 `086e18addb2700cc79ba7ad9937d7ccd7574919b6bb12b478112725cb03bee3a`），明暗主題視覺檢查通過。
- 最終 `scripts/check.sh` 全部通過：workspace 338 passed、1 ignored（手工性能探針），format、Clippy 與完整架構一致性門禁均通過；PWA `tsc -b && vite build` 同步通過。
- 已繼續從 arbitern 0.0.80 恢復 Episode/Fill/Funding 查詢 handler：Episode 的 search/statuses/hedging 與 `(openTime,id)` 遊標，以及腿級事實的 `(timestamp,leg,id)` 遊標均已落到 Domain、EpisodeStatePort、SQLite、控制 API 和 PWA；三個定向分頁測試及 PWA 構建通過。
- 已補齊 Adjustment 的 Hedging/Episode scope、`timestamp DESC,id ASC` 複合遊標和跨輪次時間邊界；PWA 的 Hedging 與 Episode 詳情均可逐頁加載更早調倉，定向 SQLite 測試通過。
- 已按 arbitern 0.0.80 `hedging.list/get` 與 `episode.latest` 證據補齊 Hedging 的 search/strategy/statuses 服務端篩選、LIKE 字面量轉義、`createdAt DESC,id ASC` 遊標、單行讀取和最新 Episode；同時撤銷此前人爲添加到 arbitern 通用分頁上的 100/200 查詢上限並對齊 `limit=0` 語義。
- 已按 `strategy.list` handler 補齊 any/builtin/custom 來源篩選、ID 升序遊標和實際 Hedging attached 計數；舊運行時全量讀取保留爲 Port 內部恢復路徑，瀏覽器 convenience client 改爲逐頁彙總。
- 最終 `scripts/check.sh` 全量通過：343 tests passed、1 ignored；`cargo fmt`、Clippy `-D warnings` 與架構 source/HTML/runtime contract 全部通過。PWA `tsc -b + vite build` 通過。
- 已糾正文檔中的“缺獨立統計 API”推斷：0.0.80 的 RPC handler 沒有該資源，遷移還明確放棄 strategy 歸因統計；不再把自造統計 read model 列爲 arbitern 必做項。

## 2026-08-18
- 已完整讀取 `planning-with-files` skill。
- 已讀取根項目狀態和 adapters 局部協作規則。
- 已確認現有工作樹含用戶修改 `AGENTS.md`，後續不觸碰該文件。
- 已創建持久任務計劃、發現與進度記錄。
- 已檢查 Account Domain/Ports/Supervisor/Mirror：確認需要擴展訂單生命週期與強平/ADL事件模型。
- 已確認 7 crate / 8 Venue 結構與 26 個產品級 REST 賬戶模塊。
- 已啓動只讀子任務盤點產品矩陣和精確修改面。
- 已查閱 Arbitern Tools 公開手冊和 Binance/OKX/Bybit/Bitget 官方私有流資料；未找到可訪問的 arbiternbot/referencetools Adapter 源碼，後續實現以官方協議爲權威並記錄這一限制。
- 子任務進一步定位到倉庫 `SourceCode/qqq-bot-analysis` 的 arbitern/arbitern 構建與分析資料；已更正“本機無參考”的初步結論並開始用於原因/生命週期覈對。
- 已新增賬戶訂單事件 Domain 與 AccountMirror 最新訂單狀態存儲；已開始 Bybit 四產品 private WS 會話/解析實現。
- 已完成 Binance 4、OKX 3、Bybit 4、Bitget 2、Gate 5、Gate CrossEx 4、Hyperliquid 2、Kraken 2，共 26 個產品級 `AccountEventStreamPort` 實現。
- 已加入訂單版本准入、`AccountUpdate` 發佈與 `AccountFact::Order` 轉發測試；Domain/Engine 定向測試通過。
- 七個 Adapter crate 全部包級測試通過；架構契約對 26 個產品類型逐一做編譯期 trait 斷言。
- 已合併更新項目狀態、賬戶契約、集成、測試、運維、安全和 Adapter 文檔，並保留並行工作樹中的 SQLite 賬本改動。
- Archify Architecture standard validate/deliver 通過（9/9，0 warning，artifact sha256 `a0b665a849cad7ae81a833d70d1254eb620c7d01f953eafdd9030dbcb6a89446`）；明暗主題全頁截圖均完成視覺檢查，未發現裁切、重疊或低對比問題。
- 已爲非 Binance/OKX 的私有 WS 握手補 15 秒超時與 shutdown 競態；Bitget 服務端拒絕消息改爲固定脫敏文本。
- AccountSupervisor 集成測試現同時投遞 Balance 與 PartiallyFilled Order，並驗證 Supervisor → Mirror 兩類狀態都落地。
- 最終 `scripts/check.sh` 全部通過：workspace 220 passed、1 ignored（手工性能探針），format/Clippy/架構確定性檢查均通過。

## 2026-08-21
- 已直接覈對 arbitern 0.0.80 `account.add` 及 Binance、Bybit、OKX、Bitget、Gate、Hyperliquid、Kraken 的 `create()` 路徑，並把本項目賬戶保存門禁改爲“發現身份與可用產品後保存”；逐產品快照和私有流同步移到保存後的賬戶運行時，不再因單個產品同步失敗回滾整個賬戶。
- 已統一修正各 Venue 的賬戶發現診斷與產品映射；Binance 不再把 IP、提現、劃轉或自造的 Cross Margin 探測當作保存硬門禁，Bybit 只按 `query-api` 權限發現 Futures/Spot，OKX 只按 `account/config`，Bitget、Gate、Hyperliquid、Kraken 對齊各自 arbitern 創建語義。
- arbitern 執行歷史遷移繼續推進：Bybit Futures/Spot 已按 V5 execution/transaction-log、七天窗口和遊標分頁實現成交/資金費讀取，並接入生產賬戶執行註冊表；`adapter-bybit` 編譯通過。
- 已開始 Gate 三產品與 Gate CrossEx 兩產品的 arbitern 歷史路徑逐塊定位；產品歸屬以 arbitern 最終註冊表及 enclosing create 塊爲準，避免把同形端點誤配到其他產品。
- Gate Futures/Spot/Stock 的 arbitern 歷史遷移完成並接入生產註冊表：合約成交與資金費、現貨 30 天分窗成交、股票開放訂單權威集加歷史訂單聚合均已實現；`adapter-gate` 編譯通過。
- Gate CrossEx Futures/Spot 的共享成交歷史與 Futures 資金費關聯邏輯完成並接入生產註冊表；至此 Gate 五個執行產品的歷史路徑均已按 arbitern 實現。
- Hyperliquid Futures/Spot 的 arbitern 歷史遷移完成：成交與資金費均使用滿頁遞歸分裂防漏數，查詢身份固定爲交易賬戶地址而非 API Wallet signer；兩產品已接入生產註冊表並通過編譯。
- 控制端賬戶創建/更新文案已區分“憑據與產品發現”和“保存後的市場同步”，賬戶狀態不再用公共行情元數據冒充私有賬戶權限結果。
- 全量 `scripts/check.sh` 通過：workspace 381 passed、1 ignored；format、Clippy `-D warnings`、架構 source/HTML/runtime contract 均通過。PWA `tsc -b && vite build` 通過。
- 架構影響判定爲 changed；Archify standard deliver 9/9 通過（0 error、120 個既有 warning，SHA-256 `6bd0430b5c23163e7a8a34770c2297a9b4c9f94b40c7b8900f0156c3eb3a4b83`），明暗主題視覺檢查通過。
- 已恢復 systemd 守護：Engine 與 PWA 均爲 active/running；Engine 設置 `CARGO_BUILD_JOBS=1`、MemoryHigh 1 GiB、MemoryMax 2 GiB、SwapMax 512 MiB。最終健康檢查顯示 3/3 賬戶運行時 running，常駐內存約 690 MiB、峯值約 1.0 GiB。
# 2026-08-21：arbitern 賬戶身份與 Aster 對齊（進行中）

- 賬戶庫 schema 升級爲 v3，拆分交易所 UID 與全局唯一 alias；舊 v1/v2 記錄標記爲待重新發現，啓動時走與新增賬戶相同的 Venue `create()` 鏈路並用真實 UID 重綁 AES-GCM AAD。
- Gate 標準賬戶與歷史 Gate CrossEx 同憑據記錄在 v2 遷移中合併；CrossEx 兩產品作爲 Gate 邏輯賬戶產品保存，運行時橋接到現有隔離協議 Adapter。
- 新增 Aster Adapter crate：arbitern EIP-712 簽名、地址派生、`/fapi/v3/balance` 保存診斷、Futures/Spot REST 快照、listenKey 私有流及主要 Balance/Position/Order/Fill 事件歸一化。
- Control API 暴露 arbitern 的 20 個賬戶產品；PWA 增加 Aster 單私鑰輸入並顯示交易所 UID/alias 分欄。
- 定向 Rust 測試目標已完成編譯；PWA 首次構建發現 `ArbiternPanels` Venue 標籤漏 Aster，已補齊，待複驗。

# 2026-08-21：arbitern 0.0.80 賬戶保存/初始化鏈路驗收完成

- arbitern 八 Venue 的賬戶身份發現、產品映射、UID/alias 分欄、Gate 五產品、Aster 兩產品、schema v3 加密保存與 20 產品運行時初始化已完成。
- 修復早期 v3 缺少 `identity_verified` 導致主程序退出的問題：缺字段按待重新發現讀取並自動規範化補寫，密文認證保持不變。
- 修復兼容記錄發現到既有 arbitern `(exchange account ID, Venue)` 主鍵時的啓動崩潰：重複記錄不創建運行時，API/PWA 明確標記 `pending_rediscovery`。
- PWA `tsc -b && vite build` 通過；最終 `scripts/check.sh` 全量通過，包含 workspace 測試、format、Clippy `-D warnings` 與架構 source/HTML/runtime contract。
- Archify standard 確定性檢查 9/9 通過、0 error、120 warning，artifact SHA-256 `ade9eae2d3b47ff91b5662304d0bf66d31d1c56f025e2768d851ae55fa0645a3`；明暗主題視覺檢查已完成。
- systemd Engine/PWA 均 active/running；`/api/v1/health` 返回 ok，賬戶管理/同步 ready，2 個有效賬戶運行時均 running。`/api/v1/account-routes` 實測 8 Venue / 20 條。

# 2026-08-22：arbitern 產品執行縱向遷移（進行中）

- Gate Futures 已按 arbitern 區分統一/標準賬戶，標準賬戶同時維護 leverage 與 risk limit；生產端口在首次賬戶快照後註冊。
- Gate CrossEx Futures 已補齊 arbitern position mode、risk-limit/leverage 與低於最小量的整倉關閉分支，並接入物理 GateCrossEx 兼容路由。
- OKX Swap 已補齊 arbitern `posMode`、張數風險檔位、cross leverage 與 base/contract 單位往返，並接入 PollOrder 成交確認。
- Bitget Futures 已替換原先寫死 v2/crossed 的實現：啓動時按 arbitern 識別 Classic/UTA；Classic 分別捕獲 USDT/USDC 產品的 posMode/marginMode，UTA 捕獲 holdMode/symbolConfigList；兩條路徑各自使用真實 tier、set-leverage、place 與 order-info/detail API。
- 定向驗證通過：Gate Futures 5 tests、Gate CrossEx Futures 4 tests、OKX Swap 3 tests、Bitget Futures 6 tests；各階段 `cargo check -p arb-engine` 通過。
- Binance Stock 已按 arbitern 0.0.80 補齊：產品創建前驗證 signed open-orders 並加載股票規則/交易日曆；下單執行 BUY_SELL、時段、延長時段碎股與同標的掛單門禁；請求固定映射爲 `LIMIT/DAY/USDC/MAIN/tokenize=false`；確認讀取最近 5 分鐘 history + open-orders。
- Engine 新增 Binance Stock 專用 `PollCancelThenPoll`：首輪最多 10 次、間隔 200ms；僅確認超時才撤單，撤單結果不阻斷第二輪 10 次確認；正成交量才提交樂觀倉位，零成交終態回滾。
- Binance Stock 已註冊生產 `AccountExecutionPorts`，由同一已驗證賬戶產品提供 prepare/place/recovery；至此 arbitern 20 個產品均有明確執行路由，11 個 Spot/Stock 使用顯式 no-op prepare，9 個 Futures 使用產品級 prepare。
- 定向驗證通過：`adapter-binance` 62 passed/1 ignored，`arb-engine-core order_confirmation` 4 passed，`cargo check -p arb-engine` 通過。
- `TradeFill` 已持久攜帶交易所執行原因；八 Venue 私有流複用現有 liquidation/ADL 解析，歷史重建不再依賴重啓即丟失的進程內 order-cause Map。workspace 生產編譯與 test `--no-run` 已通過。
- 新增賬戶產品級 `ExecutionHistoryResolverPort`，`AccountExecutionRegistry` 可按精確 AccountScope+MarketType 暴露同一產品的 History 能力；尚未實現 History 的路由明確返回 None，不會串用其他憑據。
- `EpisodeStatePort`/SQLite 新增原子 `finalize_episode`：只接受仍處 Settling 的相同 episode，在一個事務中替換 fills/fundings 並寫 Closed aggregate；新增替換舊投影的集成測試。
- Engine 新增 `EpisodeReconciler`：實現 10 秒終局等待、30 秒失敗退避、兩腿權威歷史 union、穩定排序、手續費/資金費 quote 換算、scale 回填、殘量末價 cash flow、不可變 Ledger 補寫，以及每小時一次、2 小時 overlap 的 Open funding 修復。當前定向編譯通過，下一步接入 20 產品 History Adapter 後啓用生產任務。
- 已完成 arbitern 20/20 產品 `ExecutionHistoryPort`：Binance 3、Bybit 2、Bitget 2、Gate 5（含 CrossEx 2）、OKX 2、Hyperliquid 2、Aster 2、Kraken 2；生產 registry 全部改爲 history-capable wrapper，舊無 history wrapper 已刪除。
- 已把 `EpisodeReconciler` 接入生產裝配：Settler 糾正爲 arbitern 2 秒週期；Settling 每 2 秒檢查並按 10 秒/30 秒語義終局；Open funding 啓動延遲 10 秒、每 60 秒調度且 Engine 小時門控。`cargo check -p arb-engine` 通過。
## 2026-08-22 — arbitern history migration: Binance complete

- Added arbitern-complete Binance history slicing: USDM uses 7-day windows and classic/portfolio-margin native endpoints; Spot uses 1-day windows; saturated 1000-row windows are recursively bisected.
- Added Binance Stock authoritative history reconstruction from open orders + paginated order history + paginated trade history, including completion checks, VWAP, stable aggregate identity, fee, and timestamp semantics.
- Registered all three Binance products with the account-scoped history resolver.
- Verified `cargo check -p adapter-binance` and `cargo check -p arb-engine`.

## 2026-08-22 — arbitern history migration: Aster and Bitget complete

- Added Aster Futures/Spot 7-day complete-window history on arbitern's native V3 endpoints.
- Added Bitget Futures Classic/UTA fill and funding history, including cursor pagination, fee aggregation, and liquidation/ADL causes.
- Corrected Bitget Spot from classic-only to arbitern account-mode initialization and added Classic/UTA execution recovery plus fill history.
- Registered Aster and Bitget products with the account-scoped history resolver.
- Verified `cargo check -p adapter-aster`, `cargo check -p adapter-bitget`, and `cargo check -p arb-engine`.

## 2026-08-22 — arbitern 0.0.80 固定版本完成性驗收

- 完成 Phase 39–43 強證據審計；`docs/arbitern-completion-audit.md` 的全部業務矩陣均爲 verified，並單列逐 Tick+TTL、無 Coin-M/inverse、中性 A/B、默認免配對等用戶批准差異。
- 修復 Gate CrossEx Opportunity 查詢與產品 ownership 使用不同 Venue 映射的問題，統一複用 `enabled_product_routes`；定向迴歸測試通過。
- 修復新增 AccountRisk 後兩條過時的 OKX 賬戶事件斷言；`adapter-okx` 31/31 通過。
- PWA `tsc -b && vite build` 通過（4565 modules）。最終 `scripts/check.sh` 完整通過：workspace tests、format、Clippy `-D warnings` 和 architecture source/HTML/runtime contract 均爲 0 失敗。
- 最終文檔/架構語義審計移除了錯誤的 PairStrategyWorker→PairTarget 持久化連線，固定監控只投影 A/B 毛價差；arbitern Formula Strategy→Hedging target→500ms Executor 與獨立 5 秒 Threshold Monitor 成爲唯一生產交易/通知路徑。
- 架構影響爲 changed。Archify standard deliver 9/9、0 error、143 個非阻斷密集拓撲 warning；artifact SHA-256 `4138dc11882912e304e5916b26abade91d82a268dd98395d5710d1154af66dd4`。明暗主題全頁視覺檢查通過，correction rounds 1。
- 最終 `scripts/check.sh` 再次完整通過：workspace tests/doc tests、format、Clippy `-D warnings`、architecture source/HTML/runtime contract 和 Archify 確定性重生成均爲 0 失敗。
- systemd 最終驗收：`arbitern-engine.service` 與 `arbitern-pwa.service` 都是 enabled、active/running；健康接口爲 ok/trading-ready，2/2 賬戶運行時 running，當前 4 個賬戶產品執行端口 ready。

## 2026-08-22 — 目標級完成聲明撤銷並重新審計

- 新增 Phase 44-48，把舊的 49 行完成性表降級爲待重新證明；從策略設定開始逐項覈對 arbitern 輸入、狀態、觸發、輸出、失敗與恢復。
- 首個確認偏差是 Executor 仍允許內部調用者傳入每腿滑點；已從 `LegPlanningInput` 和生產 HedgingRuntime 調用鏈移除該參數，五 tick 現在固定在執行核心，舊固定監控 DTO 的滑點只保留反序列化兼容。
- 第二個確認缺口是 arbitern 的 Strategy/Metric/Threshold 保存前試算 handler 在 Rust Control API 中完全缺失；已納入 Phase 46，不再用 Formula 單元測試冒充功能閉環。
- Phase 44 源碼級生命週期清單已完成；確認獨立 500ms Executor、Formula 資源公開語義、Episode 排序/退避/funding overlap 與恢復路徑等現存差異，Phase 45 轉入生產映射驗證。
- 已新增 Formula evaluate 三條後端路由，複用 PairCatalog/TickStore/AccountMirror；補入 arbitern 的腿/賬戶前置校驗、Metric 禁參數、Threshold 僅允許 #0、覆蓋變量和 first-occurrence 變量順序。Domain Formula 9/9、Executor 8/8、App 定向 Formula 測試通過。
## 2026-08-22 goal-level parity audit — legacy strategy removal

- Identified a live third strategy model: `POST /opportunities kind=strategy` persisted entry/exit thresholds and PairTarget beside arbitern Formula Strategy + Hedging.
- Narrowed the Opportunity API/PWA contract to monitoring only, stopped target projection/events, and made startup tombstone legacy PairDefinition Strategy rows.
- First verification: Rust check passed with three cleanup warnings; PWA build found one remaining `snapshot.hedges` reference to remove.
- One combined cleanup patch failed because the exact `parse_decimal_field` body differed from the assumed context; no part of that patch was applied. Switched to smaller exact patches after inspecting the local function.
- Application test compilation then reported 41 expected stale-test errors, all tied to the removed legacy Strategy/PairTarget DTO and projection. Production check remained green; converting these tests to migration-removal assertions next.
- Legacy strategy migration tests now pass; `arb-engine` completed 84/84 tests and the PWA production build passed (4,565 modules).
- Fixed active Hedging parameter validation to match arbitern Running/ReduceOnly semantics; SQLite 25/25 and app 84/84 tests pass.

## 2026-08-22 — Formula resource mutation parity

- Re-read arbitern 0.0.80 Formula resource schemas and dispatch helpers directly.
- Changed `ControlStatePort::update_strategy` to return arbitern's `paramsCleared` fact; SQLite returns its already-atomic parameter-surface comparison result.
- Changed Formula write responses to arbitern business shapes: strategy/metric insert `{id}`, strategy update `{paramsCleared}`, and metric update plus threshold insert/update return no content.
- Updated PWA API client types and void writes; the UI already refreshes lists after each mutation.
- Verified `cargo test -p arb-domain -p arb-ports -p adapter-sqlite -p arb-engine` (40 + 0 + 25 + 84 tests) and `npm run build` (4565 modules) pass.

## 2026-08-22 — Completion audit matrix started

- Added `docs/arbitern-completion-audit.md` as the requirement-by-requirement gate; it explicitly prevents a completion claim while any row is partial/missing/audit.
- Directly proved two major missing behaviors: arbitern Opportunity uses product-wide enabled-account ticker ingestion, and arbitern Hedging read models enrich public state with pair/position/metrics while hiding persistence/execution internals.

## 2026-08-22 — Fixed arbitern Hedging execution surface

- Removed per-leg slippage from Hedging create/update requests and PWA controls; both writes now return no content like arbitern.
- Removed execution settings from the update Port contract and normalized all inserted, updated, and legacy-loaded rows to arbitern's fixed five-tick default.
- Added the Engine number/null/error-string metric evaluator needed for the arbitern Hedging read model.
- Verified adapter-sqlite 25/25, arb-engine 84/84, the focused Engine metric test, and the PWA production build.

## 2026-08-22 — arbitern Hedging public read model

- Replaced raw persistence-row responses with `{hedging,long,short,metrics}` projections using PairCatalog, AccountMirror, TickStore, and the Engine Formula context.
- Added arbitern number/null/error-string metric evaluation, `{item:null}` missing-get semantics, and actual long/short position display in the PWA.
- Verified arb-engine-core 67/67, arb-engine 84/84, and PWA production build.

## 2026-08-22 — Strategist / Threshold / Episode direct parity fixes

- Re-read arbitern 0.0.80 Strategist (`90870..91040`), Executor (`88820..88998`) and Settler (`88998..89540`) directly and recorded exact branch/timing evidence.
- Removed per-market-tick unbounded threshold notification spawning. `HedgingRuntime` now owns one cancellable global 5-second Threshold Monitor, matching arbitern and decoupling network delivery from Tick-driven execution.
- Prevented an unsynchronized account mirror from being treated as an authoritative zero position during Episode closing; added a focused deterministic Engine test.
- Migrated background Open/Settling Episode scans from the 1,000-row compatibility list to complete cursor pagination.
- Made Hedging deletion idempotent like arbitern's void DELETE handler and added double-delete coverage.
- Verified arb-engine-core 68/68, the focused arb-engine Hedging runtime test, and adapter-sqlite 25/25.
## 2026-08-22 Hyperliquid arbitern 對齊

- 新增 arbitern 同構的 watched `l2Book fast=true` WebSocket，不再用 `recentTrades` 僞裝 LastPrice。
- watched REST 改爲按 DEX 批量 `allMids`（1 秒）與 `metaAndAssetCtxs`（30 秒）；產品慢車道爲 Last 5 秒、context 2 分鐘、BBO 5 分鐘均勻掃描併發 8。
- 永續目錄改爲 `perpDexs + allPerpMetas + perpConciseAnnotations + spot metadata`，支持命名 perp DEX、抵押/結算幣解析與 arbitern 的股票/指數/商品別名分類。
- 結算間隔/下一結算時間從 context 拆出，產品 5 秒、watched 1 秒重算。
- `cargo clippy -p adapter-hyperliquid -p adapter-polling --all-targets -- -D warnings` 通過；`cargo test -p adapter-hyperliquid -p adapter-polling`：33 個測試通過。

## 2026-08-22 Gate CrossEx arbitern 實時路徑

- 移除錯誤的簽名 `/crossex/market/tickers` 行情輪詢和舊 BBO 解析器，改爲 arbitern 的上游公開 ticker 路由加 CrossEx 公共 WS fallback scanner。
- 路由嚴格使用四段 CrossEx identity；僅轉發 arbitern 指定的非 BBO ticks，Ask/Bid 始終來自 watch/scan WS；無法路由項按 100 個一批、10 秒駐留掃描。
- 恢復 arbitern 穩定報價幣精確集合 `USDT/USDC/USD1/FDUSD/USDE/USD/U`，不再保留猜測的 `USDS`。
- `cargo clippy -p adapter-gate --all-targets -- -D warnings` 通過；`cargo test -p adapter-gate`：34 個測試通過。

## 2026-08-22 Gate Stock arbitern 公開行情路徑

- 四條全市場 `stock.tickers` 連接現按 arbitern 的 UTF-16 hash 分片並強制每片 1000 上限；目錄繼續完整分頁、每五分鐘原位刷新。
- 新增第五條 watched `stock.orderbooks` 連接；盤口更新嚴格按 arbitern 先 Ask、後 Bid 發佈，watched REST 盤口保持一秒且對全部 watched 幣對併發。
- 全市場 REST 盤口仍在一分鐘內均勻掃描、併發 16；目錄刷新失敗保留既有訂閱並上報，不再終止所有公開流。
- REST 與 WebSocket 盤口都嚴格按 arbitern 的 Ask→Bid 兩個單 Tick 幀發佈；CrossEx 可選小數同時接受字符串和 JSON number，不再靜默丟 Tick。
- `cargo clippy -p adapter-gate --all-targets -- -D warnings` 通過；`cargo test -p adapter-gate`：37 個測試通過。

## 2026-08-22 arbitern 賬戶風險與 Gate CrossEx 賬戶路徑

- Domain 新增顯式賬戶產品風險狀態；REST 快照和私有事件統一進入 `AccountMirror`，Formula 不再硬編碼 `accountLiqProbability = null`。
- Bybit、OKX、Hyperliquid、Kraken 及 Bitget 的 arbitern 風險來源已翻譯到統一狀態；無原生風險信號的產品仍顯式保留 `null`。
- Gate Futures/Spot 僅在 arbitern 指定的統一賬戶模式讀取 `total_maintenance_margin_rate`；Gate CrossEx 使用頂層 `maintenance_margin_rate`。
- 修正 Gate CrossEx `/crossex/accounts` 對象解析：Spot 直接按 `(exchange_type, coin)` 使用 `assets`，不再錯誤請求 `/crossex/positions`；私有 `asset` 更新也只修改匹配交易所的腿。
- 聯合測試通過：Gate 40/40、Hyperliquid 31/31、Domain 42/42、Engine Core 70/70。

## 2026-08-22 arbitern Stock 私有事實輪詢

- Binance Stock：接入 25 小時 order/trade history + active orders 的 3 秒輪詢，初始終態只做 seed，交易明細未覆蓋訂單累計成交量時不發佈。
- Gate Stock：接入 100 條 history + active orders 的 3 秒輪詢，按 symbol commission 計算費用，並修正 `time_done` 秒級單位。
- 兩條路徑均按 arbitern 保留最多 2000 個完成訂單並只發布一次 Fill；Fill ID 改爲 `orderId:terminalTimestampMillis`。
- 定向結果：Binance Stock 11/11、Gate Stock 9/9；`adapter-binance + adapter-gate + adapter-hyperliquid + arb-engine` 嚴格 Clippy 通過。

## 2026-08-22 — arbitern 獨立 500ms Executor

- 將倉位收斂從逐 Tick Strategist Worker 移出，新增一個進程級、可取消、missed-tick=Skip 的 500ms Executor，與 arbitern 0.0.80 生命週期一致。
- Executor 每輪重新掃描所有活動 Hedging，併發且逐 Hedging 隔離失敗；Running 可開/減倉，ReduceOnly 只允許減倉，Disabled 不執行。
- 修復所有真實下單都會觸發的 client order id 超長故障，改用 arbitern 同形的 22 位緊湊 UUID 隨機段。
- `cargo check -p arb-engine` 已通過；Hedging runtime 兩項定向測試通過。定時測試閾值已提高爲至少跨過一個真實 500ms 週期，待再次複驗。

## 2026-08-22 — arbitern Formula 腿 DTO 與恢復語義複覈

- Formula evaluate 的公共腿參數已改爲 arbitern `{market,pair,account?}`，逐一映射固定版本的 20 個 market ID；舊 `{venue,market_type,instrument}` 形狀有迴歸證明會被拒絕。
- Domain 空字符串資源字段/有符號 Hedging quantity、Guardian 多匹配選第一條、Formula 20 產品與腿 DTO 四組定向測試全部通過；`cargo check -p arb-engine` 通過。
- Episode 缺失 closeTime 的失敗路徑已抽取生產共用的 30 秒退避判定並補邊界測試；全局 funding watermark、隨機 UUID Episode ID、原生 fill/payment ID 排序及公開 Episode/Hedging 事件 DTO 已完成前序收口。
- 啓動恢復審計確認 arbitern 只以交易所權威快照初始化賬戶，通用產品不重放本地未決訂單；Stock seed 與 Episode 定時歷史補拉是兩個獨立特例。後續審計文檔將據此刪除對未裝配 `recover_account` 的錯誤生產完成聲明。
# 2026-08-23 — arbitern 0.0.80 百分百業務語義對齊完成

- 目標級續審發現並修復 Formula resource mutation wire 誤判：arbitern 內部函數會生成 id/參數清理結果，但 Strategy/Metric/Threshold 公開 handlers 全部 `asVoid`；Rust API 和 PWA client 已改爲 void，審計證據同時更新。
- Phase 45–48 完成；`docs/arbitern-completion-audit.md` 的最終契約複覈與業務驗收矩陣全部爲 `verified`。結論邊界是固定 arbitern 0.0.80 可觀察業務語義，並保留五項用戶批准差異。
- 八 Venue 的 arbitern 錢包發現與權益路徑全部實現並裝配。`POST /api/v1/accounts` 按錢包併發執行獨立 5 秒探測、失敗返回 `equity:null`；嚴格 `POST /api/v1/accounts/equity` 只讀 Ready 運行時且要求所有錢包成功；衝突與併發 insert race 語義已對齊。
- 最終 wire/account 阻斷契約全部修復或完成源碼級誤判糾正：opaque cursor、毫秒時間、數組 query、專用 DTO、numeric Decimal、Metric step、Formula mutation void、16 metric 上限、Strategy ID 順序、Hedging 參數、Fill、Formula evaluate、Adjustment 路由和 typed errors。
- 最終 `scripts/check.sh` 完整通過：workspace 524 passed、1 ignored（手工 Binance 基準）、0 failed；format、Clippy `-D warnings`、架構 source/HTML/runtime contract 與確定性重生成均通過。PWA `tsc -b && vite build` 通過（4565 modules）。
- 架構影響爲 changed。Archify standard deliver 9/9、0 error、143 個既有非阻斷佈局 warning；artifact SHA-256 `b9e45255b76a015e3250e4dac517e37cc79bb7fb43e9bd4434ea1b1230bd0553`。明暗主題 1920×1080 視覺檢查通過。
- systemd 最終狀態：`arbitern-engine.service` 與 `arbitern-pwa.service` 均 enabled、active；Engine `127.0.0.1:8787`、PWA `127.0.0.1:59137` 可訪問。資源保護爲 `CARGO_BUILD_JOBS=1`、`MemoryHigh=1536M`、`MemoryMax=2G`、`MemorySwapMax=512M`。
