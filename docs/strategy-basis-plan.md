# 改造方案：六分類收斂爲「差值／比值」兩種（暫緩）

狀態：方案稿（2026-12-07），**暫不實施**，未改代碼。

## 1. 目標

- 用戶只選一個「開平依據」：**差值**（數量按 scale 配對）或**比值**（金額按成本配對）。
- 每條腿各自是「現貨」或「合約」，這是腿的屬性，不是策略類型。
- 所有現有交易行爲不變。原先按 SF/FF/FS/SS/SR/FR 書寫的規則，改爲按「算法 + 腿類型」判斷。

## 2. 現狀

| 層 | 現在的表示 | 說明 |
|---|---|---|
| 後端策略 ID | `spread-threshold-position`、`futures-ratio-position`、`spot-ratio-position`，共 3 個 | 比值按 A 腿類型拆成 FR 和 SR |
| SF/FF/FS/SS | 不存儲，運行時由「差值 + 兩腿現貨／合約」推導 | 主要出現在規則判斷、報錯文案和收益分類 |
| 收益分類 `CardProfitKind` | 0–5 對應 SF/FF/SR/FR/FS/SS，102/103/104 爲資金費，200 爲手工利潤 | 寫入 SQLite 的 profit `type`，也是 API 字段 |
| A2 工作臺（`workbench/ruleDraft.ts`） | 已是 `basis: "spread" \| "ratio"`，比值 ID 由 A 腿是否合約決定 | 新界面已按兩種處理 |
| 舊表單（`ArbiternPanels.tsx` 的 `HedgingComposer`／`StrategyTypePicker`） | 6 個類型按鈕 | 仍由 `App.tsx` 使用 |

## 3. 六分類實際影響的規則（全部保留，改按腿判斷）

| 規則 | 現在的寫法 | 改寫爲 | 位置 |
|---|---|---|---|
| 比值允許的腿組合 | 只允許 SR（A 現貨／B 合約）或 FR（A／B 合約） | 比值要求 **B 腿爲合約** | `domain/futures_ratio.rs` `ratio_strategy_for_markets` |
| 比值持倉價值比例 | SR 固定 1，FR 在 0.1–10 | A 腿現貨時固定 1，A 腿合約時 0.1–10 | 同上 `ratio_strategy_accepts_markets` |
| AB 首腿偏好 | 只支持 SF/SS | 差值且 **A 腿爲現貨** | `card_commands/settings.rs`、engine `pretrade_balance_has_cash_long` |
| 移倉（transfer） | 只支持普通 FF | 差值且**兩腿均爲合約** | `settings.rs` `validate_card_options` |
| Slow 模式等待 | `sf_ff_or_ss` 288ms，其餘 222ms | 差值且非「A 合約 + B 現貨」時 288ms，其餘 222ms | `hedging_runtime.rs` `mode_signal_ready` |
| 平倉尾倉擴量 | 已按 long_kind／short_kind | 不改 | `hedging_strategy.rs` `spread_order_batch` |
| 資金費估算分組 | SF/SR → 102，FS → 104，其他 → 103 | 按哪條腿是合約：僅 B／僅 A／兩腿 | `engine/card_funding.rs` |
| 開平收益分類 | 0–5 六種 | 見 4.1 | `domain/card_controls.rs` |
| 滿倉禁開 | 已按腿判斷 | 不改 | `hedging_runtime.rs` |

已發現的不一致：前端 Slow 模式說明寫「SF/FF 288ms，FS/SS/FR 222ms」，但代碼中 SS 走 288ms（A 腿現貨即成立）。實施時一併修正文案。

## 4. 設計

### 4.1 Domain

- 策略 ID 由 3 個合併爲 2 個：`spread-threshold-position` 與 `ratio-position`。FR/SR 的參數表與公式表達式相同，只差默認值和說明文字。
  - 內置策略只播種一份 `ratio_strategy()`，持倉價值比例默認值由 A 腿類型決定。
  - `is_ratio_strategy` 只判斷一個 ID，`is_position_cycle_strategy` 判斷兩個。
  - 項目尚無用戶，直接改名，不保留兼容層；本地測試庫中舊 FR/SR 卡片需重建或重置。
- 新增腿組合值對象，例如 `LegShape { a: PairMarketKind, b: PairMarketKind }`，提供 `a_spot()`、`b_contract()`、`both_contract()` 等判斷。上表規則只調用它，不再出現 `ff`、`sf_ff_or_ss` 之類局部變量。
- `CardProfitKind`（待決定，見第 6 節 c）推薦：開平收益只分 `SPREAD = 0`、`RATIO = 1`；資金費改爲 `FUNDING_B = 102`、`FUNDING_A = 104`、`FUNDING_BOTH = 103`；`MANUAL = 200` 不變。「現期／期現」顯示由卡片兩腿實時推導，不寫入收益記錄。

### 4.2 Engine

- `settings.rs` 校驗改用 `LegShape`，報錯文案不再使用縮寫，例如「比值策略要求 B 腿爲合約」「A/B 首腿偏好要求差值策略且 A 腿爲現貨」。
- `mode_signal_ready` 與 `card_funding.rs` 分組改用 `LegShape`。
- 價差、數量、下單計算**不改**。

### 4.3 前端

- A2 工作臺換成 `ratio-position`，刪除 `SPOT_RATIO_`／`FUTURES_RATIO_` 常量。
- 舊表單 `StrategyTypePicker`：若 A2 第 2 階段會刪除舊卡片牆和表單，則隨 A2 一起刪除，不單獨改；若需保留一段時間，改爲「開平依據 + 兩腿市場」，去掉 6 個按鈕。
- 「現期／期現／現現／期期」可保留爲卡片輔助標籤，由兩腿類型自動生成，不作爲可選類型；比值卡片顯示「比值」。
- i18n 刪除六分類詞條，修正 Slow 模式說明。

### 4.4 文檔

- 約 10 篇文檔引用縮寫，較多的是 `strategy-consumption.md`（17 處）、`control-api.md`（15 處）、`project-status.md`（13 處）。
- 統一改爲「差值／比值 + A/B 腿現貨／合約」，並在 `strategy-consumption.md` 開頭加舊縮寫與新說法對照表。

## 5. 分階段

| 階段 | 內容 | 驗收 |
|---|---|---|
| P1 後端 | 合併比值 ID，引入 `LegShape`，改寫規則判斷、收益分類和報錯文案 | engine/domain 現有測試全過（只允許測試命名變化）；`card_batch_contract` 結果不變 |
| P2 前端 | 換 ID、刪常量、處理舊表單（或隨 A2 刪除）、i18n、修正 Slow 文案 | UI 測試通過；新建差值／比值卡片的請求體與改造前一致（僅 ID 名變化） |
| P3 文檔 | 替換縮寫並加對照表 | 文檔不再把六分類當作「類型」 |

每階段單獨一個 PR 合入 dev，版本號按當前文件值遞增。

## 6. 待決定問題

a. FR/SR 是否合併成一個 `ratio-position`？推薦合併。
b. 比值的腿組合限制是否保持（B 腿必須合約；A 腿現貨時價值比例固定 1）？推薦本次保持，只改寫法；放開 FS/SS 用比值需另行評估現貨賣空庫存等問題。
c. 收益分類：只按差值／比值兩類加資金費按腿分組（推薦），還是保留「算法 × 腿組合」細分？
d. 新建卡片是否按幣種自動給默認依據（同幣默認差值，不同幣默認比值，可修改）？推薦做。
e. 舊表單現在改，還是等 A2 第 2 階段刪除？推薦等 A2。
f. 「現期／期現」短標籤是否保留爲輔助顯示？

## 7. 風險

- 本地測試庫中收益記錄的舊 `type` 數字會失去對應標籤，舊 FR/SR 卡片找不到策略 ID；無用戶，重建或重置測試數據即可。
- 改寫判斷時容易把 FS 與 SS 的邊界寫錯（如 Slow 模式 288ms）。P1 需要對每條規則覆蓋「4 種腿組合 × 2 種算法」測試矩陣。
