# 交易所連接 Adapter 檢查（2026-09-13）

本次檢查覆蓋八個賬戶 Venue、九個物理公共協議源、22 條生產行情路由。使用生產 Adapter 工廠、脫敏協議測試、本地 WS/阻塞請求故障注入和只讀聯網查詢；未啓用策略、下單、設置槓桿或改寫賬戶，未部署或重啓生產服務。

## 確認的問題與修復範圍

| 根因 | 實際檢查及修復 |
|---|---|
| `select!` 分支內繼續等待隊列/網絡，停止信號不能打斷 | 公共 Binance Spot/Cross Margin/USDⓈ-M 共用會話、Binance Stock、Aster Futures/Spot、OKX Swap、Hyperliquid Futures/Spot 用整個會話的取消邊界覆蓋發送與背壓；同類共享公共 WS 原有取消保護保留。滿隊列本地迴歸覆蓋上述 9 個產品，取消不覆蓋舊幀。 |
| 私有控制消息寫入沒有截止時間，分支內認證/事件投遞可能延遲退出 | 八個 Venue 統一複用 `adapter_polling::websocket::send`，單次寫入最多 10 秒；缺少外層取消的會話補齊取消邊界，退出 Close 最多 1 秒。Binance 已有的細粒度取消保留。各產品仍獨立持有 socket 和運行狀態。 |
| 只發送心跳，未檢測入站靜默 | Bybit、Bitget、Gate（含 CrossEx）、Hyperliquid、Aster、Kraken 私有流補 45 秒入站 idle；Aster/Kraken 每 20 秒發控制 Ping。Binance 私有流用 600 秒 idle，避免正常稀疏服務端 Ping 被誤判；OKX 保留原 20 秒 idle + 5 秒 pong 策略。公共 Hyperliquid/Binance Stock 補可取消連接與 45 秒 idle。發送心跳不重置入站計時。 |
| Aster 私有控制幀被當作賬戶 JSON | 顯式處理 Ping/Pong/Close，Ping 回 Pong；連接增加超時與取消。Futures/Spot 複用同一修復。 |
| Bybit 私有訂閱拒絕被忽略 | `subscribe` 的 `success=false` 返回脫敏錯誤，由既有 Supervisor 重連；Futures/Spot 共用。 |
| Kraken Spot heartbeat 被當成缺少 data 的賬戶消息，訂閱失敗未返回錯誤 | 只對 balances/executions 解碼賬戶數組；Spot/Futures 的顯式 success=false 或 error/alert 均返回脫敏錯誤。公共 Kraken heartbeat 已有忽略規則；其餘私有流檢查了控制消息與數據的分流。 |
| Binance Cross Margin 利率輪詢分支內 HTTP/寫入無取消 | 整段輪詢增加取消邊界，保留現有利率、watch 和緩存語義。其他公共 REST 路徑已沿 `run_poll_jobs` 或 `poll_instrument` 取消，無需重複修復。 |

賬戶 REST 快照、下單、撤單和歷史接口的既有測試隨 workspace 執行；本輪沒有逐端點重新審計這些協議的全部業務語義。檢查中未發現另一個獨立於行情/賬戶模塊的 WS 連接入口。

Kraken heartbeat 僅含 channel、無 data 的協議依據：[官方 heartbeat 文檔](https://docs.kraken.com/exchange/api-reference/spot-websocket-v2/heartbeat)。

## 聯網結果與限制

第一輪生產路由煙測：16/22 路完成 REST 快照、完整四字段 BBO、取消與 join；2 路收到 BBO 但 REST 超時；4 路目錄超時，未能啓動樣本管線。該測試運行 WS/REST 生產組合，BBO 可以來自 REST，不能單獨證明 WS 成功。另行執行的既有僅 WS 支線煙測 10/10 通過，覆蓋 OKX Spot/Cross Margin、Bybit/Bitget/Gate/Kraken Futures/Spot。

| Venue | 第一輪公共路由結果 | 只讀賬戶發現 |
|---|---|---|
| Binance | Spot/Cross Margin 通過；USDⓈ-M BBO/停止通過但 REST 超時；Stock 目錄超時 | Portfolio Margin 通過；Classic 接口使用當前 PM 憑據返回 401/-2015，未判爲 Adapter 缺陷 |
| OKX | Swap/Spot/Cross Margin 全通過 | 未配置憑據 |
| Bybit | Futures/Spot 全通過 | 通過 |
| Bitget | Futures/Spot 全通過 | UTA 通過 |
| Gate / CrossEx | Gate Futures/Spot 通過；Stock 與 CrossEx Futures/Spot 目錄超時 | 未配置憑據 |
| Hyperliquid | Futures/Spot 全通過 | 通過 |
| Kraken | Futures/Spot 全通過 | 未配置憑據 |
| Aster | Spot 通過；Futures BBO/停止通過但 REST 超時 | 未配置憑據 |

六條未完成路由的定向 HTTP 診斷（未重複已成功的 16 路，也未重跑完整生產 Adapter）：

- Binance USDⓈ-M price/exchangeInfo 均 HTTP 200，約 0.22/2.26 秒；當次未復現 10 秒錶單快照超時。
- Binance Stock 目錄、quote、metadata 均 HTTP 200；大目錄約 27.58 秒，追加目錄約 1.23 秒，探針 30 秒預算餘量不足。
- Gate Stock 五頁目錄均 HTTP 200，合計約 46 秒；CrossEx 共用目錄 HTTP 200，約 33.81 秒，均超過原探針 30 秒。Stock 盤口只有價格而無數量，按既有 capability 不宣稱完整 BBO；CrossEx WS 尚未定向複驗。
- Aster Futures price HTTP 200（約 0.85 秒）、exchangeInfo HTTP 200（約 34.46 秒）；15 秒請求無法讀完當前響應。生產行情 metadata 上限爲 15 秒，應用表單快照另有 10 秒總上限，因此慢響應下仍會報錯並按現有機制重試。這裏是已觀測的網絡/時延限制，未修改生產超時、放寬 TTL 或把 HTTP 200 算作完整 Adapter 驗收。

手動探針的目錄預算已由 30 秒改爲 180 秒；首輪結果仍按實際 30 秒運行記錄，不宣稱擴大預算後六路已通過。

槓桿範圍只讀探針 20 項：12 項成功、2 項 Kraken 返回已聲明的不支持、2 項 Binance Classic 被當前憑據拒絕、4 項 Gate/Aster 因缺少憑據跳過。權限檢查通過不等於私有 WS 全產品聯網驗收，更不等於可以安全實盤下單。

本地驗證：workspace 853 項通過、23 項手動/聯網測試忽略；格式、嚴格 workspace Clippy 與執行合同檢查通過。新增控制寫入虛擬時間測試、本地阻塞 HTTP 取消測試、Aster 控制幀、Bybit/Kraken 拒絕消息及 Kraken 入站 idle 迴歸；本次未窮盡每個交易所所有心跳/退避時序。

復現入口：

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p arb-engine public_all_routes_smoke -- --ignored --nocapture
cargo test -p adapter-polling -p adapter-binance -p adapter-aster -p adapter-okx -p adapter-hyperliquid websocket_session_cancels_under_queue_backpressure
cargo run -p playground -- account-permissions
```

公網煙測需要顯式 `--ignored`，不會自動進入離線 CI。完整脫敏公共路由日誌寫入 `/tmp/arbitern-public-all-routes.log`；憑據只通過已有本地忽略文件/環境注入，不寫進報告。單次聯網結果不代表長期穩定性、每個幣對或實盤成交能力。
