# 賬戶事實與倉位收斂契約

賬戶層只保存交易所權威事實和進程內 Intent。它不計算套利信號，不把 Episode 或卡片賬務當作交易所倉位，也不爲 Tick 熱路徑提供數據庫讀取。

## 六邊形職責

```text
Domain AccountFact / Position / Order / Fill
        ↓
Ports snapshot / private stream / history / execution
        ↓
Adapters product-specific REST + WS + native order protocol
        ↓
AccountSupervisor → AccountMirror → strategy positions / ledger consumers
                                      ↓
                              Tick or 333ms recovery
```

`AccountMirror` 按 `AccountScope + MarketType + instrument + side` 保存非負倉位 magnitude、餘額、風險、訂單狀態和 pending Intent。Adapter 把原生 signed size、張數、乘數和方向轉換爲統一領域事實；Long/Short 或 OneWay 的真實方向不能由策略 A/B 角色猜測。

賬戶發現、初始快照、私有流和週期對賬屬於產品級 Supervisor 生命週期。一個產品失敗不能把其他產品的事實僞造成成功；快照的覆蓋範圍必須由 Adapter 明確聲明。私有流重連和 REST 對賬只更新 AccountMirror，不觸發正常 Tick 交易。

## Intent 與未知訂單

下單前 `begin_order_intent` 保存精確賬戶產品、client ID、原始方向、原始數量和預期 delta。請求未發出的本地字段或能力錯誤可以回滾；請求可能已經發送的 Transport、Protocol、Rejected 和 Indeterminate 保留 pending。

普通倉位幀不能清除未知訂單。獨立 `RepairCoordinator` 每 333ms 掃描 pending，發送後至少 4.8 秒按原 locator 查詢，查詢間隔同樣至少 4.8 秒。匹配終態或完整 ACK 結束原單；Binance Spot 的 WS 零成交終態保留 pending，REST 同終態結束原單；正成交 delta 在權威倉位覆蓋前繼續保留。查詢不換 client ID 重發。Tick 超過 8 秒的 Astro 重調單獨使用原數量和新 ID，普通最多 2 次，風險減倉最多 12 次；兩個 pending 或次數耗盡進入 stopTrade。

賬戶/產品請求的進程內限流按 Venue 共享 key：Spot 與 Futures 爲 10/1000ms，Binance Stock 爲 2/1000ms，Gate CrossEx 產品共用 key。風險一次恢復可以 supersede 卡片舊 pending 並清除 stopTrade/singleLeg；舊 ID 仍保留查詢和賬本關聯。控制面的 active/update 不清除 stopTrade，只有進程重啓或內部風險恢復改變它。

卡片被停用、刪除或配置重建後，pending 仍由原賬戶產品和原始身份查詢，不依賴活動 Worker。啓動從賬本恢復有卡片歸屬的未決原單身份，待產品初始化後查詢確認；這是保留的基礎設施能力。後臺 `RepairCoordinator` 還會持久化 Astro 卡片的 `single_leg`、`disable_open` 與 `position_rate` checkpoint，並寫入待處理的 `AstroProfit`；止損、滿倉或風險強減置位的運行時禁開只能由顯式控制更新清除，因此跨重啓恢復，舊 checkpoint 缺字段時按未禁開讀取。`stopped`、`ab_pending`、風險恢復標記和重調次數仍是進程內運行狀態，不跨重啓恢復。

## 卡片分賬與賬戶總量

`StrategyPositions` 依據 Order Intent、訂單狀態和冪等 Fill 計算卡片數量；它保留卡片歸屬和 2.5 秒賬務 reset cutoff，不覆蓋交易所事實。卡片 `entry_price` 按 reset 後累計開倉成交額除以累計開倉數量計算，部分平倉不縮減開倉均價，未知開倉價格會使均價保持未知；`position_rate` 只在開倉進度變化後更新，詳見[Astro 卡片倉位投影](./astro-strategy-basis.md)。賬戶總倉位、餘額、風險和產品 capability 仍是開倉門禁及可交易量約束。FS/SS 現貨賣出讀取本卡片確認的賣出減買回數量，不能以錢包總餘額替代。

2.5 秒 reset 只清內存卡片投影，原始訂單、成交、倉位、賬本和 Episode 事實繼續保留；短窗口內重新開倉會取消 reset。無訂單歸屬的人工成交只進入真實賬本。LIQ/ADL 按已確認卡片持倉和源規則記錄獨立分配及有限補償，原始 Fill 不改寫；詳見[策略消費與執行合同](./strategy-consumption.md#liqadl)。

## 目標差與修復

正常 Tick 只處理當前行情信號批准的一批，並在兩腿行情 Watch、組合鎖和產品狀態滿足後調用原生產品執行器。修復器不從 `Hedging.quantity` 或兩腿不等自主創建普通策略批次；它只查詢原單或執行明確 `close_only`，不自動補普通批次殘量。缺少源時間 BBO、產品規則、賬戶事實或可執行數量時保持阻塞。

FR/SR、SF/SS、FF/FS 各自使用 Engine 的數量規劃和 Adapter 的原生訂單映射。Episode 只做成交、資金費和收益事實投影，不提供正常下單許可或下一輪放行門禁。

## 快照與清理

full-set 快照只在明確覆蓋範圍內把缺失方向置零；稀疏私有事件不推斷另一方向。Position、Balance、Order、Fill 和 Funding 事實各自保留來源、版本和時間，較舊版本不能覆蓋新事實。顯式賬戶清理先停止所有下單者，讀取交易所當前完整掛單、倉位和餘額，不恢復歷史本地 Intent；本次未知訂單仍確認本次原單。全部成功後才由應用停止其餘寫入者、清除包括歷史未決記錄在內的交易狀態並重啓；失敗保留事實。

風險閾值只讀取合約腿；Aster 沒有原包 MMR 來源，缺失時保留原包默認值。

Gate CrossEx 查詢年齡和重查間隔使用 600ms，其餘產品爲 4.8 秒。
