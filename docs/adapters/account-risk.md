# 賬戶與持倉風險數據契約

2026-09-11，`codex/pwa-tabs` 工作區。以下是代碼接入契約，不代表已部署或通過真實賬戶驗收。

## 複用邊界

沿用 `AccountSnapshotPort / AccountEventStreamPort → AccountSupervisor → AccountMirror`。不新增風險 Adapter、獨立賬戶連接、逐卡定時器或目錄全量輪詢。`AccountPosition.risk_metrics` 按精確 `AccountScope + MarketType + instrument + PositionSide` 保存；`AccountRisk.risk_metrics` 按賬戶/產品保存，不能當成單倉風險。

公開檔位屬於 `InstrumentMetadata.maintenance_margin_tiers`，由原公共行情 Adapter 的 metadata 支線寫入現有 `MarketStore`；不同賬戶共用同一交易面規則。Bybit 與 Hyperliquid 按 desired instrument 每 5 分鐘刷新，複用原訂閱 watch、併發上限、取消與 Store 退訂清理。Hyperliquid 在產品 Source 內按 DEX 合併 metadata 請求，一批規則供該 DEX 所有受管幣對複用，緩存保留原始時間且不會隨每個幣對讀取續期。主元數據失敗沿用原退避；可選檔位請求失敗不阻斷交易品種規則，只標檔位不可用並在下一輪刷新重取。目錄發現不會創建風險查詢；策略卡片只是讀內存。

Binance PM 的 `totalAvailableBalance` 在官方示例及部分賬戶爲空；空值不生成可用額度指標，也不通過錢包/權益推導或製造永久開倉阻塞。未獲得可信額度時仍由交易所原生風控拒絕並向卡片顯示實際原因；已獲得額度後發生的緩存失效，繼續等待後臺新觀測。

## 統一信封

```json
{
  "kind": "maintenance_margin_rate",
  "value": "0.015",
  "currency": null,
  "margin_mode": "isolated",
  "observed_at_ns": 1000000000,
  "reference_observed_at_ns": null,
  "source": "REST position endpoint"
}
```

示例爲虛構數據。身份由外層 PositionKey/AccountRisk 提供；數值使用 Decimal 字符串。金額必須帶幣種；比率 `0.015` 爲 `1.5%`；API/Domain 的 ADL 保留原生 `0–4`、`1–5` 或 `0–1` 刻度，不改寫底層數值。前端按原生等級佔滿檔比例顯示百分比：`0–4` 爲 `value / 4 × 100%`，`1–5` 爲 `value / 5 × 100%`，`0–1` 爲 `value × 100%`；最多兩位小數，懸停保留原始刻度和來源。這是顯示換算，不是爆倉概率，也不改風險閾值或交易行爲。`available_margin` 表示賬戶後臺幀報告的可用開倉保證金額度，不由錢包餘額或維持保證金推算；沒有可信原生字段時不僞造數值。`account_maintenance_ratio` 越大越危險，`account_equity_to_maintenance` 越小越危險。原 `liquidation_probability` 只保留舊 Formula 兼容語義，不用於新展示、不更改現有下單行爲。

幀中沒有某個 kind 表示此次未提供，保留該指標原時間；顯式 `value:null` 清除舊值。相同 kind 僅接受不早於當前觀測的數據；總幀仍先經過既有版本/快照 checkpoint 准入。空倉、OneWay 方向切換、已知保證金模式改變時不繼承舊風險；產品停止且生產者結束後清理風險元數據，不動倉位數量、訂單和 Intent。

賬戶觀測 TTL 爲 90 秒（正常 30 秒校正的三倍）；檔位有效期 15 分鐘。檔位派生 MMR 同時校驗持倉原生 tier ID 或名義價值的 90 秒時效和規則的獨立 15 分鐘時效。引擎優先使用交易所選定的 ID；無 ID 時才使用幣種匹配的 `position_notional` 與公開檔位的含下界區間，不用持倉保證金/名義價值反推 MMR。斷線不會把舊值更新成“剛剛”。過期值保留來源和時間，但 API 的 `value` 返回 null、`status=stale`。

## 接入範圍與單位

| 來源 | 歸一化內容 | 邊界 |
|---|---|---|
| 已有各賬戶 Adapter 的 `liquidation_price` | 強平價格觀測 | 複用原字段；零或負數不是有效價格。未實現該字段的產品仍缺失。稀疏 WS 不刷新舊 REST 值時間。 |
| Binance USDⓈ-M `/fapi/v3/account` + `/fapi/v2/positionRisk` | `maintMargin` 金額、`liquidationPrice`、`markPrice`、原生 `notional`；`assets[].availableBalance` 按資產作爲可用保證金（開倉按名義 ÷ 槓桿檢查） | 按 symbol 與 BOTH/LONG/SHORT 精確匹配；可選風險請求失敗不阻斷原賬戶快照，不能用餘額推算強平價。 |
| Binance Portfolio Margin `/papi/v1/um/positionRisk` + `/papi/v2/um/account` + `/papi/v1/account` | UM 原生強平價/標記價（僅存在時）、賬戶 detail 的 `maintMargin` 金額和 `notional`、賬戶級 `uniMMR` → `account_equity_to_maintenance`、非空 `totalAvailableBalance` USD | detail 只補充同 symbol/positionSide 的風險字段，不覆蓋原數量；`uniMMR` 保留原生權益/維持保證金方向，由 Engine 取倒數；`accountEquity` 仍是獨立錢包權益，不冒充該風險指標或單倉指標。PM `totalAvailableBalance` 爲空時保持 unavailable；不從 `accountEquity`、`accountInitialMargin` 或 `totalMarginOpenLoss` 猜算可用保證金。 |
| Binance FAPI/PAPI UM `leverageBracket` | 按原生名義價值匹配 `maintMarginRatio`；賬戶專屬 `notionalCoef` 調整邊界 | 賬戶產品內緩存簽名批量響應，不放進所有賬戶共享的 MarketStore；不使用 `maintMargin / notional` 冒充檔位率。 |
| Binance FAPI/PAPI UM `adlQuantile` | 0–4 原始排位，BOTH/LONG/SHORT 各自匹配 | HEDGE 只是模式標識，不作爲等級；批量讀取，不逐幣請求。 |
| Bybit `/v5/position/list` / private position | `liqPrice`、`markPrice`、`positionMM` 金額、`adlRankIndicator` 1–5、`riskId` | USDT/USDC position bulk 必須完整分頁，不能把未讀到的下一頁當成空倉。組合保證金空值保持不可用。 |
| Bybit `/v5/market/risk-limit` | `id → maintenanceMargin` 原生檔位率 | 按持倉明確 riskId 匹配，不以 `positionMM / positionValue` 冒充檔位率。公開規則不按賬戶重複緩存。 |
| Bybit wallet | `accountMMRate`、`totalMaintenanceMargin` USD、`totalAvailableBalance` USD | 前者賬戶比例，後兩者分別是賬戶維持保證金和官方賬戶可用餘額；只映射數值 `totalAvailableBalance` 爲可用保證金，不使用幣種錢包餘額替代；逐倉模式不適用賬戶總額，原生空字符串不生成保證金額度門禁。 |
| Gate Futures `/futures/usdt/accounts`、Unified `/unified/accounts`、CrossEx `/crossex/accounts` | classic `available` → USDT；Unified `total_available_margin` → USD；CrossEx `available_margin` → USD | 僅保存交易所原生可用開倉保證金額度；Unified/CrossEx 不與錢包餘額或維持保證金相減，缺字段保持 unavailable。 |
| Aster Futures `/fapi/v3/balance` | 每個餘額行的 `availableBalance`，幣種爲同一行 `asset` | 只在 Futures 快照中映射原生可用餘額；按資產分別保存，不推導統一 USD 保證金額度。 |
| Kraken Futures `/derivatives/api/v3/accounts` | `accounts.flex.availableMargin` → USD | 僅把 `flex.availableMargin` 作爲 Kraken Futures/Swap 賬戶原生可用保證金；Spot 快照不僞造該指標，不從 `marginEquity` 或 `maintenanceMargin` 推導替代值。 |
| Bitget UTA current-position | `liqPrice`（兼容 `liquidationPrice`）、`markPrice`、`mmr` | 這裏的 mmr 是持倉維持保證金率；不是 account/assets 中同名的金額。 |
| Bitget UTA account/assets | `mmr` USD 金額、`mgnRatio` 原始比例、`max(effEquity - imr, 0)` USD | UTA REST/WS 的 Futures/Spot 共用解析；`mgnRatio` 爲賬戶風險率，越大風險越高，0.125 顯示 12.5%；官方把 `effEquity` 定義爲可用於現貨/永續全倉的有效保證金、把 `imr` 定義爲 USD 總初始保證金，因此兩者差值作爲剩餘可用額度；僅兩字段都存在時才更新，增量幀缺字段不清除已有值。不把 `positionMgnRatio` 分發成每個倉位的 MMR。 |
| Bitget Classic account REST/WS | `marginCoin` 對應的 `available` | 按原生保證金幣種保存；不把 `unionMm` 絕對金額當作比率，或把 position 行的可用持倉量當成賬戶保證金。 |
| Bitget Classic position / private account | 倉位 `keepMarginRate` 檔位維持保證金率；REST `marginRatio` 與 account WS `crossedRiskRate` 賬戶風險率 | 兩個賬戶風險字段統一爲原生 `AccountMaintenanceRatio`；`keepMarginRate` 仍只用於持倉 MMR，Classic 本輪沒有 ADL。 |
| OKX account balance / private account | 賬戶級 `availEq` USD 與 `details[].availEq` 幣種金額 | 兩處均是官方可用權益字段；優先保留賬戶 USD 總值及其它幣種明細，賬戶總值有效時跳過 USD 明細以避免同一 kind/currency 的範圍衝突。單幣種賬戶的頂層空字符串不生成 USD 額度，仍讀取有效幣種明細。`availBal` 是現金可用額，不冒充衍生品保證金。REST 與 WS 複用同一 parser。 |
| Bitget UTA `/api/v3/position/adlRank` | 按 symbol、marginCoin、holdSide 匹配的 0–1 原生 ADL 指標 | 賬戶批量只讀補充請求；失敗不阻止倉位/餘額同步，缺失不填零。 |
| Hyperliquid `clearinghouseState` / `allDexsClearinghouseState` | `liquidationPx`、`positionValue` 原生名義價值、`leverage.type` 模式 | REST 與私有流複用同一映射；保留完整 `xyz:COIN` 標識，不把同名主 DEX 倉位混用；顯式 null 清空強平價。mark 繼續使用原公共行情。當前沒有可信的統一賬戶可用保證金額度字段，不填 `available_margin`，繼續由原生下單拒絕兜底。 |
| Hyperliquid `metaAndAssetCtxs.marginTables` | `marginTableId` 對應各檔 `lowerBound`、`1 / (2 × maxLeverage)` 維持保證金率 | 使用原生名義價值選擇含下界檔位，非用戶配置槓桿；缺表/錯誤檔位不估算。這裏只展示當前檔位率，不推算強平價。 |
| Hyperliquid classic cross pools | 各 DEX 的 `crossMaintenanceMarginUsed / crossMarginSummary.accountValue` 中最大值 | 來源註明最差 DEX；不跨池加總，不當單倉 MMR，保留大於 100% 的值。時間採用全部輸入最早觀測；有維持保證金但權益無效時整項不可用。統一/組合賬戶不套用 classic 公式。 |

首批風險檔位範圍爲 Binance、Hyperliquid、Bybit、Bitget；並不表示每家每種賬戶模式都提供所有指標。Gate、Aster、Kraken 的 `available_margin` 僅按上表原生賬戶字段接入，不擴展爲統一餘額公式。Hyperliquid 官方賬戶接口未覈實到當前 ADL 排位字段，本輪保留“未採集”；已發生的 ADL 成交事件仍走原事實鏈路，不能代替當前排位。Bitget Classic 本輪同樣不提供 ADL。其他交易所繼續複用已有強平價。

Binance 本輪覆蓋 USDⓈ-M 普通賬戶與 Portfolio Margin UM 的持倉指標，並把 PM `uniMMR` 作爲賬戶級 `AccountEquityToMaintenance`；私有 `riskLevelChange.u` 與 REST 使用相同映射。普通 USDⓈ-M 不使用 `totalMaintMargin` 或餘額公式推算賬戶風險比例。可選賬戶級批量請求均有 5 秒超時並複用原簽名 Client；檔位成功緩存 5 分鐘、失敗重試間隔 30 秒，ADL 成功/失敗均合併 30 秒，保留觀測原時間；請求失敗不打印原私有響應。幣對數量不會增加批量 HTTP 請求數量，也沒有隻處理前若干幣對的截斷。

Hyperliquid REST 複用舊賬戶風險校正已需讀取的 clearinghouse 響應，刪除重複的 default DEX/spot 查詢；classic 仍保留舊 Formula 所需的全 DEX 輸入，最大 8 路併發，統一賬戶只讀取所需倉位 DEX。永續私有流在原連接中使用官方 `allDexsClearinghouseState` 單訂閱，受管幣對增加不增加連接或訂閱；只有 default DEX 發佈舊 USDC 餘額，HIP-3 餘額不冒充同一賬戶錢包。新賬戶風險比只由完整 REST 校正產生，增量倉位消息不刷新它的時間。

本輪不改變賬戶校正節拍：常規產品 30 秒、Hyperliquid 5 秒。展示風險信封的 90 秒 TTL 不改變執行側賬戶健康門限。Hyperliquid metadata 按 DEX 緩存成功響應 5 分鐘，失敗合併 5 秒，避免多個幣對把同一失敗批次變成逐幣重試；緩存隨 Source 銷燬，後續讀取會移除過期 DEX 條目。

Bybit `accountMMRate` 保留原生賬戶維持保證金率，不能標爲簡單的維持保證金/總權益：全倉分母是保證金餘額經 Haircut Loss、Order Loss 調整；組合保證金使用經抵押價值調整的權益與對應修正項。參見[官方賬戶公式](https://www.bybit.com/en/help-center/article/Glossary-Unified-Trading-Account)。

官方依據：[Bybit 持倉](https://bybit-exchange.github.io/docs/v5/position)、[Bybit wallet](https://bybit-exchange.github.io/docs/v5/account/wallet-balance)、[Bybit 風險檔位](https://bybit-exchange.github.io/docs/v5/market/risk-limit)、[Bitget 持倉與 ADL](https://www.bitget.com/docs/catalog/trading/position-management)、[Bitget UTA account channel 字段](https://www.bitget.com/docs/uta/websocket/private/Account-Channel)、[Bitget Classic account channel 字段](https://www.bitget.com/api-doc/classic/contract/websocket/private/Account-Channel)、[Bitget 賬戶資產](https://www.bitget.com/docs/catalog/account/assets-balance)、[OKX account balance 與 availEq](https://www.okx.com/docs-v5/en/#trading-account-rest-api-get-balance)。

Hyperliquid 官方依據：[永續賬戶與 metadata](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint/perpetuals)、[保證金檔位公式](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/margin-tiers)、[私有訂閱結構](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/websocket/subscriptions)。

Binance 官方依據：[USDⓈ-M 賬戶與檔位](https://developers.binance.com/en/docs/catalog/core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/account)、[USDⓈ-M positionRisk/ADL](https://developers.binance.com/en/docs/catalog/core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/trade)、[Portfolio Margin UM 賬戶/檔位](https://developers.binance.com/en/docs/catalog/advanced-trading-derivatives-trading-portfolio-margin/api/rest-api/account)。

Gate、Aster、Kraken 可用保證金字段官方依據：[Gate Unified 賬戶](https://www.gate.com/docs/developers/apiv4/en/unified/)、[Aster Futures Account & Trading](https://asterdex.github.io/aster-api-website/futures-v3/account%26trades/)、[Kraken Futures Get wallets](https://docs.kraken.com/api-reference/account-information/get-wallets)。

## 強平距離與展示

- 多倉：`(mark − liquidation) / mark`；空倉：`(liquidation − mark) / mark`。使用原生方向，不使用配置腿角色推斷方向；保留負號，不取絕對值。
- mark 優先採用通過現有行情 TTL 的 TickStore MarkPrice，否則可使用仍有效的賬戶 mark 觀測；不回退到 LastPrice 或 entryPrice。強平價依賴賬戶模式，尤其全倉只是交易所當前估算，不是固定清算承諾。
- 兩個輸入、非零倉位或真實方向缺失時不計算；沒有統計“爆倉概率”。頁面使用“強平距離”名稱。
- `HedgingReadView.long/short.risk` 返回 `positionState`、`positionMetrics`、`accountMetrics`、`liquidationDistance`；每項包含統一信封與 `status=fresh/stale/unavailable`。未返回某項表示未採集，不表示零風險。普通現貨標不適用，空倉不顯示舊持倉風險；空倉賬戶仍可有賬戶風險。
- API 不發交易所請求、不持久化該派生視圖；前端複用原列表刷新，懸停顯示來源、時間、模式和比率方向。

卡片按倉位事實區分三種缺值：`flat` 顯示“無持倉”，表示該方向已確認數量爲 0，強平價、持倉 MMR 和 ADL 不適用；`unavailable` 顯示“未同步”，不能當成零倉位；`active` 但缺少某項官方指標才顯示“未採集”。賬戶級風險單獨讀取，不因某方向無持倉而清空。完整快照只返回另一方向時，由共享 Mirror 按精確 instrument 覆蓋和版本准入補齊已確認零倉位；不能拿 Long 的指標冒充 Short，也不能用私有流增量缺失推斷零倉位。

## 驗證與上線

2026-09-11 缺失方向修正：共享 Mirror 迴歸覆蓋八個 Venue、首次缺側、範圍外 instrument、請求期間新私有幀/Intent 與 OneWay/雙向鍵切換；控制 API 迴歸區分已確認零與未知，UI 風險專項驗證“無持倉 / 未同步”及賬戶指標不隨單倉清空。workspace 839 項測試通過、22 項忽略，Clippy、格式與執行合同檢查通過；PWA 構建和只讀 mock 瀏覽器專項通過。未對八家交易所進行真實賬戶全覆蓋驗收，構建仍有既有大 chunk 提示。

本機已構建並重啓原後端：只讀瀏覽器確認頁面 HTTP 200、風險區顯示“無持倉”，API 對應方向爲 `positionState=flat` 且權威數量爲零；另一方向的非零持倉仍保留於鏡像。四個賬戶運行時均 running，瀏覽器頁面錯誤和寫請求均爲零，原策略保持 disabled。此驗收證明缺側狀態修復，不代表所有 Venue/模式的風險指標都已實盤驗收；未發佈生產。

2026-09-11 14:07 本機啓動補驗：從 PWA 工作區重新構建並通過原 systemd 服務重啓。`8787` 同源頁面 HTTP 200，瀏覽器 10 秒收到 133 個 WS 幀，頁面錯誤和寫請求均爲 0；策略兩腿已返回 `risk`。當前停用策略兩腿 `positionState=unavailable`，說明尚無對應權威倉位快照，不能把視圖默認數量 0 當成已確認空倉；本次不構成非零持倉指標的逐項實盤驗收。

離線檢查覆蓋原生單位、不同 ADL 刻度、空值/稀疏更新、過期、跨賬戶隔離、關閉清理和多空距離。`node scripts/test-risk-display.mjs` 驗證顯示語義；構建 PWA 後，`node scripts/test-ui-workflow.cjs --risk-only` 複用原 mock 服務與 Playwright，驗證卡片口徑、響應式佈局、無寫操作與無外部請求（瀏覽器路徑環境變量沿用完整工作流腳本）。無需新數據庫 migration 或憑據；不能爲 ADL 失敗自動更改賬戶權限。真實賬戶驗證和生產服務重啓獨立進行，不通過下單驗證只讀字段。

2026-09-11 首批四所離線結果：workspace 819 項測試通過、22 項聯網等測試忽略；Clippy `-D warnings`、格式與執行合同檢查通過；PWA 構建、格式化斷言與風險卡片專項通過（含 1366/1514×768 兩排、1066/390 寬度無橫向溢出）。新增檢查包含 Binance PM 兩份響應精確合併、賬戶檔位係數與緩存原時間，以及 Hyperliquid 全 DEX 倉位隔離、metadata 緩存和檔位邊界。完整 UI 工作流此前在歷史圖表“一分鐘刷新只讀取尾部”的斷言失敗，本輪未重跑完整工作流，未宣稱全流程通過。構建仍有既有大 chunk 提示。僅只讀覈對過 Hyperliquid 公共 metadata；未重啓實盤，未使用真實賬戶驗收。

2026-09-13：按 [Bitget UTA 保證金說明](https://www.bitget.com/en-CA/support/articles/12560603839176) 補齊原生賬戶風險率。Classic `crossRiskRate` 的產品口徑仍待覈實，本輪不映射；UTA 缺少有效單倉強平價時保持未知，不由賬戶風險率反推。REST 兼容強平價直接複用持倉風險解析結果，與私有流保持相同別名、無效值語義。

空字段模式依據：[Bybit wallet 的賬戶級字段不適用於逐倉](https://bybit-exchange.github.io/docs/v5/account/wallet-balance)、[OKX balance 的適用賬戶級別與空字符串](https://www.okx.com/docs-v5/en/#trading-account-rest-api-get-balance)。REST/WS 共用對應 parser，空字符串不冒充餘額爲零，也不遮蓋可用幣種明細。
