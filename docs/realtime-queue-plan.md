# 實時行情隊列演進計劃

目標是讓 Adapter 在交易所外部載荷解碼邊界之後只傳遞 192 字節定長 `MarketFrame`，在不覆蓋已接收行情的前提下降低跨任務傳遞成本。外部 WebSocket/HTTP 響應在 Adapter 或 REST Poller 內解碼一次，不構成內部消息路徑。這裏把“零拷貝”限定爲進程內隊列槽位的原位寫入和借用讀取；它不等於網絡收包零拷貝，也不等於進程崩潰後可恢復。

## 第一階段：有界 MPSC（已實現）

每個活動物理 Adapter 擁有一條容量爲 8192 的 `tokio::sync::mpsc<MarketFrame>`。WS/行情 REST/參考任務可以是多個生產者，一個 Consumer 是該隊列的唯一接收者；22 個 `PipelineSpec` 是支持能力清單，實際活動 Consumer 由 configured、watched 與租約 owner 按需創建並共同調用進程級 MarketIngestor，由它先寫共享 TickStore、再發布按 PairId 合併的版本通知，因此 MPSC 與真實拓撲一致。

- Adapter 只允許調用一次 `take_realtime_receiver()`；第二次返回 `None`，應用啓動時直接報錯。
- 所有生產者使用 `send(frame).await`。隊列滿時等待容量，不覆蓋最舊幀，也不使用 `try_send` 靜默丟棄。
- Consumer 收到停止信號後先 `close()`，阻止新幀進入，再排空已經提交的幀後退出。
- `MarketFrame` 仍按值跨隊列移動。它是 `Copy`，但 MPSC 內部傳遞的是所有權移動；這一階段不承諾槽位原位構造或借用讀取。
- 已加入容量爲 1、慢消費者、連續 1000 幀的順序測試，並保留 release-only 的同任務與跨任務性能探針。

這一階段保證的是：進程存活、發送成功且消費者最終繼續運行時，隊列不會因爲消費者變慢而覆蓋已經提交的幀。它不覆蓋交易所斷線、進程崩潰、強制終止、磁盤持久化或來源本身缺序；這些不能被稱爲“絕對完整性”。

## 第二階段：每生產者 SPSC 預分配環（計劃）

在第一階段取得真實吞吐與排隊指標後，再把每個生產者拆成獨立的固定容量 SPSC ring：例如 Binance Futures 的 WS 和 REST 各一條，Cross Margin 的 WS、公開 REST、利率 REST 各一條。Consumer 輪詢並公平合併這些 ring，避免多個生產者競爭同一個寫指針。

計劃中的約束：

1. ring 啓動時一次性預分配固定槽位；生產者直接取得可寫槽並原位構造 `MarketFrame`，提交後消費者借用讀取，再顯式釋放槽位。
2. 隊列滿時返回明確的 `Full` 並進入可取消等待；禁止覆蓋、禁止靜默丟棄。等待時間、當前深度、高水位和滿隊列次數必須形成指標。
3. 在 Adapter 入隊邊界補充本地單調 `ingest_sequence` 或等價信封字段，用於檢測本地隊列缺口；交易所 `source_sequence` 繼續保留，不能混用。
4. Consumer 停止時先封閉所有生產端，再按已提交邊界排空。每個 ring 的生產者生命週期必須與對應 WS/REST task 一一綁定。
5. 倉庫繼續禁止業務代碼直接使用 `unsafe`；若採用第三方 ring，只選擇接口可封裝、不會在 full 時覆蓋數據且有成熟測試的實現。
6. 不把可變長 `ReferenceData` 放入該 ring；REST Producer 繼續通過 `MarketStoreWriter` 直寫共享 MarketStore。

## 進入第二階段的門檻

- 先記錄第一階段在 release 模式下的同任務組件成本、真實雙任務持續吞吐、隊列深度和背壓次數。
- SPSC 原型必須通過順序、滿隊列、取消、關閉排空、多生產者公平性和長時間壓力測試；任何 sequence 缺口都使測試失敗。
- 只有在與第一階段相同工作負載下，跨任務熱路徑有穩定、可重複的收益，且複雜度和維護成本可接受，才替換生產通道。
- 如果需求升級爲“進程崩潰後也不丟”，應另立持久 WAL/日誌支線；零拷貝內存隊列本身不能滿足該保證。

## 可復現檢查

```bash
cargo test -p adapter-binance bounded_queue_backpressures_without_overwriting_frames
cargo test -p arb-engine every_realtime_pipeline_exposes_exactly_one_consumer
cargo test -p arb-engine --test market_frame_tick_store benchmark_spot_market_frame_to_tick_store --release -- --ignored --nocapture
scripts/check-architecture.sh
```
