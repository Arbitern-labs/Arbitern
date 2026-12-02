# 行情市場訂閱配置

## 當前行爲

程序啓動時讀取 [markets.json](/configs/markets.json) 和 [strategy.json](/configs/strategy.json)，完整校驗後才按 owner 啓動行情 Adapter 和可選固定監控 Worker。`markets: []` 是合法的空配置，`strategy.json` 爲 `null` 表示不啓動固定監控；兩者都爲空時，實時行情管線數爲 0，進程保持運行並等待動態配置。自定義行情配置是第一個參數，策略配置是第二個參數：

```bash
cargo run -p arb-engine
cargo run -p arb-engine -- configs/markets.json configs/strategy.json
```

啓動快照應用成功後，程序每秒重新讀取一次 `markets.json`。候選配置必須完整解析並完成路由/頻道校驗；如果存在啓動期固定監控，候選還必須繼續包含它的兩條 BBO 腿。通過後才替換 last-known-good 快照。`strategy.json` 仍是啓動期配置，修改後需要重啓。

代碼職責明確分爲三塊：

- [Application 初始化](/apps/arb-engine/src/application.rs)：讀取啓動配置、創建 Store/賬戶/控制面，並先應用配置路由再啓動依賴 Watch 的 Engine Worker。
- [動態配置](/apps/arb-engine/src/dynamic_config.rs)：每秒驗證候選、提交 LKG，並同步控制面當前配置視圖。
- [運行狀態](/apps/arb-engine/src/runtime_status.rs)：只觀察 AdapterStatus、活動管線數、Store 預熱、可選固定監控狀態和 Ctrl-C，不讀取或修改配置。

## 配置模型

`markets` 是一組彼此獨立的交易所原生行情市場。每項只描述採集端建立公共行情訂閱所需的信息：

```json
{
  "schema_version": 1,
  "markets": [
    {
      "venue": "okx",
      "market_type": "swap",
      "instrument": "BTC-USDT-SWAP",
      "channels": ["best_bid_ask", "trades"]
    },
    {
      "venue": "binance",
      "market_type": "spot",
      "instrument": "BTCUSDT",
      "channels": ["best_bid_ask"]
    },
    {
      "venue": "binance",
      "market_type": "cross_margin",
      "instrument": "BTCUSDT",
      "channels": ["best_bid_ask"]
    },
    {
      "venue": "binance",
      "market_type": "usdm_futures",
      "instrument": "BTCUSDT",
      "channels": ["best_bid_ask"]
    }
  ]
}
```

| 字段 | 含義 |
|---|---|
| `schema_version` | 配置契約版本，當前必須爲 `1` |
| `markets[].venue` | 數據來源：`binance` / `okx` / `bybit` / `bitget` / `gate` / `gate_cross_ex` / `hyperliquid` / `aster` / `kraken` |
| `markets[].market_type` | 行情 API 產品線：通用 `futures` / `spot` / `stock`，以及現有 `swap` / `cross_margin` / `usdm_futures`；`coinm_futures` 當前不接受 |
| `markets[].instrument` | 該 Venue 的原生 instrument/symbol，用於建立訂閱 |
| `markets[].channels` | 需要採集的公共行情頻道 |

每項市場獨立生效，不要求不同 Venue 之間成對出現。`market_type` 會進入內部 `Subscription`，配置加載器用它選擇當前已有的行情入口；要停止採集某個市場，應從列表中刪除它。

當前有效組合只有：

| Venue | `market_type` | 含義 | 狀態 |
|---|---|---|---|
| `okx` | `swap` | OKX 永續合約市場 | 已接入 BBO 與 Trades |
| `binance` | `spot` | Binance Spot 市場 | 已接入 BBO + 已訂閱市場 latest/24h REST |
| `binance` | `cross_margin` | Cross Margin 價格與借幣利率；獨立 Adapter 使用 Spot 公開價格 API 和 Margin 簽名接口 | 已接入 BBO + 已訂閱市場 REST + 可選簽名利率 |
| `binance` | `usdm_futures` | Binance USDⓈ-M 合約產品線，以 USDT/USDC 等穩定幣作爲保證金和結算資產 | 已接入 BBO + 已訂閱市場 REST 行情 |
| `binance` | `stock` | Binance Equity / bStocks 股票代幣報價；instrument 使用 `AAPL`、`arbitern` 這類原生 Equity symbol，不追加 `USDT` | 已接入 Equity BAPI last + BBO 與 NBstream 實時 BBO |
| `okx` | `spot` | OKX Spot | 已接入 last + BBO + 24h volume |
| `okx` | `cross_margin` | OKX 全倉槓桿；公共價格與 Spot 共用官方 ticker/catalog，內部市場身份獨立 | 已接入 last + BBO + 24h volume；借貸能力與利率尚未進入公共行情 Adapter |
| `bybit` | `futures` / `spot` | Bybit linear 與現貨 | 已接入 V5 ticker、目錄與交易規則；`inverse` 不進入當前產品範圍 |
| `bitget` / `hyperliquid` / `kraken` | `futures` / `spot` | 對應交易所永續與現貨市場 | 已接入官方 ticker/context 字段；能力缺口見集成文檔 |
| `aster` | `futures` / `spot` | Aster 永續與現貨市場 | 已接入 v3 exchangeInfo 與 `depth20@100ms` 原子 BBO；Futures 只接受 PERPETUAL，Spot 排除 TEST symbol |
| `gate` | `futures` / `spot` / `stock` | Gate 合約、現貨與股票行情 | 已接入；Stock 公共接口不提供 last |
| `gate_cross_ex` | `futures` / `spot` | Gate CrossEx 只讀簽名行情 | 已接入；需獨立環境憑據，且官方不提供 BBO |

同一交易所的 instrument 同時配置 `spot` 與 `cross_margin` 時，加載器會生成兩條獨立 `Subscription`。Binance 兩者使用相同公開價格 API 家族，並由 Cross Margin Adapter 在存在環境憑據時讀取下一小時借幣利率；OKX 兩者使用同一公開 Spot ticker/catalog，當前不讀取借貸利率。兩家交易所的 Spot 與 Cross Margin 都保持不同 PairId、subscription watch、REST task、Frame Queue 和 Consumer，最終按獨立市場身份匯入同一個 TickStore 與 MarketStore。賬戶餘額、借還、倉位和交易不屬於這份行情配置。所有 Venue 的幣本位/inverse 產品與 Options 均暫不接入；OKX `swap` 只接受 USDT/USDC 線性 instrument。

每個 Adapter 的 `best_bid_ask` 訂閱都會進入其內部唯一 subscription watch，WS 與 REST 共同讀取。Spot/Cross Margin 自動補充 latest price 與 24h volume，Cross Margin 在有憑據時補充下一小時 base/quote 借幣利率；OKX Swap 與 Binance 合約市場補充標記價、指數價、OI 和資費規則。這些都是 Adapter 內部派生能力，不需要在 `channels` 裏暴露 REST 端點名。

Cross Margin 利率接口和 Gate CrossEx 的密鑰不進入 JSON。前者使用 `BINANCE_MARGIN_API_KEY` / `BINANCE_MARGIN_SECRET_KEY`，後者使用 `GATE_CROSSEX_API_KEY` / `GATE_CROSSEX_SECRET_KEY`；每組必須同時存在。憑據缺失時隻影響對應簽名支線/管線，並通過 Adapter 狀態明確報告。

這份行情配置不描述邏輯幣對、套利組合、交易腿、倉位或執行方向。固定兩腿關係保存在獨立策略配置中，不反向污染行情采集配置。

[機器可讀 JSON Schema](/configs/markets.schema.json) 可用於編輯器提示；Rust 加載器會進一步校驗：

- Venue、market_type 與 instrument 組合不能重複；
- 不同市場生成的 `PairId(u64)` 不能碰撞；發現碰撞時在啓動網絡任務前拒絕配置；
- Venue 與 market_type 必須對應當前已經接入的行情入口；
- `coinm_futures` 以及 OKX inverse Swap 在啓動網絡任務前直接拒絕；
- instrument 非空且無首尾空白；
- 每個市場至少有一個頻道，頻道不能重複；
- 啓動前拒絕 Adapter 尚未支持的頻道，例如 Binance `trades`；
- 未知字段直接報錯，避免拼寫錯誤被靜默忽略。

## 固定 PairStrategyWorker 配置

默認不啓動固定監控：

```json
null
```

如需要固定監控，啓動期最多配置一個機會：

```json
{
  "schema_version": 1,
  "opportunity_id": "btc-okx-binance-usdm",
  "first": {
    "venue": "okx",
    "market_type": "swap",
    "instrument": "BTC-USDT-SWAP",
    "slippage_ticks": 5
  },
  "second": {
    "venue": "binance",
    "market_type": "usdm_futures",
    "instrument": "BTCUSDT",
    "slippage_ticks": 5
  }
}
```

當配置爲對象時，兩條腿必須不同，並且都必須已經在行情配置中註冊 `best_bid_ask`。加載器在任何網絡任務啓動前完成交叉校驗；未知字段、空 ID、重複腿或未註冊市場都會令啓動失敗。[機器可讀策略 Schema](/configs/strategy.schema.json) 同時接受 `null` 和該對象結構，並與 Rust 校驗保持同一版本。

`strategy.json` 只創建啓動期 A/B 毛價差監控。`slippage_ticks` 爲舊配置兼容字段：可省略並按舊 Schema 讀取，但不會進入監控計算或生產訂單路徑。arbitern Hedging 的 IOC 限價容忍默認 5 tick：未勾選高級滑點時，買單使用 `best_ask + 5 × tick_size`，賣單使用 `best_bid - 5 × tick_size`；勾選後才使用 Hedging 獨立保存的自定義 tick 數。限價再按市場 tick 對齊；滑點不從 Formula Strategy 或監控毛價差中扣除，也不保證實際成交滑點恰好等於配置值。

啓動期 `strategy.json` 和控制 API 創建的 `kind=opportunity` 都只創建純監控 Worker。舊 `kind=strategy` 及其目標數量、entry/exit 和 slippage 輸入僅用於遷移並 tombstone，不生成 PairTarget。生產交易策略只能由 arbitern Formula Strategy/Metric/Threshold/Hedging 資源表達；運行中的 Hedging 生成目標並調用賬戶綁定產品執行。手續費不由系統自動扣減信號閾值，用戶需在 Formula Strategy / Threshold 中預留，私有成交事實中的實際 fee 用於成交後展示與賬務記錄。

## 控制面環境變量

| 環境變量 | 默認值 | 規則 |
|---|---|---|
| `ARBITERN_CONTROL_HOST` | `127.0.0.1` | 控制 API 監聽地址；非 loopback 地址只有在 `ARBITERN_AUTH_REQUIRED=true` 時允許 |
| `ARBITERN_AUTH_REQUIRED` | `false`（源碼運行）/ `true`（Docker） | 是否允許應用內可選 TOTP 並允許非 loopback 監聽；未綁定 TOTP 時僅依賴上游 Cloudflare Access，綁定後才啓用 Session/CSRF Gate |
| `ARBITERN_AUTH_MASTER_KEY` | 自動生成並保存到控制目錄 | 可選的 32 字節 Base64 主密鑰，用於加密 TOTP secret；生產環境建議由部署平臺注入 |
| `ARBITERN_LANGUAGE` | 未設置 | 可選的控制檯界面語言預設：`zh-CN` 或 `en`（也接受 `zh`/`english` 等別名）。只在數據目錄還沒有 `ui-preferences.json` 時生效；未設置時全新部署首次打開控制檯會要求選擇語言，已有賬戶的舊部署升級後默認中文 |
| `ARBITERN_PUBLIC_URL` | 自動選擇局域網 IPv4，失敗時使用 loopback | 必須是無內嵌憑據的絕對 `http`/`https` URL；只用於 Bark 的圖標/深鏈，不改變控制面綁定 |
| `ARBITERN_CONTROL_UI_DIR` | `web/control-ui/dist` | 覆蓋同源靜態 PWA 目錄 |
| `ARBITERN_DEPLOYMENT_BEARER_FILE` | 未設定 | 可選部署祕密文件路徑。單行 `arbitern_` 加 32 字節的無填充 Base64URL；只在啓動時載入。權限固定爲 `read:catalog` 和 `read:markets`，文件缺席時沒有部署身份。 |
| `ARBITERN_CONTROL_DATA_DIR` | `$XDG_DATA_HOME/arbitern` 或 `$HOME/.local/share/arbitern` | 數據基目錄；程序會追加 `control`，不要把 `control` 本身作爲變量值 |
| `ARBITERN_CONTROL_MASTER_KEY` | 首次運行生成本地 `master.key` | 32 字節 Base64 主密鑰；生產環境由祕密存儲注入 |

機會頁的外部機會源地址由 `apps/arb-engine/src/application.rs` 注入 `arb-control-api`，各部署共用同一公開服務。舊部署若仍設置 `ARBITERN_OPPORTUNITY_SOURCE_URL`，該變量不再讀取或生效。

控制服務端口固定爲 `8787`，Vite 開發/預覽 PWA 端口固定爲 `5173`，兩者在端口被佔用時都會直接啓動失敗。默認控制服務只允許 loopback；Docker 通過 `ARBITERN_AUTH_REQUIRED=true` 配合 `ARBITERN_CONTROL_HOST=0.0.0.0` 監聽容器端口。`ARBITERN_PUBLIC_URL` 隻影響通知深鏈，不改變控制面綁定。生產訪問必須先通過 Cloudflare Access；TOTP 可以跳過並在設置頁按需綁定或移除，綁定後纔要求 6 位動態碼。應用不再創建本地賬號或密碼。

## 每秒動態讀取與管線生命週期

當前實現保持以下語義：

1. 每次先完整讀取、解析和校驗新配置。
2. 只有新配置完全有效時，才替換 last-known-good 配置。
3. 將新舊 `HashSet<Subscription>` 按 Venue/MarketType 比較；新增路由通過 `PipelineSpec` 工廠和統一 `start_pipeline` 啓動，已有路由發送完整 `SetDesiredSubscriptions { subscriptions }`。
4. Adapter 繼續負責計算訂閱/退訂差集，配置層不直接操作 WebSocket。
5. 讀取到半寫入、非法或不支持的配置時，保留上一份有效訂閱並報告錯誤，不先退訂。
6. 接受新配置時，用 `configured ∪ watched ∪ active_leases` 派生完整 active market 集合，同時 reconcile TickStore、MarketStore 與 MarketChangeHub；被退訂市場立即清除、舊 Watch 關閉，遲到幀/響應不得重新寫入。新增市場重新進入預熱，具體見 [共享 Store 數據契約](./store-contracts.md)。
7. 靜態配置和 1 秒 watched owner 都消失後，對應 Adapter 收到空 desired 與 Shutdown，並等待其 Producer/Consumer 排空退出。賬戶與 Episode 不啓動公共行情；Adapter 不運行全市場行情輪詢。
8. 22 個 `PipelineSpec` 表示應用支持的路由工廠，不表示 22 條任務常駐。默認配置激活 0 條實時路由；後續修改 `markets.json` 或在控制面創建有效 owner 時才按需啓動。
9. 固定監控 Worker 不動態重建；只有 `strategy.json` 爲對象時，候選市場配置刪除任一固定腿纔會被拒絕並保留舊快照。

幣對目錄是獨立的發現平面：啓動時先從 `control/ledger.sqlite3` 恢復上次成功緩存，9 個物理目錄源隨後首刷並每 5 分鐘更新，以便控制檯在零行情訂閱時也能立即搜索市場。每次成功響應只 upsert 實際返回的條目；本次沒有返回的條目保持原緩存，不刪除、不停用，也不作爲下線或停止交易信號。請求失敗時對應子市場按 1/2/4/8/16/30 秒指數退避，成功後恢復 5 分鐘週期。目錄請求不產生實時 Tick，也不表示已訂閱該交易所；交易路徑仍以實時行情是否存在且新鮮爲準。只有靜態配置、保存的監控/PairDefinition 和全部已保存 Hedging（含停用）是公共行情 owner；賬戶或 Episode 單獨存在時不會啓動行情管線。保存的監控恢復只依賴其持久化 `venue + market_type + instrument` identity；目錄緩存爲空、首刷失敗或單次響應漏項時仍恢復 BBO watch，Worker 保持 `waiting_for_market_data`，不會阻斷應用啓動。

寫入方應使用“臨時文件 + 原子替換”，降低輪詢器讀到半個 JSON 文件的概率。

## 幣名映射

通過“交易所 → 幣名映射”或 `/api/v1/coin-name-mappings` 管理，默認空，持久化在控制 SQLite；屬於非敏感配置，不放入環境變量或 `markets.json`。每項指定交易所、現貨/合約、完整原生品種及單個統一幣名。創建需通過目錄身份與名稱校驗，同作用域內原始名、統一名分別唯一。詳細約束和狀態碼見[控制 API](./control-api.md#幣名映射)。修改隻影響之後的選幣草稿，已保存交易腿保持原樣。

## 卡片擴展配置

卡片 start_time_ms、定時參數、移倉和提醒字段通過控制 API 保存，詳見 [卡片操作接口](control-api.md#卡片操作接口2026-09-23)。`ARB_HL_CLOSE_ALLOW_REVERSE_POSITION` 是部署環境的非敏感布爾值，只接受 `true`/`false`，默認 false；爲 true 且卡片未設置 disable_hl_reverse_close 時，HL 線性合約的邏輯平倉可清除交易所 reduce-only。邏輯平倉歸屬仍保留，其他交易所不使用該開關。
