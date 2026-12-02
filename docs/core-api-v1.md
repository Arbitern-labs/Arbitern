# Core API v1 事件流

`GET /api/core/v1/events/stream` 使用 WebSocket 升級和 `Authorization: Bearer <token>`。在 URL 查詢中重複 `card_id` 或 `symbol` 指定固定篩選集合。完整品種鍵格式為 `venue:market_type:instrument`。每條連線需要 1 至 64 個不同主體，每令牌最多兩條事件連線。連線期間撤銷令牌會關閉會話。

所有連線需要 `read:events`。卡片事件另需 `read:cards`，且每個卡片 ID 都要在令牌的 `grants.cardIds` 內。品種事件的完整鍵都要在 `grants.symbolKeys` 內。升級前會拒絕任何未授權的主體，即時與回放套用相同條件。經控制面 `POST /api/v1/tokens` 配置授權，變更時簽發新令牌並撤銷舊令牌。

事件信封含 `id`、`cursor`、`occurred_at_ms`、`type`、`subject` 和 `data`。主體為 `{card_id}` 或 `{symbol}`。定點十進制使用字串，時間使用整數 Unix 毫秒。

| type | data |
| --- | --- |
| `card.threshold.triggered` | `threshold_id`、`limit`、`unit`。公式判定以既有通知閾值作為參數，百分比使用比例值（`"0.01"` 為 1%） |
| `card.price_alert.triggered` | `kind`、`limit`、`unit`。價差／比值提醒含 `value`，持倉價格變動含 `a_change_pct`、`b_change_pct`。此類提醒的百分比值 `"1"` 表示 1% |
| `card.risk.changed` | `block_open`、`force_reduce`、`reason_code` |
| `card.stop_loss.triggered` | `triggered_at_ms`、`value`、`limit`、`unit`。表示已有持倉時止損鎖存 |
| `card.fx.blocked`、`card.fx.cleared` | `base`、`quote`、`reason_code`。僅在有效開倉信號的 FX 檢查轉換時發出 |
| `instrument.halted`、`instrument.resumed` | `trading_status`。首次掃描觀察到停牌時發出停牌事件 |
| `card.execution.failed` | `leg`、`phase`、`reason_code`。包括提交結果不明；成交仍由原確認鏈路判定 |
| `card.stop_trade.changed` | `stopped`、`reason_code` |

新會話從分發器當前位置開始。斷線後傳入最後已處理的 `cursor`，分發器從該位置之後續送。按 `id` 去重，將游標當作不透明字串保存。控制幀 `{"type":"checkpoint","cursor":"…"}` 標記起點或推進已過濾事件的位置。先處理前面的可見事件，再保存 checkpoint。

分發器在本進程保留最近 4096 筆。遇到重啟、游標過期、連線落後或入口丟失，服務器回 `{"type":"resync_required"}` 後結束會話。重新讀取可取得的授權狀態，再重新訂閱。一次性提醒只能從仍有效的回放窗口重取。慢讀寫入超時時直接斷線。

事件來自既有 Engine 判定，通知渠道沿用既有投遞。Tick 和修復提交結果只在執行返回且組合鎖已釋放後送往分發器。閾值與品種巡檢由各自背景任務發布。入口滿時增加丟失計數並使舊游標失效，交易繼續。跨輪持鎖的修復工作暫存最多 4096 筆結果，超限時在釋鎖後報告缺口。事件流依照分發器接收順序，供觀察與提醒使用。
