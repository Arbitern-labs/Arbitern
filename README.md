# arbitern

Astro v1.9.16 收縮分支的範圍、已完成項及剩餘差異見[遷移記錄](docs/astro-convergence.md)。

跨市場套利核心的 Rust Workspace。目前按 arbitern 0.0.80 暴露 8 個邏輯賬戶 Venue、20 個賬戶產品，並支持按 owner 激活的公共行情路由；默認 `markets.json` 爲空、`strategy.json` 爲 `null`，因此新環境啓動後實時行情管線爲 0，系統明確進入“等待配置”狀態。Gate CrossEx 作爲 Gate 的獨立公共協議源。項目包含雙市場純監控 `PairStrategyWorker`、兩腿 Watch 驅動的普通/FR/SR `HedgingRuntime`、獨立賬戶同步、控制 API/PWA，以及按精確賬戶產品註冊的 prepare/place/query/cancel/history Adapter。`arb-engine` 由 `AccountSupervisor → AccountMirror → LedgerService → SQLite` 管理賬戶事實；訂單、成交和資金費寫入不可變賬本，Tick→place 只讀取內存快照。

正常執行按當前行情信號逐批規劃，使用兩腿組合鎖和各產品 pre-trade/prepare 規則；不使用舊雙腿 Ready gate、Episode 放行或週期正常掃描。獨立 `RepairCoordinator` 每 333ms 查詢達到 4.8 秒年齡（Gate CrossEx 600ms）的原單，並執行明確 reduce-only。Tick pending 超過 8 秒時，普通最多重調 2 次，風險減倉最多 12 次；重調保留原數量但生成新 client ID，原身份繼續可查。卡片關閉後的 2.5 秒 reset 只更新賬務投影並保留真實賬本。風險閾值、止損、普通滿倉禁開及控制檯配置已接入。當前所有交易所暫不接入幣本位/inverse 產品。

```text
apps/
└── arb-engine/         程序啓動和組件組裝

web/
└── control-ui/         arbitern 四欄結構的 React PWA 本地控制檯

crates/
├── domain/             統一行情、訂單與賬戶事實領域類型
├── ports/              行情、訂單執行與賬戶數據 Ports
├── engine/             共享行情 Store、AccountMirror 與倉位收斂
└── adapters/
    ├── binance/        Binance
    ├── okx/            OKX
    ├── bybit/          Bybit
    ├── bitget/         Bitget
    ├── gate/           Gate / Gate CrossEx
    ├── hyperliquid/    Hyperliquid
    ├── aster/          Aster
    └── kraken/         Kraken
```

八個交易所各自保持獨立 crate，並在 `src/` 內統一按功能組織爲 `discovery/`、`market_data/`、`account/`、`execution/`、`diagnostics/` 和 `shared/`；功能目錄下再按 Spot、Cross Margin、Futures、Swap、Stock 等產品劃分。產品 `mod.rs` 只聲明並導出具名的 `account.rs`、`order.rs`、`runtime.rs`、`source.rs` 等職責文件；通用會話算法可以複用，但每個產品獨立創建並獨佔隊列、訂閱、緩存、Client 與關閉狀態。公開類型繼續從各 crate 的 `lib.rs` 導出，應用層不依賴內部文件路徑。

正常 Tick 下單、兩腿組合鎖、333ms 原單查詢和卡片賬務見 [策略消費與執行合同](/docs/strategy-consumption.md)；下單覆蓋、簽名方式、產品 pre-trade 和未知訂單邊界見 [訂單執行 Adapter 契約](/docs/order-execution.md)，賬戶事實與 Intent 見 [賬戶事實與倉位收斂契約](/docs/account-convergence.md)。

控制檯及後端邊界見 [控制檯 API 契約](/docs/control-api.md)。`arb-engine` 固定在端口 `8787` 提供同源 PWA、多機會/Hedging 投影、arbitern 資源、閾值通知、訪問令牌資源、最新交易記錄與 20 產品賬戶添加；Vite 開發/預覽 PWA 固定使用 `127.0.0.1:5173` 並代理到後端。生產控制面的默認身份邊界是 Cloudflare Access，應用不再保存本地用戶名、密碼或初始化 Token；操作者可按需綁定 TOTP，綁定後才增加短期 HttpOnly 會話與 CSRF 校驗。這些狀態只位於 HTTP 邊界，不進入交易引擎。默認仍只綁定 loopback，Docker 在顯式開啓認證功能時可監聽容器內部地址。賬戶先按 arbitern `create()` 語義完成交易所身份與產品能力發現，再加密保存憑據；產品快照和私有流由保存後的運行時分別同步，單個產品暫時失敗不會回滾賬戶。只有處於 `running` 的精確賬戶產品會進入執行註冊表；運行中的 Hedging 纔會按目標觸發倉位收斂和交易所下單。

連接地址和超時仍放在各 Adapter 內；需要採集的 Venue、市場類型、原生 instrument 與行情頻道從 [市場配置](/configs/markets.json) 讀取，可選固定監控的兩腿關係從獨立的 [監控配置](/configs/strategy.json) 讀取；值爲 `null` 時不啓動固定 Worker，詳見 [配置說明](/docs/configuration.md)。行情配置本身不定義邏輯幣對或交易腿，自動交易只由普通/FR 信號與 Hedging 資源表達，固定目標、網格和 Formula 不再觸發訂單。

當前數據流：

[查看 Archify 可交互架構圖](/docs/system-architecture.html)

```text
OKX WS + REST ─────────────→ OkxSwapMarketDataAdapter ─────────────→ OKX Frame Queue ─────→ OKX Consumer ─────┐
Binance Spot WS + REST ────→ BinanceSpotMarketDataAdapter ─────────→ Spot Frame Queue ───→ Spot Consumer ────┤
Binance Margin WS + REST ──→ BinanceCrossMarginMarketDataAdapter ──→ Margin Frame Queue → Margin Consumer ─┼→ Shared TickStore
Binance USDⓈ-M WS + REST ─→ BinanceUsdmFuturesMarketDataAdapter ──→ Futures Frame Queue → Futures Consumer ┤

各 Adapter REST Producer ───────────── ReferenceData / MarketStoreWriter ─────────────────────→ Shared MarketStore

每個 Adapter 內部只接收完整 `watch<HashSet<Subscription>>`，公共 WS/REST 僅訪問靜態配置、顯式監控或已保存 Hedging（含停用） 明確擁有的 instrument；保存賬戶或 Episode 不會啓動公共行情，也沒有全市場行情慢檔。Spot 與 Cross Margin 使用同一個公開價格 API 家族，但擁有獨立 watcher、連接、REST task 和完整生命週期。Margin 簽名憑據只從進程環境注入。
每條活動行情路由都有容量 8192、單消費者的實時 Frame Queue，按值傳輸 `MarketFrame[192B]`，不攜帶字符串、`Vec`、`Decimal` 或 `Arc`；滿隊列會背壓生產者而非覆蓋舊幀。幀內用穩定 `PairId(u64)` 標識市場，用定點數 `(i128 mantissa, u8 scale)` 保存最多四個值；BBO 的 bid/ask 價格和數量位於同一幀。活動 Consumer 共同寫入唯一 TickStore，按 `PairId` 保存 19 個 `TickType` 固定槽位。各 Adapter 內的參考 Producer 通過 `MarketStoreWriter` 將低頻 `ReferenceData` 直接寫入唯一 MarketStore。啓動會清空兩個 Store；有 active 市場時等待 Tick 與 Instrument 元數據預熱，沒有 active 市場時不假裝預熱完成，而是明確報告“系統正在等待配置”。K 線最多 100 條、歷史費率最多 20 條並按時間倒序。完整規則見 [共享 Store 數據契約](/docs/store-contracts.md)。
```

Docker 部署見 [Docker 部署說明](docs/deployment.md)。默認只監聽本機 `127.0.0.1:8787`；生產入口必須位於已校驗 Access Token 的 Cloudflare Tunnel 後方，TOTP 可在首次引導或設置頁按需綁定。

運行：

```bash
cargo run -p arb-engine
cargo run -p arb-engine -- configs/markets.json configs/strategy.json

cd web/control-ui
npm install
npm run build

# 返回倉庫根目錄後啓動行情、策略和本地控制檯
cd ../..
cargo run -p arb-engine
# 固定訪問 http://127.0.0.1:8787，首次進入會顯示初始化頁面
```

默認質量門禁暫時不對齊 Archify；架構生成和檢查由用戶手動執行，Agent 不運行：

```bash
# 默認質量門禁（不運行 Archify）
scripts/check.sh

# 用戶手動：修改架構後重新生成 HTML
scripts/render-architecture.sh

# 用戶手動：只檢查代碼、架構 JSON 與 HTML 一致性
scripts/check-architecture.sh
```

Gate CrossEx 查詢年齡和重查間隔使用 600ms，其餘產品爲 4.8 秒。
