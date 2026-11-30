# 2026-09-06 全流程分層測試記錄

## 結論與邊界

本輪新增並運行瀏覽器操作、控制狀態持久化和模擬交易閉環三組測試，當前斷言均通過。不是一次瀏覽器連接真實 Rust HTTP 後端、再連接真實交易所的貫通實盤測試；不能據此宣佈所有 P0 路徑已消除。

本次只新增測試與說明，沒有修改生產業務行爲、使用真實賬戶、提交訂單到交易所、啓停生產服務、commit/push 或部署。保留已有未提交改動。按用戶前一輪決定，arbitern 沒有明確修正的共有缺口不在本輪擅自修復。

## 1. 瀏覽器操作

入口：[隔離 UI 腳本](../../scripts/test-ui-workflow.cjs)。運行 production build 的實際 PWA，獨立 loopback 隨機端口、全新瀏覽器上下文，關閉 Service Worker；所有 API 和 WebSocket 均由 mock 接管，外部請求/意外 WebSocket 會被阻止並令測試失敗。

本機驗證環境：Node v24.11.1、Playwright 1.62.0、已安裝 Chromium，1440×900 桌面視口。

| 用戶步驟 | 實際斷言 | 結果 |
| --- | --- | --- |
| 首次進入、未綁定 TOTP | 出現可選安全引導，點擊“稍後設置”進入控制檯 | 通過 |
| 創建監控、選擇兩個市場 | 已選幣對同時顯示 Binance/OKX；默認百分比 0.2% 提交爲 20 bps | 通過 |
| 編輯監控後取消、再編輯保存 | 取消無寫請求；0.3% 保存爲 30 bps，監控 ID 不變 | 通過 |
| 監控“填入策略” | 只打開草稿，Hedging 寫請求仍爲 0 | 通過 |
| 填寫策略並創建 | 默認 1%/0.8% 提交爲 100/80 bps；顯式點擊創建只產生一次 POST | 通過 |
| 編輯策略、互換、改名後取消 | A/B 輸入在草稿內交換；寫請求累計數保持 3；再次打開仍爲舊名和舊方向 | 通過 |
| 再次互換和改名並保存 | 僅一次穩定 ID PUT，累計寫請求從 3 到 4；保存後真實 DOM 顯示 A=OKX、B=Binance及對應幣對 | 通過 |

最終 `pageerror`、HTTP 錯誤、失敗請求、外部請求、意外 WebSocket 均爲 0。截圖輸出 `/tmp/arbitern-ui-workflow.png` 爲臨時測試產物。

注意：保存後的 mock 響應不證明 Rust handler 的准入、賬戶權限或落庫行爲；歷史查詢返回空樣本，因此沒有驗證真實曲線換腿、歷史採集或圖表數值。未測移動端、已綁定 TOTP 後的真實驗證碼登錄、通知音效/瀏覽器授權和真實賬戶管理寫入。

## 2. 控制狀態生命週期

入口：[控制狀態測試](../../apps/arb-engine/src/control_api_tests.rs)，測試名 `control_state_workflow_preserves_monitor_and_hedging_data_across_reopen`。

監控走實際 OpportunityRuntime：創建 → 編輯另一條市場腿及閾值 → 保留 ID/創建時間 → 刪除 → tombstone 保留。Hedging 走 ControlStatePort/臨時 SQLite：停用記錄創建 → 名稱、換腿、參數及執行金額一次更新 → 關閉並重開數據庫 → 逐項檢查 → 刪除並再次重開確認不存在。

Hedging 部分使用手工構造的規範化值，不調用真實 `create_hedging/update_hedging` HTTP handler；百分比乘 100 只是說明已轉換的 wire 值，真正的前端換算由上一節瀏覽器請求斷言覆蓋。現有 `hedging_form_update_swaps_legs_and_other_fields_as_one_candidate` 單元測試另直接調用生產 `apply_hedging_update`，本輪 workspace 迴歸中通過。三者不能合稱已經完成 HTTP 全鏈路測試。

## 3. 模擬交易閉環

入口：[串聯測試](../../apps/arb-engine/src/hedging_runtime/tests/workflow.rs)，測試名 `workflow_open_partial_repair_close_settle_rearm_and_drain`。

實際運行 MarketIngestor、TickStore/Watch、HedgingStrategyWorker、RuntimeHedgingStore、AccountMirror、PairLockRegistry、唯一 150ms RepairCoordinator、AccountRuntimeSystem 的事實消費者、SQLite、EpisodeProjector、EpisodeSettler 和 EpisodeReconciler。執行端口返回可控回執，權威倉位/成交作爲獨立輸入；歷史端口回放模擬交易所成交。沒有爲真實賬戶裝配 Supervisor/Adapter，也不讀取生產配置或憑據。

| 階段/注入 | 應觀察到的行爲 | 結果 |
| --- | --- | --- |
| 初始兩腿 BBO 已過期 3 秒 | 不開倉 | 通過 |
| 刷新有效 BBO，但價差未到開倉閾值 | WaitingEntry，不下單 | 通過 |
| 到達開倉閾值、B 腿 prepare 拒絕 | 確認實際調用 prepare，雙腿都不 place；動態目標未寫入 SQLite | 通過 |
| prepare 恢復後再次行情觸發 | A Buy 1、B Sell 1；B 實際只成交 0.5 | 通過 |
| 同版本權威回報到達 | 不清除未覆蓋 Intent，不重複正常下單或補倉；補倉器持有組合鎖等待 | 通過 |
| 新版本確認 A=1、B=0.5，不再發新 Tick | 獨立補倉器只對 B Sell 0.5，不推進另一腿 | 通過 |
| 補倉返回 ACK，但倉位未確認 | 繼續持鎖，不重試補倉 | 通過 |
| 新版本確認 A=B=1 | 釋放兩腿鎖；新的行情評估進入 Holding | 通過 |
| 達到平倉條件 | 實際提交 A Sell 1、B Buy 1，均 reduce-only，不僅檢查目標歸零 | 通過 |
| 新版本確認 A=B=0 | 釋放鎖，下一行情重置 WaitingEntry | 通過 |
| 成交/費用投影 | 第一輪 A 開/平各 1，B 開/平各 1，共 5 筆成交包含補倉 | 通過 |
| 歸零確認/歷史覈對 | 5 秒前不進入 Settling；5 秒達到後轉換，隨後 10 秒才歷史重建爲 Closed | 通過 |
| 再次達到閾值 | 再次產生正常雙腿開倉，進入新 Episode | 通過 |
| 接受最後成交後取消並 join | Guardian 排空隊列；重開 SQLite 第一輪仍 Closed，新輪 2 筆成交；共 7 條 Fill + 7 條 Fee，不因歷史回放重複 | 通過 |

補倉使用實際 Tokio 150ms 週期，結算服務以顯式邏輯時間檢查 5/10 秒邊界，不真正等待 15 秒；模擬後續成交時鐘同步推進，避免把新輪成交錯誤構造成上一輪歷史回放。此測試不驗證網絡 RTT、真實私有流與 REST 更新版本、交易所最小金額規則變更或在途 place 時停用/退出的最終屏障。賬戶產品在測試中顯式注入並註冊，初始 Supervisor/權限發現僅由已有模塊測試覆蓋。

## 4. 仍可復現的保留問題

重新執行[原事故復現包](./2026-09-06-p0-repro/src/lib.rs)的 8 項斷言與 [arbitern Mirror 探針](./2026-09-06-arbitern-mirror-probe.mjs)的 7 項斷言。斷言通過表示觀察到記錄中的行爲，**不表示這些問題被修復**。

| 編號 | 本輪實際觀察 | 邊界 |
| --- | --- | --- |
| R06 | prepare 人爲等待 2050ms 後，兩次 mock place 都發生在 2 秒報價截止時間之後 | 計劃生成時會校驗 TTL，但 place 前仍無第二次檢查 |
| R01 保留部分 | Intent 創建後的無版本 REST 快照可在沒有訂單終態證據時清除 Intent | 同版本保護已修；無版本/未實際覆蓋的新版本問題仍保留，arbitern 探針同樣觀察到 |
| R07 | 同倉位/行情輸入下，Closing 返回目標 0；把內存階段置爲 None 後返回目標 2，雖未達新開倉閾值 | 是核心狀態機階段丟失復現，未啓動/殺死生產 Worker 做實盤演練 |
| R03 保留邊界 | 多個 Hedging 匹配同一 ADL 時不錯誤歸屬，也不自動減某條策略目標 | 按 arbitern 規則保留歧義事件不處理，不是風險自動修復成功 |

其餘未改項繼續以[選擇性修正範圍](./2026-09-06-arbitern-selective-fixes.md)爲準，本輪沒有對所有 23 項重新逐條故障注入，也沒有把未執行項標爲通過。

## 5. 驗證命令與結果

| 命令 | 結果 |
| --- | --- |
| `cargo test --workspace --quiet` | 703 通過、14 忽略、0 失敗；忽略項爲 12 個用戶手動架構圖檢查和 2 個性能探針 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通過 |
| `cargo fmt --all -- --check` | 通過 |
| `scripts/check-execution-contract.sh` | 通過 |
| `git diff --check` | 通過 |
| `CARGO_TARGET_DIR=target cargo test --manifest-path docs/audits/2026-09-06-p0-repro/Cargo.toml -- --nocapture` | 8 通過，包含上述保留問題的正向復現斷言 |
| `node docs/audits/2026-09-06-arbitern-mirror-probe.mjs` | 7 通過，含 3 個明確標記 GAP 的參考行爲 |
| `npm --prefix web/control-ui run build` | TypeScript/Vite 構建通過；仍有大於 500kB 的 chunk 警告，不是本輪功能失敗 |
| `node scripts/test-ui-workflow.cjs`（指定本機已安裝 Playwright/Chromium） | 8 組瀏覽器操作通過；主 Agent 獨立重跑通過 |

復跑測試專用環境變量見[測試指南](../testing.md)。本輪 Rust 環境爲 rustc 1.91.0，測試只證明該已解析依賴環境下的結果，沒有變更或承諾 MSRV。

下一層驗證缺口是隔離環境中的真實 Rust HTTP → 運行時一體化，以及經明確授權的專用交易所測試賬戶；本輪沒有爲補齊此缺口擅自使用現有實盤賬戶或部署新版本。
