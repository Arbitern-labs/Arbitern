# arbitern 0.0.80 產品執行矩陣

本文檔是 arbitern 0.0.80 原始 bundle 到 Rust 六邊形實現的執行語義對照表。權威輸入是
`SourceCode/qqq-bot-analysis/versions/qqq-bot-0.0.80/extracted/qqq-bot-0.0.80.pretty.js`；行號僅對應該文件的 SHA-256
`1ceb83b1e00d798110b54f16625fcb44110413831353b00b5ff27b4a219d0cdb`。表中的“空”表示 arbitern `prepare` 明確返回 void，不是未調查。

本表的自動選擇最高槓桿描述僅爲參考項目原始行爲。當前生產代碼按用戶要求改爲每腿手動選擇、默認 1×、交易所範圍校驗；舊記錄未設置時沿用交易所現狀，不自動選檔。當前行爲以[訂單執行契約](./order-execution.md#手動槓桿準備與只讀範圍)爲準。

持倉模式也有明確生產偏差：2026-09-15 起，支持雙向的合約執行要求交易所已啓用雙向；程序檢查並提示用戶切換，具體模式和字段見[雙向持倉要求](./order-execution.md#雙向持倉要求2026-09-15)。本表中的單向參數、Bybit 僅單向發送 reduceOnly 等是參考 bundle 原始行爲，不是當前生產合同。

## 參考 bundle 與當前生產邊界

- arbitern 原始 Executor 每 500ms 收斂兩腿目標並使用固定 5 tick 侵略性限價；這是參考 bundle 的行爲。本項目正常交易只由行情 Tick 喚醒，不平衡修復和訂單事實恢復都複用獨立的 150ms 補倉掃描，不新增固定週期的正常下單任務。
- 只有開倉計劃調用 `prepare`。任一開倉的行情或 prepare 失敗都抑制本輪所有開倉，但不阻斷可執行減倉。
- 原始 bundle 的 `place` 確認差異（直返成交量、查單最多 10 次、每次間隔 200ms，以及 `DirectResult`、`PollOrder`、`PollCancelThenPoll` 包裝）只用於下面的 arbitern 語義對照，不是當前 Rust submit 的同步確認流程。當前 submit Future 返回即結束本輪；請求已經發出後的 `Transport`、`Protocol`、`Rejected`、`Indeterminate` 必須保留 identity-bound pending，由 `OrderRecoveryPort` 和 150ms 補倉掃描按[訂單執行契約](./order-execution.md)恢復。
- 當前生產只在請求未發出的 `InvalidOrder`、`Authentication`、`UnsupportedMarket` 時撤銷本地 Intent；匹配 client ID/venue order ID 的正成交終態或完整 `immediately_filled` ACK 才確認成交。兩腿未知或限次救援用盡時停止自動重發，遲到事實仍可覆蓋 pending；賬戶快照不能單獨推測成交。

## 20 產品 `prepare` 與下單字段

| arbitern 產品 | `prepare` 原始語義 | `place` 關鍵字段 | 直接證據 |
|---|---|---|---|
| Binance Futures | 標準/統一賬戶分支都按“當前倉位 + 開倉 delta”的絕對名義選覆蓋風險檔位的最高槓桿，必要時調 `leverage`；標準賬戶遇到賬戶槓桿上限會降檔再試 | `LIMIT + IOC + RESULT + positionSide`；單向模式減倉傳 `reduceOnly` | 65114–65703, 80365–80371 |
| Binance Spot | 空 | `LIMIT + IOC + RESULT`，base quantity | 80456–80657 |
| Binance Stock | 空；place 前檢查交易階段、品種可交易、延長時段碎股和暫停狀態 | `quoteAsset=USDC`, `LIMIT`, `DAY`, `walletType=MAIN`, `tokenize=false`, 交易時段 RTH/EXTENDED | 80798–81119 |
| Bybit Futures | 先用最小可下單數量調 `linearPreCheck`，指定協議錯誤轉爲 AgreementRequired；非統一分支再按名義風險檔位設置買/賣槓桿 | `linear`, `Limit + IOC`, hedge mode 用 `positionIdx=1/2`，one-way 傳 `reduceOnly` | 82710–83091 |
| Bybit Spot | 空 | `spot`, `Limit + IOC`, `isLeverage=0` | 83092–83260 |
| Bitget Futures | Classic 和 UTA 均按開倉後絕對名義選 tier/leverage 並設置槓桿；Classic 同時讀 margin mode，UTA 區分 crossed/isolated 與 hedge/one-way 字段 | Classic: `limit + ioc`, `tradeSide`/`reduceOnly`; UTA: `limit + ioc`, `marginMode`, `posSide`/`reduceOnly` | 81436–81498, 81891–81948 |
| Bitget Spot | Classic/UTA 均爲空 | Classic/UTA 均爲限價 IOC；UTA 的交易所特殊現實資產分支可改用 market + quote quantity | 82223–82315, 82459–82539 |
| Gate Futures | 統一賬戶分支爲空；標準賬戶按開倉後名義選 risk tier，依次設置 leverage/cross leverage limit 和 risk limit | `size` 爲帶符號合約張數，`tif=ioc`，減倉 `reduce_only=true` | 84356–84808 |
| Gate Spot | 空 | `limit + ioc`，下單後查單確認實際成交量 | 84809–84959 |
| Gate Stock | 空；place 前檢查品種 tradable 和暫停狀態 | `price_type=market`, `trading_session=regular`, `time_in_force=day`，下單後查單 | 84975–85174 |
| OKX Futures | 按開倉後張數選 position tier，調 `setLeverage(instId, lever, mgnMode=cross)` | `tdMode=cross`, `limit + ioc`；hedge mode 傳 `posSide`，one-way 減倉傳 `reduceOnly` | 86420–86707 |
| OKX Spot | 空 | `tdMode` 取賬戶模式，`limit + ioc` | 86708–86823 |
| Hyperliquid Futures | 拒絕已移除品種；按開倉後名義選 tier，結合是否 isolated-only 調 `updateLeverage` | action `order`, `limit.tif=Ioc`, 減倉 `r=true` | 85192–85503 |
| Hyperliquid Spot | 空 | action `order`, `limit.tif=Ioc`, `r=false` | 85504–85765 |
| Aster Futures | 按開倉後絕對名義選 leverage bracket，必要時調 `leverage` | `LIMIT + IOC + RESULT + positionSide`；單向模式減倉傳 `reduceOnly` | 79753–80174 |
| Aster Spot | 空 | `LIMIT + IOC` | 80175–80364 |
| Kraken Futures | 不自動改槓桿；若該 symbol 存在用戶 leverage preference，直接阻止開倉 | `orderType=ioc`, `limitPrice`，減倉 `reduceOnly=true` | 85766–86169 |
| Kraken Spot | 空 | `ordertype=limit`, `timeinforce=IOC` | 86170–86419 |
| Gate CrossEx Futures | 按開倉後名義選 risk limit 和 leverage，必要時調 `setLeverage` | 一般限價下單；滿額減倉優先 `closePosition`；按 CrossEx 狀態查詢成交 | 83799–84104 |
| Gate CrossEx Spot | 空 | CrossEx 限價下單並從共享私有流/查單確認成交 | 84105–84355 |

## 20 產品成交與資金費歷史

所有實現都在 Adapter 內窮盡交易所分頁/時間切片，按調用者的半開納秒窗口再次過濾並升序返回，`next_cursor=None` 表示該窗口已完整耗盡。Spot/Stock 產品資金費顯式爲空。

| arbitern 產品 | Fill 權威路徑與完整性語義 | Funding 權威路徑 | 關鍵歸一化 |
|---|---|---|---|
| Binance Futures | Classic `/fapi/v1/userTrades`；Portfolio `/papi/v1/um/userTrades`；7 日切片，1000 飽和遞歸二分 | `/fapi/v1/income` 或 `/papi/v1/um/income`，`FUNDING_FEE` | Sell 負數量、commission 負 fee、maker/taker |
| Binance Spot | `/api/v3/myTrades`；1 日切片，1000 飽和遞歸二分 | 空 | `isBuyer=false` 爲 Sell；commission 負 fee |
| Binance Stock | open-orders + 全量 order/trade history，100 行、最多 200 頁；按訂單聚合且執行量必須覆蓋 filledQty | 空 | VWAP、USDC order fee、僅完成且非零訂單 |
| Bybit Futures | `/v5/execution/list` linear，7 日窗、100 行 cursor | `/v5/account/transaction-log`，`SETTLEMENT`，50 行 cursor | `Funding` 不算 fill；BustTrade=強平、AdlTrade=ADL |
| Bybit Spot | `/v5/execution/list` spot，100 行 cursor | 空 | Trade/BlockTrade 或 `arbitern-s-` link；execFee 取負 |
| Bitget Futures | Classic `/api/v2/mix/order/fill-history`；UTA `/api/v3/trade/fills`；7 日窗 + native cursor | Classic bill；UTA 四種 settle financial-record | 同資產 feeDetail 求和取負；tradeSide 映射原因 |
| Bitget Spot | Classic `/api/v2/spot/trade/fills`；UTA `/api/v3/trade/fills` SPOT；7 日窗、100 行 cursor | 空 | 賬戶初始化確定 Classic/UTA，不能混用 |
| Gate Futures | `/futures/usdt/my_trades`，整秒邊界、1000 行分頁 | `/futures/usdt/account_book` `type=fund` | size × quanto_multiplier；POINT/USDT fee fallback |
| Gate Spot | `/spot/my_trades`，30 日窗 + 整秒邊界、1000 行分頁 | 空 | Sell 負數量；arbitern `text` 原因分類；fee fallback |
| Gate Stock | active orders + `/stock/orders/history` 全分頁 | 空 | 完成訂單聚合；catalog commission 計算 fee |
| OKX Futures | `/api/v5/trade/fills-history`，100 行，`after=last.billId`，end 加 60 秒後精確回濾 | `/account/bills` 或 6 日外 `/account/bills-archive`，type 8/subtype 173/174 | fillSz × ctVal；subType 精確映射強平/ADL；保留 fee 符號 |
| OKX Spot | 同一 fills-history，`instType=SPOT` | 空 | 原始 fillSz；subType 原因映射 |
| Hyperliquid Futures | `/info userFillsByTime`，2000 飽和遞歸二分 | `/info userFunding`，500 飽和遞歸二分 | 使用 trading account 而非 API Wallet signer；backstop=ADL |
| Hyperliquid Spot | `/info userFillsByTime`，2000 飽和遞歸二分 | 空 | side A 爲負；feeToken + 負 fee |
| Aster Futures | `/fapi/v3/userTrades`，7 日切片 + 1000 飽和二分 | `/fapi/v3/income` `FUNDING_FEE` | Binance 風格 signed qty/commission/liquidity |
| Aster Spot | `/api/v3/userTrades`，7 日切片 + 1000 飽和二分 | 空 | side SELL 負數量；maker role |
| Kraken Futures | `/api/history/v3/executions`，500 行 continuationToken | `/api/history/v3/account-log`，`funding rate change`，`from=last.id+1` | orderData fee 取負；liquidation/assignor/assignee/unwind 原因 |
| Kraken Spot | `/0/private/TradesHistory`，整秒邊界 + offset/count | 空 | AssetPairs `wsname` 解析 quote fee asset，不猜 symbol 後綴 |
| Gate CrossEx Futures | `/crossex/history_trades` + `/history_orders`，1000 行；按 order closed_type join | positions/history_positions position-id + account_book FUNDING_FEE | LIQ/ADL 原因；Sell 負 qty；負 fee |
| Gate CrossEx Spot | 同一 trade/order join | 空 | COMMON/LIQ/ADL 原因與 match_role |

## Rust 對齊狀態

1. 20/20 產品都實現 `OrderPreparationPort + OrderExecutionPort + OrderRecoveryPort + ExecutionHistoryPort`；arbitern 產品之外的兼容包裝不進入生產註冊表。
2. `AccountExecutionRegistry` 只按精確 `AccountScope + MarketType` 註冊同一初始化產品實例；禁用或停止產品即註銷，不允許替換成另一賬戶的憑據。
3. HedgingRuntime 在平衡 Tick 上要求兩腿均 Ready、開倉 prepare 全部通過後才併發 place；Tick 對任一訂單結果不做補倉移交。獨立單腿補倉器每 150ms 掃描全部活躍 Hedging，自主發現 pending/不平衡並取得組合鎖。逐腿滑點新建默認五 tick；訂單首次 submit 不同步 query，已發出訂單的 query、Binance Stock cancel/requery 與限次 Astro 救援均在該補倉掃描中按[訂單執行契約](./order-execution.md)推進。
4. EpisodeSettler 每 2 秒掃描，歸零/dust 連續 5 秒後進入 Settling；EpisodeReconciler 等 10 秒後全量拉兩腿權威歷史並原子重建 Closed，失敗 30 秒後重試。
5. Open Episode funding 在啓動 10 秒後每 60 秒調度，Engine 以小時編號去重，每腿從 `max(openTime, latestFunding-2h)` 補拉。
