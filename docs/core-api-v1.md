# Core API v1

## 事件流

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

## 卡片狀態與命令

`GET /api/core/v1/cards/{id}` 需要 `read:cards` 和 `grants.cardIds` 內的精確卡片 ID。回應含 `id`、`status`（`running`、`disabled` 或 `reduce-only`）、字串格式的 `quantity`、`closing` 和 `stopped`。回應的 `ETag` 是設定版本。行情、原單待確認時間及其他運行值更新時，設定版本可維持原值。

`POST /api/core/v1/cards/{id}/commands` 需要 `cmd:cards` 和 `grants.commandCardIds` 內的精確卡片 ID。讀取與命令分別授權。請送出 `Content-Type: application/json`、單一 `Idempotency-Key`（1–128 個可見 ASCII 字元）和單一 `If-Match`，後者原樣傳送讀到的設定 ETag。

| JSON | 受理效果 |
| --- | --- |
| `{"action":"enable"}` | 啓用普通信號，解除資金不足造成的停用。其他 stopTrade 仍沿用既有清除規則。 |
| `{"action":"disable"}` | 暫停普通信號，風險強減仍可執行。 |
| `{"action":"close"}` | 先保存零目標及 `reduce-only`。333ms 修復器按已確認倉位獨立減倉，有同腿未知平倉單時先確認原單。 |
| `{"action":"rebalance","mode":"fill"}` 或 `{"action":"rebalance","mode":"reduce"}` | 登記一次請求，由下一次符合條件的兩腿行情消費。顯式平倉優先。每張卡片最多保留一個待消費的再平衡。 |

受理回 `202`、`{"command_id":"…"}` 和受理後的設定 ETag。訂單及成交確認沿用既有執行鏈路。顯式平倉期間，Core 只受理 `close`。回執按令牌 ID 與命令鍵保留 24 小時重放窗口，過期記錄在後續命令受理時清除。授權後用同一鍵、卡片、動作、參數和原 ETag 重試，回傳原受理結果。每次受理只留一筆審計。設定命令的設定、版本、回執與審計一併提交，重啓從已提交設定恢復。再平衡先寫持久佔位再派送內存請求，中斷後同鍵避免重新派送。

| HTTP | 錯誤碼 | 觸發條件 |
| --- | --- | --- |
| 401／403 | `invalid_bearer`、`insufficient_scope`、`card_not_granted` | 令牌、scope 或卡片授權不足。 |
| 404 | `card_not_found` | 獲授權的卡片已不存在。 |
| 428 | `idempotency_key_required`、`if_match_required` | 缺少必要請求頭。 |
| 412 | `stale_card_settings` | 新命令的 ETag 與目前設定版本不符。 |
| 409 | `idempotency_key_reused` | 已用同一鍵受理不同的卡片、動作、參數或 ETag。 |
| 409 | `command_in_progress` | 同鍵再平衡仍在派送，可以用原請求重試。 |
| 409 | `command_outcome_unknown` | 同鍵再平衡曾佔位，派送結果無法確認。 |
| 409 | `card_closing`、`rebalance_already_queued`、`card_command_unavailable`、`reset_in_progress` | 目前卡片或全賬戶清理狀態不允許受理。 |

命令和控制台寫入共用全賬戶 reset 准入。控制台與背景設定寫入推進同一 SQLite 版本。設定變動保存在控制面。本階段直接使用新建表定義。

## 整合客戶端

從倉庫根目錄重跑 HTTP／WebSocket 整合測試。

```bash
CARGO_BUILD_JOBS=1 cargo test -p arb-engine --test core_v1_client
```

測試在本機隨機端口啓動真實控制路由，以臨時 SQLite 保存令牌、卡片和命令回執。它驗證原鍵重試、過期版本、授權拒絕、斷線回放及停牌／恢復通知。執行結果和品種狀態轉換在事件發佈邊界模擬。
