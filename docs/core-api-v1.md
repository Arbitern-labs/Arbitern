# Core API v1

`/api/core/v1` 是凍結的 Core 合同。所有路由以 `Authorization: Bearer <token>` 驗證，包含 WebSocket 升級。控制台可簽發公開 API 令牌。受管 Deno 插件在專用 loopback 入口使用短期實例 Bearer。目錄與行情權限涵蓋公開目錄，卡片讀取、命令和事件另須各自的主體授權。控制台使用獨立的 [控制台 API](./control-api.md)。

## 版本政策

v1 可新增路由、可選欄位和事件類型。客戶端應忽略未知的回應欄位，跳過未知事件類型並正常推進游標。移除欄位或路由，或改變既有語義（如單位、權限、命令效果或回放行爲），須升主版本。

## 目錄與行情 REST

下表路徑以 `/api/core/v1` 為前綴。

| GET 路徑 | Scope | 資料 |
|---|---|---|
| `/catalog?venue=&market_type=&q=&cursor=&limit=` | `read:catalog` | 公開品種、資產、組鍵、`symbol` 和交易狀態 |
| `/catalog/groups?q=&cursor=&limit=` | `read:catalog` | 按 `(underlying, name)` 分組的目錄成員 |
| `/markets/specs?symbol=…` | `read:catalog` | 價格及數量步進、最小委託和現有公開產品規格 |
| `/markets/funding?symbol=…` | `read:markets` | 最新費率、週期、下次結算和費率觀測時間 |
| `/markets/snapshot?symbol=…` | `read:markets` | 最新完整 BBO、來源時間和序號、接收時間及新鮮度 |

目錄回傳 `{version,total,items,cursor}`，預設每頁 50 筆並限制在 1–200 筆。下一頁沿用原查詢條件及回傳的 `cursor`，值為 `null` 時已達末頁。`version` 是進程內的目錄版本。分頁讀取當前目錄版本，需同版資料時，發現版本變動便從第一頁重取。分組的 `total` 和頁大小按成員列計算，同組可跨頁，客戶端按 `(underlying, name)` 合併 `members`。尚無產品元資料時，目錄的 `trading_status` 為 `null`。

目錄項包含 `symbol`、`venue`、`market_type`、`instrument`、`name`、`base_asset`、`quote_asset`、`kind`、`group`（`underlying`、`name`、十進制字串 `divider`）及 `trading_status`（`trading`、`halted` 或 `null`）。`kind` 為 `spot`、`contract`、`margin` 或 `other`，`underlying` 為 `coin`、`equity` 或 `commodity`。部分產品另有 `reality`、`tokenized` 或 `wsname`。分組項包含 `underlying`、`name`、`members`。
派生產品若已由 Core 對應至原生市場，可附加 `native_history_symbol` 完整品種鍵。

批次端點接受 1–64 個重複的 `symbol=venue:market_type:instrument` 參數，保留請求順序。原生品種可以包含冒號，品種身份須與目錄中的 `symbol` 完全一致。格式錯誤回傳 400，任何品種不在公開目錄時整批回傳 404。成功回傳 `{items:[{symbol,status,data}]}`。交易數值用十進制字串，時間單位為納秒。

- 規格與資金費已有資料時為 `available`，冷啓動或缺少資料時為 `unavailable`。已知無資金費的現貨及槓桿現貨回傳 `not_applicable`。費率已到達而週期或下次結算未到達時，相應欄位為 `null`。
- BBO 按接收時間和現有 2 秒窗口判定 `fresh` 或 `stale`，兩者均攜帶同幀的四個價格及數量欄位和來源時間。來源序號缺失時為 `null`。無有效完整 BBO 時為 `unavailable`。所有不可用狀態的 `data` 均為 `null`。

| `data` | 欄位 |
| --- | --- |
| 規格 | `pair`、`venue`、`market_type`、`instrument`、`base_asset`、`quote_asset`、`settle_asset`、`instrument_kind`、`contract_multiplier`、`contract_multiplier_asset`、`price_tick`、`quantity_step`、`min_quantity`、`max_market_quantity`、`min_notional`、`status`（原生狀態）、`trading_status`、`risk_limit_source`、`maintenance_margin_tiers`、`time`、`timeliness`、`source`。產品不提供的可空規格用 `null`。維持保證金分檔含 `tiers[{id,notional_floor,maintenance_margin_rate}]`、`observed_at_ns`、`source`。 |
| 資金費 | `rate`（下期費率的比例值）、`interval_ns`、`next_settlement_ns` 為十進制字串，`observed_at_ns` 為整數。 |
| BBO | `bid_price`、`bid_size`、`ask_price`、`ask_size` 為十進制字串，`source_at_ns`、`received_at_ns` 為整數，`source_sequence` 為整數或 `null`。四字段 schema 不變；Gate Stock（`venue=gate`、`market_type=stock`）的兩側 size 在可用時均是假設為現有 instrument metadata 正 `max_order_volume` 的容量值，不是實測流動性，消費者不得將其視為盤口深度。metadata 不可用時仍按不可用狀態返回，freshness/plausibility 語義不變；UI 和 debug tick 表應標示為「假定量」/`assumed`。 |

查詢直接使用 Core 的公開目錄、參考資料和行情內存快照，訂閱集合在請求前後保持一致。未訂閱品種可出現在目錄中，其行情及規格是否可讀取決於 Store 目前是否已有資料。GET 在暫時性網絡或服務錯誤後可退避重試，重取的是當前資料。遇到 `unknown_symbol` 時先刷新目錄。

### 行情歷史（v1 追加）

| GET 路徑 | Scope | 資料 |
|---|---|---|
| `/markets/candles?market=&pair=&from=&to=&interval=` | `read:markets` | 閉合 1m K 線或 UTC 對齊的 5m K 線 |
| `/markets/rates?market=&pair=&from=&to=&kind=` | `read:markets` | 原生溢價或已結算資金費率 |

兩條路由沿用控制台的市場鍵、原生幣對、毫秒窗口校驗及返回格式。K 線與控制台共用 Core 快取。`interval` 缺省為 `1m`，也接受 `5m`。`kind` 接受 `premium` 或 `funding`。價格、成交額和費率以十進制字串返回。市場覆蓋和錯誤語義見 [控制台 API](./control-api.md)。

## 行情 WebSocket

`GET /api/core/v1/markets/stream` 以 `Authorization: Bearer <token>` 升級，要求 `read:markets`。同一令牌最多兩條連線，超出回傳 HTTP 429。兩條連線合計最多 64 個品種名額。同一品種在不同連線分別計入名額，在同一連線內去重。

| 客戶端 JSON | 行爲 |
|---|---|
| `{"type":"subscribe","symbols":["okx:swap:BTC-USDT-SWAP"]}` | 按公開目錄整批校驗並原子替換連線的 BBO 品種。首次成功建立租約。空集合立即釋放品種，連線可以繼續使用。 |
| `{"type":"renew","lease_id":1}` | 驗證當前租約和令牌資格，續期 30 秒，回傳 `{"type":"renewed","lease_id":1}`。建議每 10 秒續期。 |
| `{"type":"resync"}` | 在當前租約重取完整快照。 |

首次訂閱、替換與重同步回傳 `{type:"snapshot",lease_id,epoch,seq:0,items}`。每次快照增加 `epoch`，每批增量回傳 `{type:"delta",epoch,seq,items}` 並將同一 epoch 的 `seq` 加一。新快照取代當前視圖。遇到跳號時發送 `resync`。斷線後退避重連，重新發送 `subscribe` 並以新連線上的快照建立視圖。每 200 ms 合併各品種最新的完整 BBO，只有內容或可用狀態變化才進入增量。每列的 `symbol`、`status` 和 `data` 沿用 REST 快照格式。

WebSocket 升級與續租時按身份 ID 查詢當前令牌並檢查 `read:markets` 權限。

請求錯誤回傳 `{type:"error",code}`。

| code | 觸發條件 |
| --- | --- |
| `invalid_command` | 文字幀的 JSON、命令或參數不合法 |
| `invalid_query` | 去重後超過 64 個品種 |
| `invalid_symbol`、`unknown_symbol` | 品種鍵格式錯誤或不在公開目錄 |
| `symbol_quota` | 超出同一令牌的合計品種名額 |
| `subscription_unavailable` | 暫時無法更換訂閱，可退避後重試 |
| `invalid_lease` | 尚未訂閱即續租／重同步，或續租 ID 不符 |

訂閱被拒絕時保留上一份租約品種。未首次訂閱的連線最多保留 30 秒。首訂後按最後一次續租計算 TTL，替換和重同步沿用當前期限。每連線最多排隊兩個輸出幀，另有最多一個寫入中的幀。佇列滿、寫入超過 2 秒、斷線、TTL 到期、令牌撤銷或服務停機均關閉流並釋放租約。暫時無法移除物理訂閱時，背景重試，連線名額立即歸還。

## 交易所自檢

以下是 Core v1 的新增端點。

| 方法與路徑 | Scope | 結果 |
| --- | --- | --- |
| `GET /api/core/v1/self-check` | `read:selfcheck` | `{settings, latest, history, running}`。其中 `latest` 可為空，`history` 由新到舊，最多 30 次。 |
| `POST /api/core/v1/self-check/run` | `run:selfcheck` | 空請求或 `{}`，受理回 `202`。已有自檢時回 `409 self_check_busy`。 |

`settings` 含 `enabled` 和 `time_utc`（`HH:MM`）。報告含 `id`、`trigger`、`started_at` 和 `finished_at`（UTC RFC 3339）、`version`、`summary`（`pass`、`fail`、`skipped`、`instruments_halted`、`specs_rejected`）、`checks` 及 `data_anomalies`。每項檢查保留交易所、產品、`category`（`public`、`private` 或 `order_chain`）、可選的本地賬戶 ID、公開品種、檢查名、狀態、錯誤類型、欄位、訊息及耗時毫秒數。`account` 保持可空；目前啟用的報告只產生 `category=public`，公共檢查的賬戶為 `null`，`private` 和 `order_chain` 僅為向後兼容的預留類別，現在不會出現在報告中。Core 只提供唯讀自檢，排程設定由控制台管理。未知請求欄位回 `400 invalid_self_check_run`。

現有 REST 快照提供最新成交價，因此 `rest_bbo` 會標記為 `skipped`。WS BBO 新鮮度使用 `TickStore` 已提交的行情。資金費即時值使用已訂閱品種的公開報價，與最新已結算費率比較。缺少可比較值時，報告會顯示原因。`instruments_halted` 和 `specs_rejected` 計算已抽查品種中停牌或規格驗證失敗的數量。

## 事件流

`GET /api/core/v1/events/stream` 使用 WebSocket 升級和 `Authorization: Bearer <token>`。在 URL 查詢中重複 `card_id` 或 `symbol` 指定固定篩選集合。完整品種鍵格式為 `venue:market_type:instrument`。每條連線需要 1 至 64 個不同主體，每令牌最多兩條事件連線。連線期間撤銷令牌會關閉會話。

所有連線需要 `read:events`。卡片事件另需 `read:cards`，且每個卡片 ID 都要在令牌的 `grants.cardIds` 內。品種事件的完整鍵都要在 `grants.symbolKeys` 內。指定 `self_check=true` 可訂閱全實例自檢完成事件，另需 `read:selfcheck`，並佔一個主體名額。升級前會拒絕任何未授權的主體，即時與回放套用相同條件。控制台令牌經 `POST /api/v1/tokens` 配置授權，變更時簽發新令牌並撤銷舊令牌。Deno 實例使用操作者批准的插件授權。

事件信封含 `id`、`cursor`、`occurred_at_ms`、`type`、`subject` 和 `data`。主體為 `{card_id}`、`{symbol}` 或 `{self_check: true}`。定點十進制使用字串，時間使用整數 Unix 毫秒。

`notification_lines` 是可省略的頂層欄位，值為非空字串陣列。Core 實際產生的閾值和價格提醒附帶既有投遞文案，保留名稱、腿標籤和格式。停牌和復牌附帶品種標籤和原生狀態，同一事件的品種授權不暴露相關策略名稱。其他事件省略此欄位。消費者可按欄位存在與否選擇投遞；其缺失沒有額外判定語義。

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
| `selfcheck.completed` | `run_id`、`status`（`pass` 或 `fail`）、`failed_checks`、`venues_failed`。報告成功保存後發出。 |

市場與事件流的連線名額各自計算。事件篩選在本次連線內固定，變更篩選時建立新會話。新會話從分發器當前位置開始。使用相同篩選重連時，在查詢參數 `cursor` 傳入最後已處理的游標，分發器從該位置之後續送。按 `id` 去重，將游標當作不透明字串保存。控制幀 `{"type":"checkpoint","cursor":"…"}` 標記起點或推進已過濾事件的位置。先處理前面的可見事件，再保存 checkpoint。

分發器在本進程保留最近 4096 筆。遇到重啟、游標過期、連線落後或入口丟失，服務器回 `{"type":"resync_required"}` 後結束會話。重新讀取可取得的授權狀態，省略原游標重新訂閱。一次性提醒只能從仍有效的回放窗口重取。慢讀寫入超時時直接斷線。

事件來自既有 Engine 判定，渠道由內置通知插件投遞。Tick 和修復提交結果只在執行返回且組合鎖已釋放後送往分發器。閾值與品種巡檢由各自背景任務發布。入口滿或分發器丟棄舊代事件時，每筆丟失都計數並使當前游標失效，交易繼續。跨輪持鎖的修復工作暫存最多 4096 筆結果，超限時在釋鎖後報告缺口。事件流依照分發器接收順序，供觀察與提醒使用。

## 卡片狀態與命令

`GET /api/core/v1/cards/{id}` 需要 `read:cards` 和 `grants.cardIds` 內的精確卡片 ID。回應含 `id`、`status`（`running`、`disabled` 或 `reduce-only`）、字串格式的 `quantity`、`closing` 和 `stopped`。回應的 `ETag` 是設定版本。行情、原單待確認時間及其他運行值更新時，設定版本可維持原值。

`POST /api/core/v1/cards/{id}/commands` 需要 `cmd:cards` 和 `grants.commandCardIds` 內的精確卡片 ID。讀取與命令分別授權。請送出 `Content-Type: application/json`、單一 `Idempotency-Key`（1–128 個可見 ASCII 字元）和單一 `If-Match`，後者原樣傳送讀到的設定 ETag。顯式 `close` 可傳 `If-Match: *`，以當時版本受理並優先於自動停用或背景升版。

| JSON | 受理效果 |
| --- | --- |
| `{"action":"enable"}` | 啓用普通信號，解除資金不足造成的停用。其他 stopTrade 仍沿用既有清除規則。 |
| `{"action":"disable"}` | 暫停普通信號，風險強減仍可執行。 |
| `{"action":"close"}` | 先保存零目標及 `reduce-only`。333ms 修復器按已確認倉位獨立減倉，有同腿未知平倉單時先確認原單。 |
| `{"action":"rebalance","mode":"fill"}` 或 `{"action":"rebalance","mode":"reduce"}` | 登記一次請求，由下一次符合條件的兩腿行情消費。顯式平倉優先。每張卡片最多保留一個待消費的再平衡。 |

受理回 `202`、`{"command_id":"…"}` 和受理後的設定 ETag。訂單及成交確認沿用既有執行鏈路。顯式平倉期間，Core 只受理 `close`。回執按令牌 ID 與命令鍵保留 24 小時重放窗口，過期記錄在後續命令受理時清除。授權後用同一鍵、卡片、動作、參數和原 ETag 重試，回傳原受理結果。設定命令的設定、版本及回執一併提交，重啓從已提交設定恢復。平倉進行中再次請求 `close` 回 `202`，設定版本維持原值。再平衡只保存一筆受理回執，然後登記當前進程內的請求。進程在派送前退出會失去這次登記，已受理的鍵仍重放原回執。

| HTTP | 錯誤碼 | 觸發條件 |
| --- | --- | --- |
| 401／403 | `invalid_bearer`、`insufficient_scope`、`card_not_granted` | 令牌、scope 或卡片授權不足。 |
| 404 | `card_not_found` | 獲授權的卡片已不存在。 |
| 428 | `idempotency_key_required`、`if_match_required` | 缺少必要請求頭。 |
| 412 | `stale_card_settings` | 新命令的 ETag 與目前設定版本不符。 |
| 409 | `idempotency_key_reused` | 已用同一鍵受理不同的卡片、動作、參數或 ETag。 |
| 409 | `card_closing`、`rebalance_already_queued`、`card_command_unavailable`、`reset_in_progress` | 目前卡片或全賬戶清理狀態不允許受理。 |

命令和控制台寫入共用全賬戶 reset 准入。清理進行中或未完成時，Core v1 命令和同鍵重試均回 `409 reset_in_progress`。控制台與背景設定寫入推進同一設定版本。

網絡超時、斷線或暫時性服務錯誤使結果不明時，在回執窗口內使用原鍵及原請求重試。收到 `stale_card_settings` 後重新讀取卡片，重新評估後以新鍵和新 ETag 提交。超過回執窗口後再次提交可能被視為新命令。

## MCP

`/api/core/v1/mcp` 以 MCP（Model Context Protocol）提供同一組 Core v1 能力，供 Claude Code、Codex、Cursor 等 AI 客戶端使用。傳輸為無狀態 Streamable HTTP，只回 JSON，支援 2026-07-28 及 2025-11-25 等舊版協議。入口預設關閉，在「設定 → MCP」開啟，設定保存在控制目錄的 `mcp-settings.json`，即時生效。關閉時回 `404 mcp_disabled`。

每個請求需要 `Authorization: Bearer <token>`，使用控制台簽發的同一種訪問令牌。缺少或無效令牌回 `401` 並帶 `WWW-Authenticate: Bearer`。帶 `Origin` 的瀏覽器請求一律拒絕。MCP 不增加權限：每個工具在進程內轉發到對應的 Core v1 路由，沿用 scope、卡片授權、`Idempotency-Key`、`If-Match` 和錯誤碼。`tools/list` 只列出令牌具備 scope 的工具。Core v1 的錯誤以工具結果 `isError=true` 回傳，內容為 HTTP 狀態和原錯誤信封。MCP 只掛在公開入口，不在插件 loopback 入口提供。

| 工具 | Scope | 對應路由 |
| --- | --- | --- |
| `search_catalog`、`list_catalog_groups` | `read:catalog` | `/catalog`、`/catalog/groups` |
| `get_market_specs` | `read:catalog` | `/markets/specs` |
| `get_market_snapshot`、`get_funding` | `read:markets` | `/markets/snapshot`、`/markets/funding` |
| `get_candles`、`get_rate_history` | `read:markets` | `/markets/candles`、`/markets/rates` |
| `list_granted_cards` | `read:cards` | 回傳令牌的 `cardIds` 與 `commandCardIds` |
| `get_card` | `read:cards` | `/cards/{id}`，回應附 `etag` |
| `card_command` | `cmd:cards` | `/cards/{id}/commands` |
| `get_self_check`、`run_self_check` | `read:selfcheck`、`run:selfcheck` | `/self-check`、`/self-check/run` |

`card_command` 必須傳入 `get_card` 讀到的 `expected_etag` 和 `idempotency_key`，不接受 `If-Match: *`，避免模型在未讀取卡片時直接平倉。逾時後以同一鍵重試同一命令；收到 `stale_card_settings` 後重新讀取卡片。事件流仍只經 WebSocket 提供。

若控制台域名由 Cloudflare Zero Trust（Access）或其他身份網關保護，AI 客戶端無法完成瀏覽器登錄。須在網關為 `/api/core/v1/*`（至少 `/api/core/v1/mcp`）設定放行（Bypass）規則；該路徑始終校驗訪問令牌。

## HTTP 錯誤

應用錯誤回傳 `{"error":{"code":"…","message":"…","details":{}}}`。以 HTTP 狀態和 `code` 判斷，`message` 供顯示。框架層拒絕（例如無法解析目錄查詢或 WebSocket 升級）可只回傳 HTTP 狀態和文字。

| HTTP | 錯誤碼 | 觸發條件 |
| --- | --- | --- |
| 400 | `invalid_query`、`invalid_symbol` | 查詢參數或品種鍵不合法 |
| 400 | `invalid_event_subscription` | 事件篩選或游標參數不合法 |
| 400 | `invalid_command_header`、`invalid_card_command` | 命令頭重複或格式不合法，或 JSON 命令無效 |
| 401 | `invalid_bearer` | 缺少令牌，或令牌無效、已撤銷 |
| 403 | `insufficient_scope`、`event_subject_forbidden` | 權限不足或至少一個事件主體未授權 |
| 404 | `unknown_symbol` | 至少一個品種不在公開目錄 |
| 429 | `connection_quota` | 該令牌的對應流名額已用完，待舊連線釋放後再退避重連 |
| 500 | `internal_error` | 服務處理失敗，按各端點的重試語義處理 |


## 整合客戶端

從倉庫根目錄重跑 HTTP／WebSocket 整合測試。

```bash
CARGO_BUILD_JOBS=1 cargo test -p arb-engine --test core_v1_client
```

測試在本機隨機端口啓動真實控制路由，以臨時 SQLite 保存令牌、卡片和命令回執。它驗證六個行情與目錄路由的版本切換、原鍵重試、過期版本、授權拒絕、斷線回放及停牌／恢復通知。執行結果和品種狀態轉換在事件發佈邊界模擬。
