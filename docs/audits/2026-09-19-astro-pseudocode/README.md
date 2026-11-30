# Astro v1.8.16：按配對模式、交易所和幣對展開的僞代碼

這份拆解把一次交易連接成：**配對定義 → 方向盤口 → 條件與數量 → 交易所請求 → 訂單確認/恢復**。模式決定交易意圖，交易所模塊決定怎樣發送，兩者的組合纔是一條完整執行路徑。

這是 `SourceCode/astro` 中 v1.8.16 發佈包的靜態行爲記錄，不是 arbitern 的生產合同或移植方案。未啓動 Astro、未連接賬戶、未下單。

版本更正（2026-09-19）：用戶使用的 **v1.9.16 有 SF、FF、FS、SR、FR、SS 六種類型**；SS 是現貨/現貨，官方從 v1.9.4-beta1 開始加入。調查樣本已升級並與舊包並存，見 [v1.9.16 六類型與 SS 覈對](../2026-09-19-astro-v1.9.16-types.md)。新版已另行完成 [v1.9.16 六類完整調查](../2026-09-19-astro-v1.9.16/README.md)。本目錄的數量、信號、恢復及交易所僞代碼仍對應 v1.8.16；不能把下文五類範圍泛化爲新版 Astro 的能力限制。

## 配對類型的數量

本報告的 **v1.8.16** 樣本能交叉確認 **SF、FF、FS、SR、FR 五種**：該版本 SDK 的 `type` 定義、前端配對選項、後端 `strategy::calculate`、`checkPairAvailable` 都是這五種。此前“第六種尚未識別”的結論現已更正爲版本差異：新版第六種是 SS。標準/搶單/慢速是執行模式，SF 的 AB、FF 的移倉是子分支，不計入類型數量。

| 類型 | A：`buyEx` | B：`sellEx` | 標的配置 | 普通開倉 | 普通平倉 |
|---|---|---|---|---|---|
| SF | Spot | Future | 兩腿使用 `name` | A 買現貨，B 開空 | A 賣現貨，B 平空 |
| FF | Future | Future | 兩腿使用 `name` | A 開多，B 開空 | A 平多，B 平空 |
| FS | Future | Spot | 兩腿使用 `name` | A 開多，B 賣現貨/槓桿幣 | A 平多，B 買回現貨/槓桿幣 |
| SR | Spot | Future | A=`raname`，B=`rbname` | A 買現貨，B 開空；分別定量 | A 賣現貨，B 平空；分別定量 |
| FR | Future | Future | A=`raname`，B=`rbname` | A 開多，B 開空；分別定量 | A 平多，B 平空；分別定量 |

## 文件導航

| 要回答的問題 | 閱讀位置 |
|---|---|
| 每個模式什麼時候開、什麼時候平、每腿下多少 | [模式僞代碼](modes.md) |
| 同幣、異幣、千倍幣、交割、特殊現貨如何解釋 | [幣對解析與組合示例](symbols-and-examples.md) |
| Binance、OKX、Bybit、Bitget、Aster 如何下單 | [主要 CEX](venues-core-cex.md) |
| Gate、Gate CrossEx、HTX、MEXC、KuCoin、Backpack 如何下單 | [其他 CEX](venues-other-cex.md) |
| Hyperliquid、Lighter、OndoPerps、鏈上 DEX、股票/CFD 如何下單 | [DEX 與特殊產品](venues-dex-stock.md) |
| 整體狀態、風控優先級、等待與異常停單 | [前一份狀態機報告](../2026-09-19-astro-open-close-state-machine.md) |

## 每個模式能路由到哪些交易所

表內 A/B 表示**該交易所的對應腿可以到達哪個下單分發分支**，不是所有幣種、賬戶、槓桿和交易時段都可用。實際還必須通過該產品的 instrument 查詢、賬戶初始化、餘額/借幣額度、盤口與通道檢查。FS 的 Spot 路由存在，不等於此交易所提供借幣做空；普通現貨賣出還受庫存限制。

| 交易所內部標識 | Spot 路由 | Future 路由 | SF | FF | FS | SR | FR |
|---|---|---|---|---|---|---|---|
| `binance` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `okx` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `bybit` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `bitget` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `aster` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `gate` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `gc-binance` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `gc-okx` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `gc-gate` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `gc-bybit` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `gc-deribit` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `gc-kraken` | 配置禁止 | 有 | B | A/B | A | B | A/B |
| `gc-hl` | 配置禁止 | 有 | B | A/B | A | B | A/B |
| `htx` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `mexc` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `kucoin` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `bp`（Backpack） | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `hl`（Hyperliquid） | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `lighter` | 有 | 有 | A/B | A/B | A/B | A/B | A/B |
| `ondoperps` | 無 | 有 | B | A/B | A | B | A/B |
| `gatecfd` | 無 | 有 | B | A/B | A | B | A/B |
| `binances`（Binance-s） | 有 | 無 | A | — | B | A | — |
| `bitgetr`（Bitget-r） | 有 | 無 | A | — | B | A | — |
| `jup`（Jupiter） | 有 | 無 | A | — | B | A | — |
| `okxdex` | 有 | 無 | A | — | B | A | — |
| `uniswapv3` | 有 | 無 | A | — | B | A | — |
| `pancakeswapv3` | 有 | 無 | A | — | B | A | — |

例如“SF：Binance → OKX”直接組合 `SF.open` + `Binance.Spot(BUY)` + `OKX.Future(SELL, close=false)`；“FR：OKX BTC → Bybit ETH”組合 `FR.open` + `OKX.Future(BUY)` + `Bybit.Future(SELL)`。每個組合複用同一模式與交易所分支，無需爲上百個笛卡爾組合複製另一套規則。

分發依據：`strategy-utils.jsc::tradeSpot @0–604`、`tradeFuture @0–624`；產品/幣對檢查依據：`utils/coin-instruments.jsc::checkPairAvailable @149–566`。CrossEx 會先於普通 venue 分發，隨後按 `utils/gate-crossex` 的 `GATE_CROSSEX_CONFIG` 限制產品；上表已靜態覈對七個配置對象。未知交易所的分發末尾是 `Debugger; return`，不能視爲通用 REST fallback。

## 證據與僞代碼邊界

後端輸入爲 `.jsc` V8 發佈字節碼，本文不是原作者 JS 源碼。`函數 @數字` 是函數內字節碼偏移；`S/F`、`submit` 等短名是本文的閱讀記號。保留會改變動作的分支，省略字符串日誌、簽名與異常棧格式；標成“待確認”的內容沒有用交易所文檔或當前接口默認值補全。

靜態讀取複用 [dump.py](../2026-09-17-astro-comparison/dump.py) / [load.cjs](../2026-09-17-astro-comparison/load.cjs)，配套 Node v23.11.1。展示反彙編前剔除 `BOILERPLATE` 段，避免舊 `readable.py` 將對象字段的索引誤當函數常量索引；訂單對象常量另讀原始 dump。源文件根目錄是 `SourceCode/astro/releases/v1.8.16/extracted/astro-core/src/`。

已復跑的 11 項離線檢查只覆蓋共享純模塊，不證明所有模式和交易所請求可實盤執行。動態市場清單、賬戶權限、實際成交時序、所有錯誤碼及鏈上最終性未做聯網驗證。
