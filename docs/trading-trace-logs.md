# 交易 Trace 日誌

日誌是後臺運維觀察面，不是訂單、成交、倉位、Intent、Episode 或恢復的事實源。交易事實寫入不可變賬本；日誌可丟棄並按保留期清理。

## 熱路徑合同

1. 正常 Tick 從讀取內存快照、計算當前信號和生成計劃開始，到雙腿 prepare/place Future 返回之前，不格式化、發送或持久化交易日誌，不訪問日誌隊列或 SQLite。
2. 333ms 修復掃描器在掃描、原單查詢和檢查失敗時可以使用普通非阻塞 `tracing`；選定顯式 reduce-only 腿後，從 prepare 到 place Future 返回之前同樣不訪問日誌隊列或 SQLite。
3. 兩腿執行 Future 或單腿修復 Future 返回後，運行時在內存組裝一次結果並非阻塞提交；隊列滿、關閉或記錄無效可以丟棄整批並計數，不等待、不重試、不反向改變訂單、Intent、鎖或修復。
4. 正常雙腿在組合鎖內投遞，評估結束後釋鎖。修復單腿在執行 Future 返回後按原路徑投遞，涵蓋掃描器保留組合鎖的情況。
5. `completed` 只表示執行 Future 返回。只有權威私有流或 REST 事實確認成交/殘量完成或合法 dust，才記錄 `converged`。卡片 2.5 秒 reset 只表示賬務投影更新，不代表交易所倉位已清零。

## 最小信封

```json
{
  "timestamp": 1788290000123,
  "level": "info",
  "event": "order.submit.ok",
  "trace": "t1a075f...",
  "message": "訂單提交已被交易所接受",
  "data": {}
}
```

持久表只保存 `id,timestamp,level,event,trace,message,data_json`。`data` 只放定位行爲所需的最小結構化字段，不保存 API Secret、私鑰、Token、簽名串、完整簽名 URL 或未脫敏私有響應。日誌後臺批量寫入，保留最近 3 天並允許按時間清理；清理不刪除交易賬本或卡片訂單事實。

## 事件與 Trace

- `order.submit.ok`、`order.submit.failed`、`order.prepare.failed`、`order.plan.blocked` 表示單腿提交或門禁結果，帶產品、腿、賬戶和訂單標識。合約 prepare 中的遠程設置請求（設置槓桿，Gate 另有風險限額）失敗時，`error` 以 `設置槓桿 2x：…` 形式標明失敗步驟，錯誤類別與交易所 code 不變；未標步驟的 prepare 失敗來自本地校驗或只讀查詢。
- `hedging.diagnostic` 是卡片執行診斷的出現（`warn`，`data.state=start`）與消失（`info`，`data.state=end`）記錄，`trace` 爲卡片 ID，`data.code` 爲診斷碼。後臺每秒只讀內存診斷投影、只在變化時記錄：出現及 code 或 message 變化立即記錄，消失需連續缺席 10 秒才記 `end`，期間以相同 code+message 重新出現視爲持續、不再記 `start`，避免信號貼着閾值時來回刷屏；不進入 Tick→place 熱路徑；組合鎖忙碌與行情暫缺不記錄。該事件單獨保留 30 天，其餘日誌按常規保留期清理。PWA 詳情右欄「錯誤記錄」按卡片讀取並配對顯示。
- `trade.open.completed`、`trade.close.completed`、`trade.adjust.completed` 表示當前正常批次執行返回；它們不表示成交已收斂。
- `trade.*.converged` 只在賬戶權威事實覆蓋成交比例殘量或合法 dust 後產生。
- `order.confirmation.pending` 表示原單仍按原 ID 等待確認；重調產生新 ID 時仍保留舊身份關聯。
- `hedging.tick.waiting`、`hedging.tick.blocked`、`hedging.tick.execution_skipped` 只在分類變化時記錄，並在組合鎖釋放後生成；預熱、FR 20ms 限算、盤口新鮮度、下單限頻以及組合鎖忙（同腿正反卡在同一 Tick 競爭精確組合鎖）這類逐 Tick 瞬時閘門不記錄，也不參與分類變化判斷。兩腿計劃都未提交時，`execution_skipped` 的 `first_result`/`second_result` 寫入具體攔截碼（`PlanBlockReason::code()`，如 `stale-account`、`insufficient-account-position`），卡片提示同樣顯示該碼。
- `hedging.tick.persistent_gate` 記錄瞬時閘門的持續阻塞：組合鎖忙或盤口新鮮度未通過連續命中滿 30 秒記一條 `warn`（`state=start`），離開後記一條 `info`（`state=end`），`elapsed_ms` 爲已持續時長；交替命中（如同腿正反卡逐 Tick 爭鎖）會重置計時，不記錄。它與其他 Tick 觀測一樣在組合鎖釋放後生成。
- `log.dropped`（`data.count`）表示有界隊列滿時丟棄的日誌條數；`log.persist_failed`（`data.count`、`data.error`）表示 SQLite 寫入失敗而丟棄的條數，在下一次寫入成功時補記。兩者由日誌消費者生成，不經過業務路徑。
- 顯式只減倉沒有現成動作 Trace 時使用 `recover` Trace；同一批次與其後續原單確認共用 Trace。

Episode 事件（settling、closed、funding）繼續用於賬務查詢和收益展示，但不爲普通行情製造 Trace，也不作爲正常下單許可。

## 存儲與驗證

Engine 組裝交易 Trace，並通過 Apps 注入的發送端提交有界隊列。Apps 安裝 tracing 採集層，後臺消費者以短事務批量寫入日誌表；日誌消費者退出、擁塞或 SQLite 臨時失敗不阻塞交易路徑。訂單、Fill、Funding、倉位和卡片 reset 事實由各自的賬本/內存投影保存。

合同檢查：

```bash
scripts/check-execution-contract.sh
```
