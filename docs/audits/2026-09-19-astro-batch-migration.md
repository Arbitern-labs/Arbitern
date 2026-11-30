# Astro 批次遷移與審計整改（2026-09-19，v0.1.88）

本記錄對應 v0.1.88 發佈包。依據已固定的 [Astro v1.9.16 調查](./2026-09-19-astro-v1.9.16/README.md)，在既有 Tick、Intent、活動批次和六邊形架構內修正審計反例；沒有增加策略狀態機或跨進程恢復框架。規範性事實源是[策略消費與批次執行合同](../strategy-consumption.md)。原 v1.8.16 遷移說明被本記錄替代，歷史調查文件仍保留。

## 先複驗，再修正

整改前重新編譯當前工作樹並運行審計的四個定向反例，均仍成立：FS 不足額尾倉輸出 `1/4` 而非 `1/2`；100/99 報價、398 合計額度只給 `1/1` 而非 `2/2`；下單最小量 `0.12` 與階梯塊 `0.13` 分裂；未實際提交的 FR 平倉先緩存 `4/2`，後來倉位爲 `5/5` 時輸出 `2.5/1` 而非 `1/0.5`。新增現貨賣出事實迴歸在修改前失敗：錢包數量 4 被直接當作已賣出量，預期應爲 0。

以下按本輪整改順序記錄。測試是隔離執行端口、可控賬戶事實和 SQLite 夾具，不連接交易所。

| 項目與修改位置 | 參考依據 | 修正前 → 修正後 | 實際驗證 |
|---|---|---|---|
| FS/SS 賣出腿：`AccountMirror::spot_sold_position`、正常/補倉/API 讀模型、`EpisodeSettler` | [模式 §5–6](./2026-09-19-astro-v1.9.16/modes.md) 的 B 待買回量；`database/api::updateCoinPairPosition` 累計成交增減、`calculateAvgPosition` 讀取持久卡片數量 | 錢包餘額被當成賣出倉位，賣出後進度反向 → 訂單首次終態/完整 ACK 更新已確認賣出減買回量；錢包幀不覆蓋。啓動複用 Open Episode；現金賣出讀基幣庫存 | `spot_short_tracks_confirmed_sales_and_buybacks_instead_of_wallet_inventory` 驗證 Spot/CrossExSpot、重複確認、未知單；`fs_ss_spot_sales_repair_and_buyback_ignore_remaining_wallet_inventory` 驗證 FS/SS 半成交補倉、Episode 恢復、買回後錢包仍爲 4 時歸零；API 同事實迴歸通過 |
| FR 舊 ADL 入口：`episode.rs::apply_forced_reduction` | 新 FR 不再凍結數量 scale；舊換算已與逐腿批次數量不相容 | short ADL 除舊 scale 並改全局 quantity → FR 只保留成交歸賬，不觸發舊目標強減 | `futures_ratio_short_adl_fill_records_episode_without_forced_reduction` 通過；非 FR 既有 ADL 迴歸繼續通過 |
| 固定目標/網格/Formula：`repair_runtime.rs` | 原 `plan_pair_repair` 目標契約；普通/FR 批次遷移不適用於這些策略 | Running 無批次全部跳過 → 僅普通/FR 跳過舊全局配平；三類舊策略恢復共享計劃器，已有批次優先 | `legacy_running_imbalance_without_batch_is_repaired` 覆蓋三類；`position_cycle_running_imbalance_without_batch_is_not_repaired` 固定普通/FR 隔離，均通過 |
| 最小塊：`spread_quantity_range`、`RatioQuantityRange`、`position_batch_amounts` | [模式 §2、§9](./2026-09-19-astro-v1.9.16/modes.md)；普通 SF/SS 取 A 中間價，FF/FS 取 B 中間價 | 下單向上取整與階梯嚴格超額各算一份 → 緩存同一塊供下單、階梯與普通現金最低額使用；合計口徑預留包含 `+6` | `ordinary_small_tail_capacity_and_shared_minimum_match_audit_counterexamples` 驗證共同 `0.13`、階梯預留 32；`ordinary_cash_limit_cannot_shrink_the_shared_minimum_block` 驗證 12.5 餘額不能把塊壓到 0.12，均通過 |
| 容量/有限平倉：`hedging_strategy.rs::spread_order_batch` | 普通合計預算是已保留項目口徑；源碼有限平倉量按開倉均價換算 | `2×最大價` 近似、較大腿數量扣減 → 剩餘合計額度除本次兩腿單價合計；有限平倉額除成本單價合計 | 同一合同反例驗證 398、100/99 得到 `2/2`，價格上漲不反向下單；有限減額 200、成本 100/100、現價 200/200 得到 `1/1` |
| FS 不足額尾倉：`spread_order_batch` | [模式 §3–6](./2026-09-19-astro-v1.9.16/modes.md) 的足額/不足額分支 | 對不足額倉位也套 1.44/3.3 倍擴大 → 兩腿均足額才擴大，否則按本腿餘量截斷 | `a=1,b=4,q=2` 的 FS/SS 爲 `1/2`，FF 保留 `1/1`；合同與流程迴歸通過 |
| SS 慢速：`hedging_runtime.rs::mode_signal_ready` | [狀態機 §4](./2026-09-19-astro-v1.9.16/state-machine.md) | SS 被分到 222ms/60s → SF/FF/SS 爲 288ms/20s，FS/FR 保留 222ms/60s | `slow_mode_groups_ss_with_sf_ff_and_keeps_fs_fr_timing` 檢查各組等待邊界與超時，通過 |
| 默認 FR 平倉緩存：`RuntimeHedgingStore`、`FuturesRatioBatchInput::closing_rate`、提交返回路徑 | [模式 §7](./2026-09-19-astro-v1.9.16/modes.md) 默認 closeTrade；嚴格雙腿 prepare 是保留約束 | 看見平倉信號即寫緩存 → 候選只讀，經過模式等待、雙腿準備並實際發出獲接受/仍未知的訂單後才記；早期小額分支與自定義比例不記 | 緩存迴歸驗證丟棄的 4/2 不影響下一次 5/5；實際慢速/標準平倉流程檢查等待時未緩存；小額/自定義分支合同迴歸通過 |
| 有效 FR 比例：Domain `FuturesRatioConfig`、Engine `futures_ratio.rs` | [模式 §8–9](./2026-09-19-astro-v1.9.16/modes.md)、發佈包 `planOpenValues` 等純函數 | 所有非 1 禁止 → `[0.1,10]` 使用新版較大腿價值定量；平倉按當前持倉同比例，有限金額仍約束本批 | r=2、價值100/20、淨上限130得增量30/45；淨上限90的單腿候選整批跳過；0.1/10邊界、同比例及有限平倉迴歸通過 |
| API/UI/導入：`control_api_hedgings.rs`、`ArbiternPanels.tsx`、`astroImport.ts` | v1.9.16 `positionValueRatio` 字段和有效範圍 | 導入拒絕該字段、創建/編輯硬寫1 → 默認1但保留有效原值、映射導入；越界新值明確拒絕，舊範圍外記錄可原值停用/只減倉 | API 有效/越界與現貨拒絕測試、Node 導入測試、前端構建通過；隔離 UI 工作流結果見下 |

## 保留約束和證據邊界

- 正常交易仍爲 Tick/Watch 驅動、2 秒接收時間 TTL、嚴格雙腿 Ready/prepare 後併發 IOC；150ms 原單/批次恢復、至少 4.8 秒原 ID 查詢、五秒權威歸零分輪不變。未知單、終態零成交、重複確認、正成交等待權威覆蓋的原迴歸繼續通過。
- Astro 非 1 FR 的 `selectRatioOpenQuantities` 可以選擇改善偏差的單腿。本項目在任一正常腿爲零/不可執行時整批等待，不把單腿交給補倉器。自定義 FR 平倉保留當前數量比例，不按價格變化自動重配價值比例。最大額度只約束開倉。
- 普通預算繼續爲兩腿金額合計；FR 繼續爲較大腿額度，FR 階梯持倉統計仍是源碼的兩腿成本均值。Decimal 替代浮點 epsilon。原已記錄的普通 20.01bps 間距門禁及其豁免開關未新增。
- 賣出策略數量按既有訂單確認的 gross 成交量累計，費用仍由既有賬本/Episode 單獨記錄。Astro 個別 Spot 買入路徑會扣基幣手續費後更新卡片數量；本輪沒有修改已驗證的 Intent 成交量語義或移植跨交易所手續費調整模型，不聲稱這些細節完全一致。缺少權威開倉均價時仍使用已存在的中間價回退，不能從錢包餘額反推成本。
- Open Episode 只恢復已入賬的現貨賣出數量；活動批次/Intent 仍只在當前進程。未入賬成交、外部人工訂單和崩潰中的未知請求不據此推測；沒有新增跨進程恢復。對所有交易所的真實私有響應、費用和賬戶產品未做實盤端到端驗證。
- FR 的舊 ADL scale/quantity 換算已切斷，但沒有憑空補寫新版 FR 自動強減規則。SR、AB、移倉、新交易所、虛擬腿、顯式再平衡等不在本輪範圍。

## 驗證記錄

- `cargo test --offline --workspace` 通過；迴歸範圍及結果按上表記錄，不用測試總數代替業務對齊結論。嚴格最小塊修正曾使舊流程夾具的“恰好等於最小金額”假設失敗；夾具改爲明確預熱參考報價、嚴格超額合法的一單位塊，保留半成交、修復、清倉和分輪斷言。
- `scripts/check-execution-contract.sh`、`cargo fmt --all -- --check`、`cargo clippy --offline --workspace --all-targets -- -D warnings`、`git diff --check` 均通過。
- `node scripts/test-astro-import.mjs`、`npm --prefix web/control-ui run build` 通過。Playwright 的 `--fr-only`、`--astro-only` 及無參數完整工作流均通過；覆蓋非 1 創建/編輯、舊越界比例原值可見及導入映射。其 API/WebSocket 全部 mock，不連接真實控制服務或交易所；完整流程頁面錯誤、HTTP 錯誤、失敗請求、外部請求及意外 WebSocket 均爲空。
- UI 首次檢查曾在 FF 編輯器記錄 108px 滾動量，超過原斷言 100px；最終獨立複驗保留原 100px 斷言，FF/SF 在 1198/1139/793px 均爲 80px 並通過。該首次佈局差異原因未確認，未用臨時放寬斷言的結果作爲通過證據。

上述整改驗證未提交真實訂單或修改線上配置、真實倉位，未調用 Archify 或改動架構 JSON/HTML。隨後發佈沿用現有單副本與數據卷，備份及發佈前核對見[部署記錄](../deployment.md)。
