# 2026-09-06：按 arbitern 已有保護做選擇性修正

本次按用戶決定執行：arbitern 0.0.80 有明確處理的差異才修改；arbitern 同樣未解決或未證實其解決的部分保留，不新增第三套交易流程。參考源碼、版本哈希和原始行號見[23 項源碼對照](./2026-09-06-arbitern-comparison.md)。本記錄不是“23 項事故路徑全部關閉”的結論，也不表示已部署或經過實盤驗收。

## 已採用的參考行爲

| 編號 | 本次實現 | 驗證與保留邊界 |
| --- | --- | --- |
| R01（部分） | Mirror 同版本回報更新 authority，但不 prune Intent；保留 REST 請求期間 revision 准入。 | 同版本私有幀、同版本 REST、版本推進迴歸。無版本或未實際覆蓋訂單的新版本幀仍沿用既有行爲，不新增訂單恢復協議。 |
| R03 | Fill/Funding 只有唯一匹配活躍 Hedging 才投影；多匹配只歸檔告警，不選首條、不定格 scale、不改 ADL 目標。 | 唯一普通 Fill、唯一 ADL、歧義 ADL 均有迴歸。歧義 ADL 不自動處理是按用戶要求保留的 arbitern 行爲，不另發明選主或補償流程。 |
| R04（部分） | 策略評估和修復下單先檢查兩條精確賬戶產品已運行、完成初始快照並管理對應 instrument。 | 有另一產品事實/私有事件不替代產品初始就緒；缺少對側執行產品時不向健康腿下單。不新增逐 instrument 權威覆蓋賬本。 |
| R08（部分） | 開倉容量量化爲零時，價差循環仍可進入或保持 Closing，目標歸零；不在此之前因開倉容量返回。 | 核心狀態機與實際 Worker 價格上漲場景迴歸。正常單批金額上限/共同 lot 仍保留；單批金額本身不足合法一手時仍不交易，不能聲稱所有金額限制導致的平倉阻塞均已消除。 |
| R09 | 補倉按選定腿自己的 quantity step 和動作 BBO 換算單批上限，不使用雙腿共同 lot。 | 選定腿 0.01、對側 step=1，配置單批金額允許 0.01 時能修復。仍保留兩腿金額的一半作爲該腿預算，不刪除用戶金額約束；dust 分類在裁剪前完成。 |
| R10 | 獨立補倉器的純減倉只要求實際交易腿有完整新鮮 BBO，對側報價失效不阻止健康腿減多餘倉。 | 對側 3 秒前報價下純減倉成功，實際交易腿缺報價仍阻塞；FillLess 擴倉與正常雙腿仍要求雙方有效報價，兩腿賬戶就緒與無 pending Intent 不變。 |
| R11（部分） | 唯一補倉器按穩定順序取得組合鎖，同輪獨立組合最多 16 路併發執行。 | 注入第一組合 place 等待，第二組合能在其返回前提交；ACK 後仍持鎖等待 authority。保持 150ms 單掃描器，同輪全部返回後才下一輪，慢項仍可能拖延後續輪次。 |
| R15 | 正常和修復的 Spot 可用餘額 seed 使用錢包 Position 事實的 OneWay 鍵，Intent 不再另建 Long/Short 鍵。 | 可用額與總額不同的夾具確認仍使用 available；更新錢包 Position 能清除同鍵 Intent。不把裸 Balance 事件當作額外的成交確認通道。 |
| R16 | AccountPosition 增加可選 net_side；明確原生淨倉保留 Buy/Sell，quantity 仍爲非負。正常和修復不把已知反向淨倉當作配置腿的同方向 magnitude。 | Binance、Bybit、OKX、Hyperliquid 等原生淨倉解析與 Domain/消費者測試；現金、顯式 hedge ledger、舊 JSON 兼容不改身份。按本項目嚴格雙腿/獨立補倉合同，方向衝突時阻塞，不照搬 arbitern 的 signed Number，也不增加自動反手流程。 |
| R17 | Gate Futures query/cancel 傳入該產品合約倍率，requested/filled/left 全部歸一成基礎幣。 | 10000 張、left=7500、倍率 0.0001 → 已成交 0.25；全部成交 → 1。其他產品沿用倍率 1，歷史路徑已有正確倍率不重複相乘。 |
| R20（部分） | 共享公共 poller 價格檔與輔助檔使用獨立循環；Aster 每個 symbol 完成即發佈，不在 collect 全批後發佈。 | 阻塞輔助請求時價格仍發佈，取消後兩循環 join。Binance USDⓈ-M 已在單 symbol 內發佈無需再改；每檔下一輪仍等待本輪最慢請求，單 symbol 內屏障/時間戳語義不變。 |
| R21 | Unix SIGTERM 和 Ctrl-C 使用同一停止入口進入既有 Application 取消/join。 | 隔離測試子進程安裝監聽後接收真實 SIGTERM，斷言 Terminate 並正常退出；不向生產發信號。未改變啓動順序、HTTP graceful 參數或在途訂單恢復設計。 |

## 按要求不改

| 編號 | 保留的行爲/邊界 |
| --- | --- |
| R02 | 提交後不確定錯誤的各產品包裝與恢復缺口；arbitern Mr 同樣會失敗回滾，本次不改已有 Indeterminate 契約或逐產品確認模式。 |
| R05 | 事實已入庫但投影/ADL 後續失敗的重放缺口。 |
| R06 | prepare 後、place 前沒有第二次 TTL 檢查。 |
| R07 | Worker 重建的 Closing 狀態恢復；arbitern 沒有相同循環狀態機。 |
| R12 | 停用/刪除和最後 place 之間沒有統一最終屏障；不復制不相關的賬戶生命週期結構。 |
| R13 | 刪除和舊賬戶刷新結果之間的競態；arbitern 也未證實消除。 |
| R14 | 完整舊錶單覆蓋新狀態，沒有 revision/ETag 條件。 |
| R18 | 缺 ACK/venue ID 時按客戶端 ID 恢復訂單的缺口。 |
| R19 | 舊 REST 晚到覆蓋較新 WS 的跨源順序；不增大 TTL，也不爲舊報價僞造新時間戳。 |
| R22 | 端口綁定/啓動順序與單活所有權；arbitern 對應保護未驗證。 |
| R23 | 全局 Fill Hub 和 Mirror 緩存容量；本項目已有 Stock 終態 2000 項去重，不把 arbitern 局部緩存規則擴大成全系統新回收協議。 |

U01–U05 的崩潰窗口、外部字段待確認、部署認證與實盤故障演練邊界保持原審查口徑。尤其不添加 SQL 意圖預寫、不將日誌變成資金事實來源、不部署、不操作真實交易。

## 驗證

生產變更對應確定性迴歸在 Domain、Engine、Apps 和相應 Adapter 中。本輪結果：

- `cargo test --workspace --quiet`：701 項通過、14 項按配置忽略、0 失敗；未運行手動聯網/實盤/基準測試。
- `cargo clippy --workspace --all-targets -- -D warnings`：通過。
- `cargo fmt --all -- --check`、`scripts/check-execution-contract.sh`、`git diff --check`：通過。
- `CARGO_TARGET_DIR=target cargo test --manifest-path docs/audits/2026-09-06-p0-repro/Cargo.toml --quiet`：8 項通過，分別觀察已採用保護和刻意保留的行爲。
- `node docs/audits/2026-09-06-arbitern-mirror-probe.mjs`：7 項通過，包括確認 arbitern 自身仍存在的 3 個 Intent 覆蓋缺口；這裏的通過不是“共有風險已消除”。

未執行 commit、push、合併、部署或真實賬戶交易。歷史復現包僅用於說明“已修/保留”的差異，不替代正常 workspace 門禁。
