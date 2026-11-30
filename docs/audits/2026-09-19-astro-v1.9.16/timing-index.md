# Astro v1.9.16：時序與經驗參數索引

返回[總入口](README.md)。本表索引已還原的業務計時，細節與偏移以鏈接章節爲準。所有數值都是樣本常量或表達式，不是網絡實測；JS timer 只安排最早可執行時間，事件循環和請求耗時可使實際間隔變長。`setInterval`、請求結束後 `setTimeout`、事件觸發 debounce、緩存 TTL 與上游頻道速度應分別實現。

## 啓動、策略與恢復

| 所有者 / 觸發 | 參數 | 到期行爲與邊界 |
|---|---|---|
| core app 啓動 | `3000+floor(random()*5001)` ms | 一次版本查詢；[運行時](runtime.md) |
| core 父進程保護 | 5000ms | 檢查 PPID；disconnect 另走退出 |
| core 產品掃描 | 7000ms | 僅掃描未就緒卡片，單飛；不是全目錄或行情輪詢 |
| 交割生命週期 | 啓動一次 + 30000ms | 到期提醒與准入更新；不是自動移倉 |
| core/server 內存檢查 | 60000ms | core heapUsed>580MiB退出；server>380MiB僅記錄 |
| 日誌退出兜底 | 1000ms | flush/finish可更早結束 |
| 正常策略啓動保護 | 1200ms | 此前行情計算直接返回；[狀態機](state-machine.md) |
| FR 同卡計算 | 20ms | 不足間隔跳過 |
| 信號點緩存 | 標準111ms；慢速SF/FF/SS爲288ms、FS/SR/FR爲222ms；搶單0 | 不是訂單間隔；點緩存過期需重新建立，詳細分組見狀態機 |
| 點緩存失效 | 標準60s；慢速SF/FF/SS爲20s、FS/SR/FR爲60s | 超時重置 timestamp 並返回false |
| 盤口有效性 | 默認950ms年齡、300ms偏差；最大超前2000ms | 根據採樣間隔/產品/模式變化，不是統一2s TTL |
| 訂單檢查器 | 333ms 掃描 | 普通項至少4800ms後查詢；CrossEx默認600ms或指定delayMs |
| 策略 pending | 普通嚴格>8000ms；相關OKX DEX腿>38000ms | 進入各策略恢復分支；不代表訂單失敗或成交 |
| Bitget CFD | 提交前5000ms；確認deadline45000ms；查詢等待1100ms | 獨立隊列/確認保護，不能推廣給所有venue |
| core維護退出 | 運行>24h且末次交易>5min | 在策略入口被觸發，不要求持倉爲0 |

## 行情、目錄與賬戶

| 所有者 | 參數 | 用途 |
|---|---|---|
| 公共BBO發佈 | 常見 `now-emitTs > 30ms` | 本地發佈節流；不是丟棄簿更新，也不是上游推送週期 |
| Binance公共訂閱 | `@depth@100ms` / `@depth5@100ms` | 頻道選項；[核心CEX行情](market-core-cex.md) |
| Binance Spot快照落後 | 1000ms | 重新取depth；不是長期REST輪詢 |
| 核心CEX公共連接重連 | 5000ms | 每連接清理/恢復訂閱 |
| 公共連接保活 | Binance S 55000ms、F 60000ms；OKX25000ms；Bybit20000ms；Bitget30000ms；Aster S180000ms、F60000ms | 協議ping/text/JSON不同，見各行情章 |
| 其他CEX/特殊產品 | 每產品獨立 | [Gate/HTX/MEXC/KuCoin/BP](market-other-cex.md)、[HL/Lighter/Ondo/DEX/股票/CFD](market-special.md)；保留產品差異 |
| Gate永續目錄 | 10000ms | 單飛刷新成功/失敗後冷卻；有緩存可直接返回；[配置與instrument](configuration-and-instruments.md) |
| 單幣重複檢查 | 嚴格>6666ms | 按key記上次檢查時間 |
| 公共價格輔助 | 首次2222ms；訪問時緩存age>300000ms | 返回舊價並異步刷新，不是每5min定時刷新；[共享服務](shared-services.md) |
| 私有賬戶/訂單流 | 每產品獨立 | listen key續期、錢包/risk/debt刷新、確認等待見[賬戶與私有流](accounts-and-private-streams.md)，不與公共ping合併 |
| Binance/Aster私有key | 1620000ms | 續期，不是訂單確認超時 |
| 常見賬戶risk刷新 | 26666ms | 更新風險/清算信息，不產生正常交易 |

## 持倉、收益、提醒

| 所有者 | 參數 | 用途 |
|---|---|---|
| DB平均價計算 | 500ms，leading=false/trailing=true | 按卡throttle；[持久化與收益](persistence-and-accounting.md) |
| 平倉收益調度 | 普通2500ms；DEX買腿18000ms | 只在特定歸零/方向條件下安排 |
| 收益落賬保護 | 開倉後2500ms；DEX30000ms | force仍受此保護；18s調度不保證30s保護已過 |
| 資金費快照 | 本地每小時`:00:00.011` | 兩腿持倉快照，然後等待45111ms；[歷史資金費](funding-history.md) |
| 崩潰快照恢復 | 文件年齡<60000ms | 首次啓動只恢復新鮮快照 |
| 資金費查詢重試 | 4444ms、5555ms；部分venue再3333ms | 首次距target<50000ms或Lighter才啓用重試；無條件一律重試是錯誤實現 |
| 歷史數據匹配 | 普通嚴格±600000ms；Lighter funding嚴格600000ms、mark嚴格120000ms | 挑選/時間轉換因venue不同，見歷史資金費章 |
| LIQ/MMR記錄/告警 | 8000ms | 每key記錄節流與全局提醒間隔分別維護 |
| 價格/卡片收益日誌 | 9555ms | 僅日誌展示節流 |
| VIP持倉計算/警告 | 8000ms / 120000ms | 成本金額與門檻檢查，見共享服務 |
| 通知文件掃描/聚合 | 888ms / 954ms | 聚合後發送，隊列先清，未見持久outbox |
| 運維日誌保留 | 3天 | core/server輪轉大小不同；不是交易數據庫保留期 |

## 管理面和服務端緩存

| 所有者 | 參數 | 用途 |
|---|---|---|
| UDS core連接 / 重連 / heartbeat | 5000 / 5000 / 3000ms | 連接成功禁用socket timeout；[進程與IPC](runtime.md) |
| UDS server request | 默認5000ms | requestId相關響應，斷線reject，不自動重發；[服務端](server-and-ui.md) |
| UDS重連配置不符 | 8888ms | core延遲退出 |
| WS日誌 | 15000ms JSON heartbeat；80000ms協議ping | 下週期未pong終止；兩者獨立 |
| 日誌tail | 3000ms + fs.watch | 按offset讀新增行，輪轉/截斷重置 |
| PM2 Windows重連 | 1800ms | 連接隊列/引用計數，不是交易調度 |
| server HTTP | 默認15000ms；core10000ms | 共用agent的連接池有不同容量 |
| 費率路由緩存 / 映射讀取 | 15550ms / >33000ms | 外層緩存，適用於單項及批量；[請求隊列](server-market-data.md) |
| 費率隊列 | 每組8併發、200等待、調用起9000ms截止 | 超時不取消已開始HTTP；同key共用在途Promise |
| 管理行情聚合 | 6666ms，失敗也緩存 | 請求觸發；全市場helper常見30000ms+in-flight，MEXC配置60000ms，OKX51001負緩存120000ms；[管理行情](server-market-data.md) |
| Gate持倉量 | 首次123ms；訪問時age>180000ms刷新 | 返回舊數據，單飛；coins-map讀取間隔>33000ms |
| 特殊產品管理行情 | 每產品獨立 | [CrossEx/Kraken/Deribit/HL/Lighter/Ondo](server-market-special.md) |
| 會話 | 空閒5天、絕對90天；JWT默認72h | 會話有效與JWT有效分別校驗；[認證與UI](server-api-and-ui.md) |
| 會話保存 / WS票據 | 200ms debounce / 30000ms | 票據消費一次，上限8 |
| 設備證明 / SDK | 設備120000ms；SDK時間偏差30000ms | nonce TTL/大小獨立；不能互換 |
| 改口令/2FA | 2222ms | 清會話後安排進程退出 |
| 管理頁倉位緩存 | 3000ms | 每ex成功結果；複用在途Promise，響應包裝分支不同；[倉位查詢](server-position-query.md) |
| 借幣worker / 同任務發起間隔 | 200ms掃描；五家默認5000ms | 每key防重入；Binance正常返回後額外等待18000ms；[借幣](server-borrowing.md) |
| 新建交易卡片自動刪除 | 10000ms掃描；默認關閉，設置0–20min | 保護條件見[API](server-api-and-ui.md) |
| UI費率 / warning / 進程狀態 / dashboard | 12000 / 9300 / 10000 / 1800000ms | 僅頁面組件存活且滿足對應激活條件；[UI](server-api-and-ui.md) |
| UI日誌WS | 5000ms檢查；45000ms靜默；3000ms重連 | 服務端heartbeat另有周期 |

多模塊內 CRC/HMAC **校驗失敗分支**的111ms分配timer集中記錄在共享服務章；它不是正常後臺業務。Signal等待同爲111ms但屬於另一條真實業務路徑，不能因爲數值相同去重成一個timer。
