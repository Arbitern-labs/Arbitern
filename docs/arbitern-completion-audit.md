# arbitern 0.0.80 完成性審計

最後覈對：2026-08-23（完成）。

本文驗收的是 arbitern 0.0.80 **固定版本可觀察業務語義**。權威輸入爲
`SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js`
（SHA-256 `1ceb83b1e00d798110b54f16625fcb44110413831353b00b5ff27b4a219d0cdb`）。

`verified` 表示同時具備 arbitern 直接證據、Rust 對應實現、生產裝配和確定性測試。
2026-08-23 的源碼級複覈發現並關閉了舊版“完成”結論中的遺漏。本頁是最終驗收賬本；
`verified` 表示該行已經同時取得 arbitern 直接證據、Rust 生產實現、裝配和確定性測試。

## 2026-08-23 契約複覈

| 項目 | arbitern 直接證據 | Rust 實現與驗證結論 | 狀態 |
|---|---|---|---|
| Account add/equity | 88068–88110；各 Venue create/equity | 八 Venue 按 arbitern 錢包拓撲發現；創建時各錢包併發、獨立 5 秒探測，失敗寫 `equity:null`；嚴格權益查詢只使用 Ready 運行時且任一錢包失敗即失敗；衝突和 insert race 返回語義已固定。 | verified |
| List cursor | 56762–56788，56905–56952 | 公共列表統一使用 URL-safe Base64 opaque cursor；編碼、解碼、非法值及複合遊標均有迴歸測試。 | verified |
| Public time | 46711–46718，48023–48093，78946–78950 | Episode/Fill/Funding 和 Formula `time.now` 均在公開邊界輸出整數毫秒；內部納秒不外泄。 | verified |
| Query arrays | 56905–56926 | Hedging/Episode 的 `statuses`、`metrics` 按 arbitern raw query 數組解析，數組形態有路由測試。 | verified |
| Public DTO topology | 47409–47412，47889–48065，55335–55339 | Hedging/Episode/W9 使用獨立 arbitern 公共 DTO 和 camelCase 投影，不直接複用持久化/Domain 結構。 | verified |
| Numeric Decimal | 47309–47325，47889–48202 | arbitern 公共十進制字段序列化爲 JSON number；非有限值在邊界受控失敗。 | verified |
| Metric step | 47455–47460，48096–48103，57071–57090 | `MetricDimension.step` 已貫通 Domain、SQLite、API 和恢復路徑。 | verified |
| Formula resource mutation wire | 79023–79118，88421–88473 | Strategy/Metric/Threshold 的內部函數可返回 `{id}` / `{paramsCleared}`，但 arbitern 公開 handlers 全部用 `asVoid` 隱藏；Rust API 與 PWA client 的對應 writes 同樣全部爲 void。 | verified |
| Hedging metric limit | 56779–56781，56905–56913 | 公共請求上限固定爲 16，並有邊界測試。 | verified |
| Strategy order | 88378–88405 | 二次直接覈對確認 arbitern 明確 `orderBy asc(strategy.id)`；Rust SQLite 同爲 `ORDER BY s.id ASC`。舊審計中的 rowid 判斷是誤判。 | verified |
| Hedging params | 87565–87588 | 只校驗參數槽數量和 null，不額外執行 Strategy min/max 門禁。 | verified |
| Fill DTO/reason | 46767–46773，48080–48090 | reason 枚舉、必填 `fee`/`feeAsset` 和公開字段形狀均已對齊。 | verified |
| Fee / profit accounting | 86895–86939，89233–89275 | 實時與歷史 fee 統一成收費負、返傭正；quote fee 不重複進入 cashflow，base fee 修正現金流/數量；PWA 按 `cashFlow + basisNotional + fee + funding` 的空值傳播規則顯示單腿已實現值和輪次淨收益。 | verified |
| Dynamic target settlement | 89011–89525 | Settler 優先讀取 RuntimeHedgingStore 的逐 Tick Formula 目標，啓動恢復前纔回退持久配置，避免用陳舊 SQLite quantity 關閉或阻塞 Episode。 | verified |
| Account reconcile and health | 82686–86769 | 常規產品快照 30 秒、Hyperliquid 關鍵賬戶狀態 5 秒；拒單/Indeterminate 即時請求額外 REST reconcile；過期賬戶事實只阻止擴倉，減倉保持可執行。 | verified with intentional safety gate |
| Formula evaluate wire | 47325，56792–56799，56865–56888 | 覆蓋變量只接受 finite JSON number，`scale` 必填；字符串數值和缺失 scale 均被拒絕。 | verified |
| Formula evaluate context/provenance | 55335–55339，56448–56482，56823–56830，78918–78960 | override 接受 `null` 或 finite number，拒絕未知/參數 key；缺 side leg/account/pair 有 typed error；結果返回每個變量的 value 與 `overridden` provenance，受控求值錯誤以 DTO 值表達。 | verified |
| Adjustment routes | 56951–56952，88360–88376 | 兩條 arbitern 嵌套 Adjustment 路由均已實現並測試，不再用單一 query 路由替代。 | verified |
| Typed errors | 56669–56688，57025–57116 | arbitern `{id}`、`{long,short}`、`{reason}` 等錯誤 details 已保留，路由測試驗證結構。 | verified |
| Missing-resource handler semantics | 88238–88376 | get/latest 對缺失資源返回 arbitern 的 `null`，冪等 delete 不臆造 not-found，嵌套 Adjustment 路由保持各自缺失語義；路由測試固定。 | verified |
| Exchange Fill/Alert streams | 48080–48091，55297–55298，56705–56706，79347–79371，88224–88225 | 每筆實時 Fill 在 durable projection 前進入無界 Hub；Alert 階段僅 strategy/book/prepare/place，並按 `(leg,stage)` 5 秒冷卻；兩個 arbitern DTO WebSocket 已裝配並測試。 | verified |
| Guardian duplicate/late fill | 86996–87084，87342–87351 | 實時主 Fill 重複按 arbitern 記錄爲隔離錯誤但仍發佈全局流；無活躍 Hedging 仍歸檔；關閉水位後的遲到 Fill 歸檔但不新建 Episode；確定性測試覆蓋。 | verified |
| Worker supervision | 64986–65001 | Settler、Funder、Strategist、Executor、Threshold 與行情 scope 循環的未處理異常統一按 1/2/4…30 秒退避，成功運行後重置並支持取消；執行器不再逐 Hedging 吞掉未處理錯誤。 | verified |
| Watched ownership | 79370–79472，88702–88725 | 1 秒 watched scope = active Hedging + PairDefinition/監控；完整替換與最後 owner 退訂有迴歸測試。原參考實現的 product scope 已按產品決策取消。 | intentional divergence |
| Formula provenance / Threshold skip | 90919–90980 及 Formula context/threshold loop | strategist 只在 null/negative 結果發 long-leg strategy alert；受控錯誤保持目標；Threshold 不按 Hedging status 過濾，缺 param/no-data/無效表達式跳過當前項而不停止循環。 | verified |
| Settler/Funder blocker | 89011–89525 | 缺賬戶產品、pair/quote rate、scale 或 residual final price 時 Episode 保持 Settling 並按 30 秒重試；Funder 單腿失敗只記錄該腿且小時 gate 仍推進，不阻塞其他 Episode/腿。 | verified |

## 驗收矩陣

| 階段 | arbitern 直接證據 | Rust 歸屬 | 狀態 | 驗收結論 |
|---|---|---|---|---|
| Formula Strategy CRUD | 78964–79023, 88378–88424 | Domain / ControlStatePort / SQLite / Control API | verified | 參數槽、內置保護、綁定參數清理、公開 mutation void 響應和恢復路徑均有路由及存儲測試。 |
| Metric / Threshold CRUD | 79023–79118, 88425–88474 | Domain / ControlStatePort / SQLite / Control API | verified | 校驗、內置保護、全部公開 mutation void、篩選和恢復均按固定 handler 契約實現。 |
| Formula 語法與求值 | 47790–47935 | Domain Formula AST / Engine context | verified | 10 類輸入、函數/運算、null、short scale、短路和受控數值錯誤均有確定性測試。 |
| Hedging insert/update/delete | 57010–57045, 87576–87610, 88250–88313 | Domain / ControlStatePort / SQLite / Control API | verified | 字段不可變、活躍腿唯一、參數完整性、冪等刪除、固定 5 tick 執行語義已固定。 |
| Hedging list/get read model | 55339, 87534–87576, 88226–88249 | App projection / Catalog / Mirror / Ticks | verified | 返回 `{hedging,long,short,metrics}`；倉位、賬戶級爆倉概率、number/null/error metric 均來自權威 Store/Mirror。 |
| Adjustment | 46790 附近, 78770–78845 | Domain / ControlStatePort / SQLite / Control API | intentional divergence | 歷史 Adjustment 的讀取、刪除 Hedging 後事實保留、複合遊標及 Episode 時間窗仍保留；本項目強制 Tick→place 純內存，Formula 動態目標不再逐 Tick 寫 Adjustment。 |
| Opportunity 枚舉與查詢 | 56850–56872, 87615–87765, 87997–88031 | PairCatalog / TickStore / Opportunity / Control API | intentional divergence | 查詢保持純讀，只對當前明確訂閱且仍新鮮的 TickStore 快照求值；不再從啓用賬戶產品與全市場 ticker 派生候選。 |
| 產品級行情生命週期 | 79370–79472，88702–88725 | Adapters / SubscriptionRegistry / App lifecycle | intentional divergence | 經產品決策取消 product scope、全市場 bulk/掃描與賬戶/Episode 行情 owner；只保留 configured/watched 精確 instrument 生命週期。 |
| Strategist | 90870–91040；55968, 57176–57209 | HedgingRuntime / hedging_strategy | intentional divergence | Running、公式 number/null/error、共同 lot、min-notional、10 quote/1% drift 與賬戶風險語義保留；Formula 在控制同步時預編譯，目標原子更新共享內存且不寫 Adjustment，以滿足本項目 Tick→place 熱路徑合同。 |
| Executor 通用計劃 | 80365 附近及各產品 place | position_convergence / pair_execution / hedging_runtime / repair_runtime | intentional divergence | 產品 lot/tick、reduce-only、min-notional 與正成交確認保留；調度改爲平衡 Tick 嚴格雙腿交易和持鎖 150ms 單腿補倉，已覆蓋共享腿衝突、prepare 失敗、單 Ready 抑制、缺失腿修復和權威平衡釋放。 |
| 20 產品 prepare/place/confirm/recovery | 詳見 `arbitern-execution-matrix.md` | AccountExecutionRegistry / adapters | verified | 8 個邏輯 Venue、20 個產品均以精確賬戶產品路由註冊；prepare、字段、submit、identity-bound pending、query/cancel 與限次恢復均有協議夾具測試。arbitern 三種終態確認只保留爲參考 bundle 語義。 |
| Ledger / Fill / Fee / Funding | 86880–87210，86996–87084，87342–87351 及產品 history | ExchangeEventHub / LedgerService / SQLite / adapters | verified | 實時 Fill 先發全局流，再與 20/20 歷史路徑進入 append-only 事實賬本；實時 duplicate、無 Hedging、關閉水位後遲到 Fill 的隔離/歸檔語義，費用、資金費、穩定原生 ID 和分頁完整性均已固定。 |
| Liquidation / ADL Guardian | 88998–89540 鄰近 Guardian 路徑 | EpisodeProjector / forced reduction | verified | 八 Venue 原因映射進入統一事實；強制減倉冪等降低目標、清空 written notional 並切換 reduce-only。 |
| Episode lifecycle | 88998–89540 | EpisodeProjector / Settler / Reconciler / SQLite | verified | Open→Settling→Closed、2s 掃描、5s dust、10s 終局等待、30s 失敗退避、60s funding 調度與小時門控均已裝配並測試。 |
| Account create/init/update/delete | 各 Venue create + 879xx handlers | AccountStore / Verifier / Runtime / adapters | verified | 8 Venue/20 產品按 arbitern 身份、賬戶模式、權限和產品發現保存；UID/alias 分離、Gate 五產品、Aster、禁用、遷移與錯誤分類均已固定。 |
| Operator notification/token/session/log | 48123+, 52750+, 52950+, 78940+ | Domain / Engine / SQLite / API / PWA | verified | Lark/Bark/Telegram、`arbitern_` token 和六級日誌行爲已實現；配對/會話已按產品要求從各層刪除並固定 loopback 本機直入。 |
| Restart / convergence | 64986–65001，79370+，88998+ | main lifecycle / worker supervision / runtimes / persistence | verified | 賬戶、Hedging、目標、Intent、賬本與 Episode 有恢復路徑；運行時必須重新取得權威快照後才註冊執行能力，不繼承陳舊“正常”；後臺 Worker 失敗由共同 supervisor 重啓。 |

## 用戶批准且保留的差異

以下差異不是未完成項，而是用戶明確要求的本項目邊界：

1. Strategist 使用逐個已提交 Tick 喚醒、同版本組合去重和兩腿各自 2 秒 TTL；不照搬 arbitern 的 1 秒掃描，也不新增跨腿 `max_skew`。
2. 所有交易所暫不接入 Coin-M/inverse；舊枚舉僅用於兼容讀取，不能啓動對應行情、賬戶或執行路徑。
3. PWA 錄入時以中性 A/B 表示先後順序，由用戶選擇 A 腿方向；不預設第一腿是 long 或 short。當前 UI 固定 `scale=1` 並只錄入一個兩腿絕對值一致的目標數量。
4. 頂部全局搜索已移除；PWA 配對碼、瀏覽器會話和 Auth Gate 也已完整刪除，debug/release 均固定 loopback 本機直入。
5. 舊固定監控 DTO 的滑點字段只保留反序列化兼容，不能產生交易目標；實際 Hedging 默認每腿 5 tick，只有用戶啓用高級滑點後才使用獨立保存的自定義值。

實現組織繼續遵守本項目六邊形架構與 Tick/Store/Port 所有權；這是代碼邊界而非新的
業務語義，不復制 arbitern 把協議、緩存、策略和下單混在同一對象中的組織方式。

## 結論邊界

在本文限定的遷移範圍內，固定 arbitern 0.0.80 從 Strategy 設置、行情所有權、逐腿目標、
下單收斂、Fill/Alert、Guardian、賬本到 Episode 恢復的可觀察業務語義已經 100% 對齊。
20 產品逐項證據見[執行矩陣](./arbitern-execution-matrix.md)；只有上節列出的用戶批准差異、
MCP 和登錄驗證碼不屬於本結論範圍。實現組織仍保持本項目六邊形架構，不把 arbitern 的
協議、緩存、策略和下單混合對象原樣複製進 Rust。

真實賬戶下單、交易所當前公網協議漂移、地區網絡/代理、API Key 權限、餘額及交易時段仍必須按賬戶和產品單獨做受控聯網煙測；聯網失敗只能說明當前外部運行條件，不反向證明或否定固定版本遷移本身。

最終驗證基線（2026-08-23）：`scripts/check.sh` 完整通過，workspace 測試 0 failed，
1 個需真實 Binance 環境的手工延遲基準 ignored，格式與 Clippy 通過；PWA 生產構建
通過；架構運行時契約 14/14、Archify 確定性校驗 9/9 通過，明暗主題視覺檢查通過；
systemd 前後端服務均爲 active、0 次重啓，loopback `8787` 與 `59137` 均返回 HTTP 200。
