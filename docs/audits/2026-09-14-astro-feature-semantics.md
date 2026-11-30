# 2026-09-14：Astro v1.8.16 策略卡片語義審計

結論：Astro v1.8.16 的 `ASTRO-QUICK-COPY` 是配置快照，不是訂單指令。前端導入會新建一張卡片，生成新的 `id`，強制 `status=false`，並只恢復少數靜態字段；它不會恢復倉位、成交、資金費、實時報警狀態或定時調參的可見運行狀態。FR（期匯）配置的開/清倉比值、倉位階梯、迴歸比值、槓桿、金額限制和交割合約標識可以作爲本項目表單的輸入，但必須先匹配本地合約目錄，再由本項目自己的保存接口校驗。

## 依據與範圍

- 參考快照：`SourceCode/astro/releases/v1.8.16/extracted/astro-admin/dist/assets/index-DR-SxP3W.js`，構建產物爲單行壓縮 JavaScript；下文的“前端已證實”均來自該文件的字節偏移。
- 補充快照：`SourceCode/astro/releases/v1.8.16/extracted/astro-admin/dist/assets/zh-TW-DJyvepiC.js`、`SourceCode/astro/releases/v1.8.16/extracted/astro-core/` 和 `SourceCode/astro/releases/v1.8.16/extracted/astro-server/`。
- 09-14 初次審計時，`astro-core` 與 `astro-server` 的 `.jsc` 文件沒有可審閱的後端源碼。對後端只能把可見字符串和符號當作字段/錯誤提示證據，不能據此聲稱已證明完整運行時邏輯。
- 本審計只記錄參考實現的可觀察語義，不改變生產代碼、配置、架構圖或數據庫。

## 類型、腿和名稱

| Astro 類型 | buy leg（A） | sell leg（B） | 名稱語義 |
| --- | --- | --- | --- |
| `SF` | Spot | Future | 普通類型使用一個幣名 |
| `FS` | Future | Spot | 普通類型使用一個幣名 |
| `FF` | Future | Future | 普通類型使用一個幣名；同交易所時至少一腿必須使用交割合約，且兩腿合約不能相同 |
| `SR` | Spot | Future | 比值策略；名稱是 `A-B` 或單幣名 |
| `FR` | Future | Future | 比值策略；名稱是 `A-B` 或單幣名；單幣模式下 buy/sell 交易所不能相同 |

前端的行情鍵生成函數 `Vd`（約 11,868 字節）使用 `aMarketSymbol` 覆蓋 A 腿合約名、`bMarketSymbol` 覆蓋 B 腿合約名；沒有覆蓋值時從名稱推導幣名。`aMarketSymbol` 只用於 `FS/FF/FR` 的 Future A 腿，`bMarketSymbol` 只用於非 `FS` 類型的 Future B 腿。表單在保存時只允許 `binance`、`bybit`、`okx`、`gate` 的交割合約字段，並轉成大寫（約 89,500 字節）。

`SR/FR` 保存時要求開倉比值小於清倉比值；普通 `SF/FF/FS` 保存時要求開倉百分比大於清倉百分比。`SR/FR` 名稱包含連字符時必須正好是兩個非空標的；單幣 `FR` 仍禁止兩交易所相同（約 88,000–90,000 字節）。

## QUICK-COPY 導入和導出

### 導入

導入函數 `Pu/Iu` 位於約 54,108–57,379 字節，行爲如下：

1. 去除首尾空白；若文本以精確大寫前綴 `ASTRO-QUICK-COPY:` 開始，去掉前綴後再處理。
2. `Iu` 找到輸入中第一個 `{`，對從該位置開始的剩餘字符串直接調用 `JSON.parse`。它不做 HTML 實體解碼；複製內容中若出現字面量 `&#x20;`，原 Astro 導入會解析失敗。
3. 將 `buyEx`/`sellEx` 的 `hype` 和 `hyperliquid` 改爲 `hl`，將 `backpack` 改爲 `bp`；`type` 和 `name` 轉成大寫。`type/name/buyEx/sellEx` 缺一項時拒絕。
4. 先從當前瀏覽器選中的幣對模板取默認值：`leverage=2`、`minNotional=12`、`maxNotional=30`、`openPosition=0.08`、`closePosition=-0.08`、`maxTradeUSDT=8888`、`slowMode=false`；模板存在對應字段時覆蓋這些默認值。
5. 校驗現貨/合約能力組合；隨後新建隨機 `id`，設 `status=false`、`disableOpen=false`、`disableClose=false`，再覆蓋以下輸入字段：`openPosition`、`closePosition`、`maxTradeUSDT`、`minNotional`、`maxNotional`、`stopLoss`、`stepOpen`、`stepClose`、`startTime`、`rateMultiply`、`aMarketSymbol`、`bMarketSymbol`。
6. 只有 `SR/FR` 纔讀取 `regressionValue`。`SF/SR/FS` 另外讀取 `spotMarginType`，缺省值由 `ho` 歸一化並通過產品組合校驗。
7. 導入成功後直接調用配置保存函數 `Ss` 並刷新列表；導入不會先打開一個待保存草稿。

因此，Astro 導入器實際忽略 `status`、`leverage`（它只使用本地模板槓桿，不使用複製內容中的槓桿）、`disableOpen`、`disableClose`、`priceAlert`、`greaterPriceAlert`、`lessPriceAlert`、`priceAlertOnlyRise`、`adjustParams`、`boostMode`、`slowMode`（複製內容中的值不使用）、`fullToDisableOpen`、`usdcNoTrade`、`abFirst` 以及 FF 轉賬方向字段。`preventAutoDelete`、`aMaxPos`、`bMaxPos` 也不是導入字段；在 v1.8.16 前端和已檢索的 server/core 字符串中沒有 `preventAutoDelete`。

### 本項目當前導入映射（2026-09-15）

本項目的前端導入器只把 Astro 的 `stepOpen`/`stepClose` 映射到 FR `PositionLadder`：每側最多 500 檔，每檔只接受 `position` 與 `limit`，分別保存爲原始 A/B 比值閾值和較大腿名義金額。只有至少一側非空時纔在 FR 草稿中生成 `position_ladder`；兩側都爲空則省略該字段。其他已啓用但未映射字段仍以字段名報錯，不能靜默丟棄；導入結果仍是默認停用的未保存草稿，保存必須經過本項目控制 API 校驗。

### 導出

卡片導出函數 `Lr` 位於約 92,731 字節。它複製當前配置，刪除 `id`、`status`、草稿標誌、兩腿運行時倉位/均價、已實現收益、資金費和 `regressionValue`，然後補上 `disableOpen`、`disableClose`、`stopLoss`。對於 `SR/FR`，再按當前迴歸值恢復 `regressionValue`，最後輸出：

```text
ASTRO-QUICK-COPY:
{JSON}
```

導出仍可能包含 `priceAlert`、`adjustParams` 等字段，但同版本導入函數不會恢復它們。因此不能把 QUICK-COPY 當作完整的配置備份，也不能用它恢復動態狀態。

## 數值單位和顯示換算

Astro 的持久化配置把普通類型的百分比除以 100 保存，把 `SR/FR` 的開清倉等條件按 `rateMultiply` 除算後保存；`regressionValue` 是單獨的顯示單位零點字段，按下表保存：

| 字段 | `SF/FF/FS` 表單值 | `SR/FR` 表單值 | 保存值 |
| --- | --- | --- | --- |
| `openPosition` / `closePosition` | 百分數，例如 `1.58` 表示 1.58% | 無迴歸時爲顯示比值（存儲值乘 `ms(rateMultiply)`）；有迴歸時爲相對迴歸零點的顯示百分數 | 普通類型 `/100`；比值類型先還原爲絕對顯示比值，再 `/rateMultiply`，固定 6 位 |
| `stopLoss` | 百分數 | 無迴歸時爲顯示止損比值；有迴歸時爲相對迴歸零點的顯示百分數 | 普通類型 `/100`；比值類型先還原爲絕對顯示比值，再 `/rateMultiply`，固定 12 位 |
| `priceAlert` | 百分數，最小 0.01 | 仍按百分數保存 `/100` | `/100` |
| `greaterPriceAlert` / `lessPriceAlert` | 百分數 | 無迴歸時爲顯示比值；有迴歸時爲相對迴歸零點的顯示百分數 | 普通類型 `/100`；比值類型先還原爲絕對顯示比值，再 `/rateMultiply`，固定 12 位 |
| `stepOpen[].position` / `stepClose[].position` | 百分數 | 無迴歸時爲顯示比值；有迴歸時爲相對迴歸零點的顯示百分數 | 普通類型 `/100` 固定 4 位；比值類型 `/rateMultiply` 固定 6 位 |
| `regressionValue` | — | 迴歸零點 `R`，以當前顯示單位保存；換算成本項目的基礎比值時爲 `R / ms(rateMultiply)` | Astro 保存時保留正數 `R`，不再 `/rateMultiply` |

編輯/複製回填時執行相反換算。`SR/FR` 的迴歸模式會把絕對顯示比值 `r * ms(rateMultiply)` 與零點 `R` 通過 `Is()` 轉成相對百分數，保存時再用 `dn()` 還原絕對顯示比值併除以 `ms(rateMultiply)`。因此 QUICK-COPY 的 `openPosition`/`closePosition` 已經是 Astro 的存儲值，導入本項目基礎比值時應原樣讀取；`regressionValue` 是例外，若本項目使用基礎比值語義，應讀取 `R / ms(rateMultiply)`。SDK 示例也遵循同一邊界：`SourceCode/astro/Docs/STEP.md` 的 SF 示例基礎開/清倉值是 `10`/`-10`，其 `stepOpen`/`stepClose` 另列 `0.01`、`0.02` 等階梯閾值；SR 示例需結合顯示倍率解釋。

`rateMultiply` 是顯示單位選擇器，不是另一套執行比例。前端 `ms()` 的精確映射爲 `T=1e12`、`B=1e9`、`M=1e6`、`K=1e3`、`1=1`、`1/K=1e-3`、`1/M=1e-6`、`1/B=1e-9`、`1/T=1e-12`，未知值也按 `1` 處理；`cs(value, unit)` 只是先 `parseFloat` 再乘該因子。`SR/FR` 表單回填時把 `openPosition`/`closePosition` 存儲值乘以 `ms(rateMultiply)`；`regressionValue` 回填爲存儲的 `R` 本身，切換倍率時才按新舊倍率調整。保存時開清倉等條件除以同一因子並固定精度，而 `regressionValue` 由 `$u()` 保持正數原值。因此不能把迴歸零點 `R` 當作普通未縮放基礎比值。

## 階梯、定時調參和狀態

階梯保存邏輯位於約 85,100–88,800 字節，最多允許 500 條。相鄰階段必須滿足：

- 開倉：`SR/FR` 的下一階段比值更小；普通類型的下一階段百分比更大；兩者的下一階段持倉額度都必須更大。
- 清倉：`SR/FR` 的下一階段比值更大；普通類型的下一階段百分比更小；兩者的下一階段持倉額度都必須更小。
- 任何階梯開啓時，已有 `adjustParams` 都會被拒絕，錯誤爲“梯度模式無法使用定時調參”。

定時調參窗口 `Ru` 位於約 49,700–54,000 字節。它要求未來的毫秒時間戳，並至少提供一組參數：開/清倉差價同時提供，或最小/最大單筆額同時提供；兩組都可以同時提供。差價必須滿足 `open > close`，最小單筆額至少爲 6，最大值必須不小於最小值。保存形如：

```json
{"ts":"未來毫秒時間戳","openPosition":"0.xxxx","closePosition":"0.xxxx","minNotional":"整數","maxNotional":"整數"}
```

當清除已經到期的調參時，前端會把卡片 `status` 設爲 `false` 後再更新；這只是前端可見行爲，後端和策略運行時的完整切換順序無法由 `.jsc` 快照確認。

開始時間保存爲字符串毫秒時間戳。新值早於當前時間時彈出確認；調成 `0` 不要求確認。卡片顯示會把 `0` 渲染爲 `--`，過去的時間使用灰色樣式。

## 止損、價格報警和快捷操作

- 止損提示：`SR/FR` 爲“觸發止損時自動減倉並禁開”；普通類型爲“實時清倉差價大於此值時減倉止損，並禁開”。無迴歸的 `SR/FR` 止損必須爲正比值；有迴歸或普通類型的表單範圍爲 `-1000%` 到 `1000%`。保存單位見上表。
- `priceAlert` 是當前卡片的價格漲跌幅報警閾值，最小 `0.01%`，並可勾選 `priceAlertOnlyRise`；該卡片值覆蓋全局報警規則。`greaterPriceAlert`/`lessPriceAlert` 在比值模式下要求換算後的比值爲正，無迴歸範圍約束爲正值，有迴歸時百分比必須在 `(-200%, 200%)` 內。
- 快捷一鍵開清倉設置 `oneClickCreateClear` 默認開啓；設置頁明確警告易誤觸。普通類型的快捷開倉/清倉通過 `openPosition/closePosition` 各加減 10 個百分點並清空階梯；精確到邊界時寫入 `open=-9.9999,close=-10`（開倉）或 `open=10,close=9.9999`（清倉），並清除 `startTime`。比值類型使用極大/極小哨兵值：開倉 `99999998/99999999`，清倉 `0.00000001/0.00000002`，同時清階梯並清除開始時間。
- 快捷操作調用配置更新 `Ss`，不是獨立下單接口；`oneClickLargeRange` 默認關閉，開啓後快捷操作把 `minNotional/maxNotional` 設爲 `2000/4000`。因此本項目移植時不能把該 UI 動作解釋成繞過策略執行合同的直接訂單命令。

## 後端可確認範圍和待確認項

`astro-server/src/routes/config.jsc` 的字符串（`strings` 可見）列出這些字段和錯誤邊界：`openPosition`、`closePosition`、`maxTradeUSDT`、`minNotional`、`maxNotional`、`stopLoss`、`stepOpen`、`stepClose`、`priceAlert`、`priceAlertOnlyRise`、`adjustParams`、`usdcNoTrade`、`greaterPriceAlert`、`lessPriceAlert`、`fullToDisableOpen`、`aMarketSymbol`、`bMarketSymbol`、`status`、`disableOpen`、`disableClose`；也列出普通類型 `-10..10`、比值類型正數、金額下限及 FF/FR 市場標識錯誤。字符串還表明 `adjust.openPosition/closePosition` 在服務端按 `-10..10` 檢查，普通開清倉同樣按 `-10..10` 檢查，`maxTradeUSDT` 下限爲 10。

這些字符串能夠證明字段存在和錯誤提示，不能證明運行時保存、策略消費、訂單確認、到期調參或止損後禁開是否完全遵循前端提示。`strategy-SF.jsc`、`strategy-FF.jsc`、`strategy-FS.jsc`、`strategy-SR.jsc`、`strategy-FR.jsc` 和 `ratio-price-alert.jsc` 均爲編譯數據；本輪沒有可審閱的後端源碼或端到端運行憑據。`new-trade-card-auto-delete.jsc` 只暴露了 `MAX_MINUTES`、交易/倉位探針和無交易卡自動刪除標記，不能推出 `preventAutoDelete` 字段的可用語義。

## 追加專題證據

| 功能 | 前端已見行爲 | API、配置或底層證據 | 後端確定性 |
| --- | --- | --- | --- |
| `boostMode` / `slowMode` | 卡片表單有兩個互斥勾選項；保存歸一化爲布爾值，若同時爲真則保留 `slowMode=false`。新卡的 `boostMode` 默認 `false`，`slowMode` 取本地模板；QUICK-COPY 只從本地模板取 `slowMode`，複製內容中的兩個值都不恢復。中文標籤分別是“搶單模式（滑點高，謹慎啓用）”和“慢速開單模式（滑點低）”。 | 09-16 已補充 V8 字節碼靜態反彙編，確認五種 strategy 的 `pointCacheTime` 以及共享 `areBooksFresh` 的模式分支，見文末。 | 模式影響機會等待與盤口時效倍率；不切換共享 BBO 定量，Binance Futures 普通交易固定 MARKET。其他交易所訂單類型未據此泛化。 |
| `disableOpen` / `disableClose` | 表單字段名和“禁開/禁清”標籤已見；普通類型勾選 `disableOpen` 會把 `openPosition` 顯示/寫成 `999`，比值類型不做這一步。卡片對應一側禁用時顯示 `--`；快捷開倉/清倉會清除對應禁用標誌。 | `config.jsc` 字符串包含 `status`、`disableOpen`、`disableClose` 及 `SET-DISABLE-OPEN` 符號。 | 可確認字段和部分命令/顯示證據，不能確認後端實際攔截時點、禁清執行或與策略狀態的完整關係。 |
| 風險數據展示 | 配對卡片從 props 接收倉位、均價、最大倉位、MMR、爆倉/風險值等；`/ws/logs` 解析 `POSITION`、`AVG-OPEN-PRICE`、`AVG-CLOSE-PRICE`、`MAX-POS`、`REALIZED-PROFIT`，並把 MMR、價格和爆倉數據寫入 `window[exchange]` 全局緩存供卡片讀取。 | 風險值來源是日誌流解析器和瀏覽器內存緩存；未找到可將這些字段認定爲權威賬戶事實的統一 API 證據。 | 這是展示來源，不能據此推出風險計算、刷新時序或賬戶權威語義。 |
| 歷史記錄分頁 | 盈利頁狀態默認爲 `page=1,pageSize=20`，可選 10/20/50/100，翻頁重新請求；累計圖表按月以 `pageSize=200` 從第 1 頁持續取到 `total`。歷史告警接口一次取回，標題雖寫“最近100條”，表格由前端按 10 條分頁。 | 盈利請求爲 `GET /api/config/get-profit?pageSize={size}&page={page}`，可附年/月/日；告警爲無參數的 `GET /api/config/get-history-warnings`。本輪未觀察到通用歷史分頁接口。 | 只能確認上述兩個 admin API 的分頁/非分頁形態，不能泛化成所有歷史數據都支持服務端分頁。 |
| tick / lot / `minNotional` 刷新 | admin 卡片/API 資源中未找到 `tickSize`、`lot`、`stepSize` 等行情元數據字段；`minNotional`/`maxNotional` 是 `/api/config` 卡片配置並可編輯，調參邏輯據卡片 `minNotional` 和倉位計算下一檔。 | `coin-instruments.jsc` 字符串出現 `formatPrecisionToStepSize`、`lot_size`、`min_size`、`min_notional`、`LOT_SIZE`、`MARKET_LOT_SIZE` 及交易所 instrument REST URL，並有 `initCoinInstruments()` 的 cache-hit 跳過網絡分支。 | 只能確認元數據名稱、來源類型和緩存命中分支；未能從編譯數據確認刷新間隔、啓動外觸發器或緩存失效條件。 |

## 給本項目實現的驗收邊界

1. 解析器應保留十進制字符串的精度，先做類型、交易所、名稱和數值方向校驗，再用本地 `RegisteredMarketView` 精確匹配 A/B Future 合約；同一基準資產存在多個合約時必須要求顯式 `aMarketSymbol`/`bMarketSymbol`，不能按第一個結果選擇。
2. FR 導入至少應映射 `name`、A/B 交易所和合約、`openPosition`、`closePosition`、`regressionValue`、`rateMultiply`、`leverage`、`minNotional`、`maxNotional`、`maxTradeUSDT`。Astro 的 `openPosition`/`closePosition` 存儲值可原樣作爲基礎比值，`regressionValue` 則應按 `R / ms(rateMultiply)` 轉爲基礎迴歸零點；表單顯示單位應與本項目內部 ratio 語義一致，不能把 Astro 的倍率顯示值誤當作普通百分數。
3. 導入得到的是未保存表單草稿時，應明確提示“尚未保存”，且不能創建訂單、倉位、Intent、補倉任務或把 Astro 的 `status` 恢復爲啓用。保存仍必須經過本項目的控制面和套利下單合同。
4. 對 Astro 導入中存在但本項目未映射的啓用字段（例如 `priceAlert`、`adjustParams`、`disableOpen/disableClose`）應報出字段名並要求用戶在本項目內重新設置；倉位階梯已映射到 FR `PositionLadder`，不再作爲未支持字段。靜默丟棄會造成策略語義變化。動態倉位和收益字段必須拒絕或忽略並給出清晰提示。
5. 迴歸 FR 的驗收至少覆蓋：普通比值、帶 `regressionValue`、顯式交割合約名、同基準資產多合約、交易所能力不匹配、`open >= close`、非正比值、金額下限、JSON 前綴/空白和精度保留。後端 `.jsc` 字符串不能代替本項目的保存與策略行爲測試。

## 雙向持倉專題（2026-09-15）

`SourceCode/astro` 安裝說明明確要求 Bitget、OKX、Gate、Aster 合約啓用雙向；Bybit 安裝項強調全倉，Binance 安裝項強調統一賬戶，不能只靠這兩項文字推斷其全部持倉模式行爲。

編譯後端的可見字符串包含 Binance `setBinancePositionSide`、`/papi/v1/um/positionSide/dual`、`dualSidePosition=true`；OKX `setHedgeMode`、`/api/v5/account/set-position-mode`、`long_short_mode`；Aster `/fapi/v3/positionSide/dual`；Gate CrossEx 賬戶模式 `DUAL` 及設置入口；Bybit 則存在 `positionIdx` 方向映射。這些內容說明實現包含模式設置/方向編碼能力，不能單憑字符串確認設置調用是否在每次啓動實際執行、失敗後如何處理。Hyperliquid 沒有雙向模式證據，Kraken 不在該 Astro 實現範圍。

本項目採用用戶明確選擇的“支持雙向的合約要求雙向，由程序檢查提示、用戶在交易所切換”，不移植自動改賬戶模式。保留本項目六邊形分層、Tick 驅動、獨立補倉和精確賬戶倉位；具體實現以[當前執行契約](../order-execution.md#雙向持倉要求2026-09-15)爲準。離線編碼與模式迴歸不能替代各交易所真實雙向成交驗收。

## 09-16 補充：三種模式與 BBO 定量的字節碼證據

對 v1.8.16 的 SF/FF/FS/SR/FR、`strategy-utils`、`utils/frequency-monitor` 與 Binance Futures 下單模塊，使用與發佈腳本一致的 Node 23.11.1 加載 cachedData，並遞歸靜態打印 `SharedFunctionInfo` / `BytecodeArray`。只取得 CommonJS wrapper，未調用 wrapper 或初始化交易程序；沒有發起真實訂單。此證據替代上文模式一行的“後端待確認”，不擴大到其他尚未檢查功能。

- 五種 strategy 的 `pointCacheTime`：boost 直接返回 true；標準 delay=111ms；慢速 SF/FF=288ms，FS/SR/FR=222ms。緩存超時爲慢速 SF/FF 20s，其餘 60s；超時更新 ts 並 false，不足 delay 爲 false，通過時寫 `ts=now-delay` 並 true。它是機會時間緩存，不能描述成連續信號確認、多點確認或固定每單間隔。
- `areBooksFresh`：讀取兩腿 book.ts，先拒絕超過 `Date.now()+AVG_TIME_DIFF+2000ms` 的未來時間；每個組合創建兩個 `FrequencyMonitor(100)`。`addTimestamp` 忽略與末尾差值≤0的時間；窗口滿後覆蓋最早樣本；平均間隔是 `(末尾-開頭)/(count-1)`，不足兩項爲0。按平均間隔分檔的年齡/時間差基礎值以及 HL 特例，最後乘 boost 1.5、slow 0.6 或標準1。數值映射已轉寫至[生產合同](../strategy-consumption.md#三種交易模式2026-09-16)。
- `getOrderBookPrice` 讀取相應方向的 `dList[0]` 和 `dMap.get(price)`，沒有逐檔累計或 VWAP。普通 `properCount` 讀取兩腿可執行首檔的較小數量，低於 minQty 仍取 minQty，覆蓋 maxQty 取 maxQty，否則取 `floor(depth/minQty)*minQty`；三模式共用。
- `binanceFutureTrade` 普通分支拼接固定 `type=MARKET&quantity=`，數量動態生成，沒有 `price` 或 IOC 參數；boost/slow 不進入該適配器。真實交易所成交、其他交易所訂單類型及延遲效果沒有據此驗證。

本項目按用戶選擇保留 IOC 和滑點，僅引入模式、共享 BBO 定量和機會時間規則；接收 TTL、既有累倉/清倉階段、賬戶權威確認和 Episode 約束繼續生效。因生產未採用 Astro 全局時鐘偏移估計，源時間檢查直接參照本機時間。這些偏差是顯式移植邊界，不宣稱完整復刻 Astro 策略。
