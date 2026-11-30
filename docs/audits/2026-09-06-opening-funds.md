# 開倉條件達標但未提交：資金模式修正

## 已確認原因與範圍

2026-09-06 只讀線上日誌確認 `opening-balance-unavailable`：Binance Portfolio Margin 的 USDⓈ-M Adapter 按參考實現只同步倉位，不提供獨立合約現金餘額；通用開倉門禁卻要求存在該餘額。本次經用戶明確批准修改[強制合同](../strategy-consumption.md)，不新增資產查詢、不僞造現金、不修改實盤參數或手動發單。

另一獨立原因是預算量化：若兩腿共同數量步長爲 `0.01`，較貴動作價格爲 `1952.43`，每批兩腿總額至少需 `2 × 1952.43 × 0.01 = 39.0486` 才能產生一個步長。配置單筆總額 `10–20` 仍會得到零數量；該限制不是資金模式修復可以繞過的。低深度會選擇最小批次，故只提高最大批次也不保證產生合法數量。價格、深度與實際產品規則變化後應重新計算，不能把示例數值當成永遠有效的額度。

同樣不能盲目把最小金額設成 `40`：若最大倉位 `50` 只允許一個 `0.01` lot，當前剩餘可開名義約 `39.05`，會低於配置最小金額 `40` 而停止擴倉。這是保留的預算合同，不是本次自動放寬的項目。迴歸使用 `10–40` 且 BBO 足夠的場景驗證一個 lot 可提交；淺盤口選 `10`、或最小金額超過剩餘額度的場景仍不提交。

## 逐產品審計

| 產品/模式 | 倉庫現有輸入與問題 | 本次處理 |
|---|---|---|
| Binance PM USDⓈ-M | `account/usdm_futures/account.rs` 的 PM 快照只輸出倉位，餘額覆蓋爲空 | 顯式 `ExchangeMargin` |
| Binance Classic USDⓈ-M | 獨立 FAPI `availableBalance` | 保留現金門禁 |
| Bitget Unified Futures | `account/futures/account.rs` 用 `usdtEquity`，不是獨立可花費合約現金 | 顯式 `ExchangeMargin` |
| Bitget Classic Futures | 獨立 Mix `available` | 保留現金門禁 |
| Bybit Futures | 產品固定請求 `accountType=UNIFIED`，鏡像幣種的 `availableToWithdraw` 不能作訂單名義本金上限 | 顯式 `ExchangeMargin` |
| OKX Swap | 已支持賬戶等級 2/3/4，Swap 使用 cross margin；幣種 `availBal` 不是共享保證金合約名義上限 | 顯式 `ExchangeMargin` |
| Gate Unified Futures | 倉位/產品餘額來自 futures，風險來自 unified；產品餘額不等於統一保證金購買力 | 顯式 `ExchangeMargin` |
| Gate Classic Futures | 獨立 Futures `available` | 保留現金門禁，本次不擴大爲所有 Classic 合約取消檢查 |
| Gate CrossEx Futures | 共享賬戶資產是 `exchange:coin`，不應要求獨立通用合約現金 | 顯式 `ExchangeMargin` |
| Gate CrossEx Spot | 資產鏡像爲 `BINANCE:USDT` 等，原 lookup 卻查 `USDT` | 保留現金門禁，Adapter 映射精確命名空間 |
| Hyperliquid Futures | 鏡像讀取 clearinghouse `withdrawable`，這是可提取額而非合約名義本金支出 | 顯式 `ExchangeMargin`；不聲稱解決其他 Perp DEX 倉位採集問題 |
| Kraken Futures | 鏡像爲 flex `marginEquity − maintenanceMargin` 的 USD 數值，不是幣種現貨可用額 | 顯式 `ExchangeMargin` |
| Aster Futures | 現有獨立 Futures 錢包、嚴格解析可用餘額 | 保留現金門禁 |
| 其餘 Spot、Stock、現有 CrossMargin | 現金餘額仍用於訂單支出 | 保留現金門禁；不因缺失/零餘額自動豁免 |

模式只在組合根按已驗證賬戶配置與產品 Adapter 安裝；Bybit/OKX/Hyperliquid/Kraken 的 `Standard` 是持久枚舉名，不代表這些產品有獨立現金錢包。測試/未聲明路由默認 `CashAvailable`。引擎不比較 Venue、不訪問私有 API 來判斷模式。

## arbitern 依據

參考：本地 `SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js`。僅靜態閱讀，未執行完整 bundle。

- 全局開倉檢查 `88849–88864`：BBO、數量步長、minNotional，沒有現金餘額參數。
- Binance PM UM `65581–65657`：prepare 檢查名義額度/檔位，place 使用 PAPI UM order，不讀取獨立可用現金；私有流 `65485–65501` 只處理倉位而非賬戶消息中的餘額。
- Bybit `82710–82814,82929–83052`、OKX `86420–86658`、Gate Futures `84434–84587`、Gate CrossEx Futures `83640–84042`：依賴對應倉位、風險/槓桿準備和交易所下單結果，不實施通用現金名義上限。
- Gate CrossEx Spot `84103–84162`：資產按交易所與幣種組合爲鍵，不能丟掉交易所維度。

arbitern 沒有現金門禁並不意味着本次刪除全部原有餘額保護：按照用戶批准的範圍，只對列明保證金產品排除該誤攔；現金/傳統產品檢查、用戶預算、嚴格雙腿準備和現有故障語義保留。

## 可觀測性與驗收邊界

Worker 釋放組合鎖後保存本次類型化觀察；控制 API 在查詢時投影可選 `execution_diagnostic: {code, message}`，策略列表/詳情顯示缺失餘額、真實現金不足、零 lot、賬戶未就緒、過期 BBO 或準備失敗。恢復/無操作時清除，停用或重建 Worker 後不沿用舊實例診斷。診斷不讀取日誌或 SQLite 來決策，不增加週期下單，不改變鎖生命週期。

確定性測試使用模擬資金、行情和下單端口；覆蓋顯式產品模式、混合現金/保證金組合、最小 lot 預算、prepare/TTL/Intent 保護與瀏覽器提示。它們不證明實盤一定成交，也不解決先前按 arbitern 範圍保留的其他缺口。實際執行結果以本次測試報告爲準。

`plan_leg` 因最小數量/名義或只減倉限制返回 Noop 時，若目標尚未達到，控制提示使用 `plan-noop` 分類；只有已到目標的真正無操作才清除提示。分類在執行 Future 返回後進行，不改變計劃或下單語義。

## 驗證結果

發佈範圍補充（2026-09-07）：本版另包含只讀最小開倉預估與表單警告，未增加保存/啓用硬門禁、價格變化時的受限狀態通知或獨立平倉額度規則。已確認 `amount_order_size` 的平倉路徑仍復用單筆最小/最大金額選擇；價格上漲導致所選金額不足一個共同步長時，平倉批量也可能量化爲零。既有“零開倉容量可進入 Closing”測試只證明目標歸零，不證明該情況下已實際提交平倉單。此項保留爲待處理，不得把本次發佈描述成已修復。

- `cargo test --workspace --quiet`：721 項通過、0 失敗，14 項既有手動檢查保持跳過（12 項架構圖檢查、1 項 Tick→trade 基準、1 項 Binance 延遲探針）。本次沒有運行架構圖生成/檢查。
- `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`、`scripts/check-execution-contract.sh`、`git diff --check` 均通過。
- 控制檯 TypeScript/Vite production build 通過；隔離瀏覽器流程的 9 組斷言通過，頁面異常、HTTP 錯誤和外部請求均爲 0，包含執行提示更新、恢復清除和停用隱藏；未使用真實交易賬戶。
- 上述記錄是實現階段的離線驗證，不包含提交、推送、部署或實盤參數調整。後續最小開倉預估的 727 項測試及 10 組瀏覽器流程結果見[測試指南](../testing.md)；發佈後仍須單獨檢查線上效果，原有預算不足不會因爲資金模式修正而自動消失。

## 2026-10-17 合約改爲按槓桿檢查保證金

用戶確認「最小下單 10、5 倍槓桿只需約 2 保證金，有 3 應可下單」。上表保留現金門禁的 Binance Classic USDⓈ-M、Bitget Classic Futures、Gate Classic Futures 與 Aster Futures 現均改爲 `ExchangeMargin`：不再按訂單全額檢查現金，只由執行器按「兩腿數量 × 限價 ÷ 槓桿」合計對比各自 Adapter 已發佈的原生可用保證金（Binance `/fapi/v3/account` 各資產 `availableBalance`、Bitget Classic `available`、Gate Classic `available`、Aster `availableBalance`）。正常批次提交前讀取同一額度，整批不夠先回落爲最小開倉塊，最小塊也不夠才 `margin-insufficient` 並資金停用。現貨、股票、CrossMargin 與 Gate CrossEx Spot 的現金門禁不變。本地估算不含手續費、價差與其他卡片佔用，交易所拒單仍按資金停用處理。迴歸：`contract_margin_uses_leverage_and_shrinks_to_the_minimum_block_before_pausing`。
