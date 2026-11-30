# arbitern 0.0.80 界面與控制功能映射

## 證據邊界

本文以固定源碼 `SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js` 爲業務行爲證據，SHA-256 爲 `1ceb83b1e00d798110b54f16625fcb44110413831353b00b5ff27b4a219d0cdb`。它是 Bun bundle，可驗證 RPC schema、handler、SQLite 與運行循環，但不能冒充原始 TypeScript 或像素級設計稿。除非 bundle 中還能定位到明確前端 consumer，單憑後端字段存在不能推導 arbitern 界面一定有對應選擇器、編輯器、診斷面板或 revision 控件；本表不再把這類猜測寫成 UI 缺口。

本項目不復制 arbitern 的模塊佈局：arbitern 定義業務行爲，arbitern 的 Domain → Ports → Engine/Adapters → Apps 六邊形依賴保持不變。逐 tick 驅動、兩腿 TTL-only、arbitern Hedging 固定每腿 5 tick、手續費成交後展示是本項目已確認約束。

## 功能清單與當前狀態

| 功能組 | arbitern 0.0.80 可驗證能力 | 當前實現 | 明確剩餘項 |
|---|---|---|---|
| 配對與會話 | 啓動碼/二維碼、當前會話、登出、配對/解除配對、會話列表與撤銷 | 本項目已按產品要求完整刪除 PWA 入口、控制 API、Engine/Port/Domain 與 SQLite 新建 schema；debug/release 都固定 loopback 本機直入 | 這是明確批准的項目差異，不作爲待補缺口；舊數據庫可能保留未使用的遺留表 |
| 訪問令牌 | `arbitern_` token、明文只顯示一次、列表/改名/撤銷、lastUsed 節流 | API/PWA/SQLite/Engine 已接；SQLite 只存 SHA-256 摘要，每分鐘最多更新一次使用時間 | 無外部憑據依賴；仍需部署級審計策略 |
| 市場與機會 | 按賬戶啓用市場和 pair catalog 派生機會；name/id 搜索、篩選/排序/分頁、實時 ticker、K 線和歷史費率 | arbitern 八個邏輯 Venue、9 個物理 catalog 源的 name/native instrument 模糊搜索、穩定分頁、動態訂閱和控制 API metric/sort/filter 查詢仍保留；PWA 監控欄只顯示手動創建或配置恢復的逐 tick BBO 監控，不調用或展示派生候選 | 固定 bundle 只證明相應後端 handler，不據此聲稱 arbitern 前端必須展示候選區域、metric/threshold 選擇器或完整 K 線/費率查詢面板 |
| 賬戶與持倉 | 賬戶增刪改查、驗證、disabled/enabledMarkets、equity、非零倉位與實時事實 | arbitern 8 Venue 的 `create()` 身份/產品發現、交易所 UID 與全局唯一 alias 分欄、AES-GCM 保存、20 產品運行時快照、PUT/DELETE、AccountMirror 倉位/餘額/賬戶風險/訂單已接；Gate 五產品歸屬單一邏輯賬戶，Aster 私鑰派生 UID 與 Futures/Spot 已接；Binance/Gate Stock 已接 3 秒終態成交輪詢 | 真實賬戶聯網可用性取決於交易所權限、餘額、IP/網絡和服務狀態；界面保留逐產品診斷 |
| Hedging / 對沖 | 列表/詳情/創建/更新/刪除，long/short/scale/quantity/status/strategy/params，Adjustment | Domain/Port/SQLite/API/PWA、逐 Tick Strategist、共享內存目標與賬戶綁定 Executor 已接；僅 running 計算目標，正常交易要求兩腿平衡並嚴格雙腿提交，不平衡由 150ms 補倉器單腿修復。歷史 Adjustment 仍可查，但逐 Tick Formula 更新不新增 Adjustment。PWA 添加頁不預設第一腿方向：先按 A/B 錄入，再由用戶選擇 A 腿買入或賣出並映射到 arbitern long/short；新建固定 `scale=1`，兩腿絕對目標量一致 | 固定 bundle 沒有提供可據以要求“逐腿 prepare/place/確認診斷面板”的前端證據；不把它列爲對齊缺口 |
| Episode / 賬本 | Episode 搜索/status/hedging 篩選、`(openTime,id)` 遊標；fills/fundings 使用 `(timestamp,leg,id)`；Adjustment 使用 `(timestamp,id)` 並支持 Hedging/Episode 時間範圍；詳情/latest、最終歷史對賬 | durable fact → Episode fold、Open→Settling、服務端篩選/複合遊標和 PWA 記錄已接；Open funding 小時補拉、Settling 兩腿權威歷史和 Closed 原子重建均已裝配 | 真實歷史端點聯網結果取決於賬戶權限與交易所服務 |
| Strategy 資源 | builtin/custom、新增/編輯/刪除、恢復內置、參數槽和公式；來源篩選、ID 遊標和 attached 引用數 | Domain AST、SQLite、API、PWA CRUD/恢復已接；服務端 source/cursor/attached read model 已接 | fixed bundle 可證明後端 source/cursor/attached，不足以證明 arbitern 前端必須直接展示這些字段或 revision 控件 |
| Metric 資源 | 名稱、短名、說明、公式、維度；新增/編輯/刪除/恢復 | Domain AST、SQLite、API、PWA CRUD/恢復已接；通用 Opportunity 查詢支持 metrics/sort/filter | fixed bundle 不足以證明 arbitern 前端存在通用查詢表達式編輯器；不把它列爲遷移缺口 |
| Threshold 資源 | 布爾公式、參數、`notify`、新增/編輯/刪除/恢復 | Domain AST、SQLite、API、PWA CRUD/恢復已接；獨立全局 Threshold Monitor 每 5 秒掃描 | 無 |
| 通知 | Lark/Bark/Telegram；增刪改、禁用、測試、cooldown；閾值命中投遞 | 三渠道 Adapter、API/PWA、併發投遞、完整消息冷卻鍵和 arbitern 四行閾值消息已接 | 真實 webhook/token 聯調按用戶要求跳過；通知配置當前以明文 JSON 存 SQLite |
| 統計 | 0.0.80 可見界面入口，但已覈對的 RPC schema/handler 未出現獨立統計資源；遷移註釋還明確放棄 fills/fundings 的 strategy 歸因統計 | PWA 僅從明確已讀取的事實生成有限計數，不推導收益 | 在發現直接 RPC/計算證據前，不自行發明持久統計 read model/API |
| 日誌與診斷 | 六級日誌、按級別篩選、按時間/id 倒序遊標分頁、5 秒/200 條批寫、30 天清理；參考實現另含會話安全操作 | Domain/Port/SQLite/App runtime/API/PWA 已接日誌；按本項目要求改爲只保留 3 天，會話安全操作隨配對功能一併刪除 | 外部日誌採集/SLO 尚未定義 |
| 數據導入/導出 | 當前 bundle 能確認 SQLite 客戶端內部 export，但尚未定位到 operator RPC/界面的完整業務導入導出契約 | 本項目可下載不含密鑰的當前瀏覽器控制快照 JSON | 不把“全量導入/導出”冒充爲已確認的 arbitern 對等項；補到直接 handler 證據後再定義 |

## 關鍵行爲翻譯

- arbitern Opportunity 不保存用戶名稱；本項目添加監控同樣由服務端生成內部 ID，界面只選擇 A/B 市場和幣種。
- 添加監控讀取公共 PairCatalog 的 Venue/產品市場路由和幣對緩存，不以已驗證交易賬戶爲前置條件；賬戶只在需要綁定執行身份的 Hedging 中使用。
- arbitern Hedging 存儲契約仍使用 long/short；PWA 爲避免把錄入順序誤當方向，先以 A/B 收集兩腿，並要求使用者明確選擇 A 腿方向後再映射。PWA 新建策略固定 `scale=1`，因此兩腿絕對目標數量相同；舊記錄仍按其原始 scale 讀取。
- arbitern Opportunity 本身是派生查詢結果，沒有可驗證的保存/刪除資源契約；本項目對 `strategy.json` 和舊 PairDefinition 兼容監控提供確認刪除、Worker 取消與 SQLite tombstone，並明確標爲項目特有行爲。
- arbitern strategist 每 1000ms、threshold notifier 每 5 秒掃描；本項目只把 strategist 翻譯爲任一腿 tick 喚醒、讀取兩腿 TTL 有效快照並按版本組合去重，Threshold Monitor 仍保持獨立 5 秒掃描。業務公式不變。
- Threshold 通知只使用 `notify` 作爲 `#0` 評估值；命中後輸出“閾值名 / 多腿 / 空腿 / 參數值”四行。它不改變毛價差、策略閾值或滑點。
- 滑點屬於 IOC 執行，arbitern Hedging 固定每腿 5 tick；機會監控不配置滑點。手續費由用戶預留在閾值，成交後才從實際 Fill/Fee 展示。
- 瀏覽器不讀取 SQLite 和 Store，不回讀賬戶 Secret、通知渠道祕密或令牌摘要；所有能力通過控制 API 的顯式 DTO 映射。

## 完成原則

1. 有真實 API 的頁面必須覆蓋加載、空、錯誤、刷新及成功狀態。
2. 只有 arbitern 證據但後端尚未完成的功能必須明確標出，不提供誤導性的保存、下單或成功提示。
3. 真實交易動作只允許由已裝配的 Hedging 目標、賬戶事實、產品 prepare/確認/恢復、冪等賬本與審計鏈觸發，不提供繞過這些邊界的直接下單入口。
4. 導出不得包含賬戶密鑰、通知祕密、Cookie/token、交易所私有載荷或內部錯誤正文。
