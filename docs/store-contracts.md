# 共享 Store 數據契約

風險元數據（2026-09-11）：賬戶/產品與精確持倉上的 `RiskMetric` 保存在既有 AccountMirror；稀疏更新逐項保留時間，關閉產品清理，不寫日誌或賬本當事實源。公開維持保證金檔位保存在現有 `InstrumentMetadata`，隨 MarketStore active 集合退訂清理。讀取風險不發 REST、不增加逐卡緩存，時效與作用域詳見[風險契約](./adapters/account-risk.md)。

`TickStore` 與 `MarketStore` 是當前進程內共享的行情數據讀取面。所有行情 Adapter 匯入同一對實例，交易驅動層通過 MarketChangeHub 獲得可合併喚醒，但行情值仍只從 Store 讀取，不直接消費交易所連接、Adapter 內部通道或 Watch 載荷。賬戶權威狀態另由 `AccountMirror` 保存。逐功能的 Adapter 生命週期、存儲關聯名單與讀寫關係、完整 JSON 樣例和字段註釋見 [Ada 檢查手冊](./adapter-inspection.html)。

## TickStore

| 項目 | 契約 |
|---|---|
| 鍵 | `PairId = hash(Venue, MarketType, native instrument)`，值內再按 19 個固定 `TickType` 槽定位 |
| 值 | 每個 TickType 的最新 `TickValue`、事件時間、timeliness、source sequence 與本地 `frame_version` |
| 寫入原子性 | 一個 `MarketFrame` 在一次寫鎖中更新；同幀 BBO 四值獲得同一 `frame_version` |
| 覆蓋規則 | 同一 `(PairId, TickType)` 按 Store 實際消費到達順序覆蓋，不比較事件時間；後到的舊時間事件也會覆蓋先到值 |
| 歷史 | 不保存；每個槽只有一個最新值 |
| 活躍集合 | 只接收完整 active `PairId` 集合中的市場；退訂後移除該市場全部槽位，並拒絕遲到幀重新寫入 |

`TickStore::apply` 對接受的幀返回 `MarketUpdate(pair_id, frame_version)`，對非 active 市場返回 `None`。這個返回值是已提交回執，不是另一份行情事件；其中不包含價格或數量。

`TickStore::fresh_pair_bbo(first, second, now_ns)` 在同一次讀鎖中複製兩腿 bid/ask 價量，要求每一腿四個字段屬於同一 `frame_version`，並分別執行統一的 2 秒 TTL。全部交易所、市場產品和 REST/WS 路徑統一按本機收到數據的時間檢查新鮮度，接收時間按 `time_ns + timeliness_ns` 還原；交易所源時間只保留爲來源信息，不參與時效或兩腿時間差准入。邊界值恰好 2 秒仍有效；任一腿缺字段、版本混合、非正/交叉盤口、時間溢出或過期都會拒絕整組讀取。第一階段不計算跨腿 `max_skew`。生產入口中的固定 PairStrategyWorker 已調用該接口，但其輸出僅是最新毛價差狀態，不進入下單鏈路。

## MarketChangeHub

| 項目 | 契約 |
|---|---|
| 通道 | 每個 active `PairId` 一個 `tokio::sync::watch<MarketUpdate>` |
| 發佈順序 | 共享 MarketIngestor 等待 TickStore 寫入完成並取得版本回執後才發佈 |
| 載荷 | `PairId + frame_version`，不復制 MarketFrame 或 TickValue |
| 慢消費者 | Watch 只保留最新版本，允許合併中間喚醒；消費者必須重新讀取 TickStore |
| 正確性邊界 | 不是可靠隊列、歷史、審計日誌或逐幀策略輸入；固定 Worker 消費最新版本，允許合併中間通知 |

通知名使用 `MarketUpdate` 而不是 `PriceChanged`：即使數值相同，新幀仍可能推進交易所時間、source sequence 或數據新鮮度。Watch 合併意味着不能安全攜帶“最後一幀更新了哪些 TickType”供策略過濾，因爲被摺疊的中間幀可能包含其他字段；固定 PairStrategyWorker 因此每次都基於最新完整快照判斷。

## MarketStore

| 數據 | `MarketKey` | 單鍵內容與上限 | 內部順序 |
|---|---|---|---|
| Instrument 元數據 | `Instrument(pair)` | 1 個最新快照 | 不適用 |
| 閉合 K 線 | `KlineSeries(pair, interval)` | 最多 100 條 | `close_time` 從新到舊；相同 close time 再按 `open_time` 從新到舊 |
| 歷史費率 | `HistoricalRateSeries(pair, rate_type)` | 最多 20 條 | `time` 從新到舊 |

MarketStore 對同一個 `MarketKey` 也按寫入到達順序整體替換，不用快照的 `time` 決定勝負。排序和截斷由 Store 在每次寫入時強制執行，因此不依賴各交易所是否按約定順序或數量返回。它是有界最新快照，不是持久歷史庫。

`rate_type` 當前區分資金費率、base 借幣費率和 quote 借幣費率，因此三類序列在同一市場下不會互相覆蓋。Venue 與 MarketType 已包含在可讀 `pair` 中，同名 symbol 也不會跨市場碰撞。

## 生命週期、退訂與預熱

1. 每次進程啓動都創建新的 Store 和 MarketChangeHub，並在啓動任何 Adapter 前調用 `reset`：清空全部數據，同時爲配置生成的完整 active market 集合建立對應 Watch。上次進程的內存狀態和 Watch 不會恢復。
2. 運行期訂閱集合變化時，SubscriptionRegistry 把完整的新 active market 集合同步給兩個 Store 與 MarketChangeHub。被移除市場會立即從兩個 Store 清除、對應 Watch 關閉；之後到達的排隊幀或遲到 REST 響應會因不在 allow-list 中而被忽略。MarketPipelineManager 按產品的完整 desired 集合啓動、更新或停止物理管線；最後一個 owner 移除後會停止並 join 該管線。
3. 新增市場在 active 集合中但尚無數據時保持冷狀態。TickStore 要求每個 active 市場至少收到一個實時標量；MarketStore 要求每個 active 市場至少收到一份 Instrument 元數據。
4. 只有兩個條件同時滿足，主程序才輸出“預熱完成”，交易驅動層纔可以開始消費。預熱不阻斷 Adapter 採集，並可被 `Ctrl-C` 中斷。

市場 JSON 配置每 1 秒檢查一次；完整校驗成功後替換 configured owner，無效版本保留上一份有效配置。持久監控和全部已保存 Hedging（含停用）另通過每 1 秒的 watched scope 協調維護訂閱。Core WebSocket 按連線替換或釋放獨立 BBO 租約，三類 owner 的並集決定 Store 的活躍範圍。兩個配置／監控週期負責訂閱控制，不是正常套利下單掃描，也不是行情源的更新週期。

## 併發與持久性邊界

- 兩個 Store 都是單進程 Tokio `RwLock` 內存狀態；寫入完成後讀取者才能看到新快照。
- MarketChangeHub 也是進程內 Tokio `RwLock<HashMap<PairId, watch::Sender<_>>>`；通知版本可以合併，不能用它證明每個 MarketFrame 都被策略觀察過。
- `snapshot` 返回一個讀取時點的克隆視圖；它不是事務日誌或跨兩個 Store 的聯合原子快照。
- 正常退出、崩潰和重啓都不保留數據。需要回放或審計時必須另建持久化事件模型，不能直接持久化 `MarketFrame` 的 Rust 內存 ABI。
