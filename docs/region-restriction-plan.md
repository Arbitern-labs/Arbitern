# 改造方案：識別交易所的地區／合規拒絕（暫緩）

狀態：方案稿（2026-12-07），**暫不實施**，未改代碼。錯誤碼均於 2026-12-07 逐條核對官方文檔原文。

## 1. 背景與問題

八個 Venue 都沒有「當前位置能否交易」的專用查詢接口。限制分兩種：看請求出口 IP，或看賬戶 KYC 居住地。多數交易所只在拒絕時返回特定錯誤碼。

目前 Adapter 沒有識別任何地區／合規拒絕。例如 OKX 下單只把 51008 映射爲 `InsufficientFunds`、51000 映射爲 `InvalidOrder`，其餘一律 `Rejected`（`crates/adapters/okx/src/execution/shared/order.rs`）。`Rejected` 不屬於 `request_not_accepted()`，按[執行合同](./strategy-consumption.md#pending-與重調)保留 pending：4.8 秒後按原 ID 查詢，超過 8 秒換新 ID 重調，最多 2 次，次數用完進入 stopTrade。結果是交易所已明確拒絕，系統仍繞一圈才停，界面也看不出是地區受限。

## 2. 官方錯誤碼核對結果

### OKX（官方 v5 文檔錯誤碼表，HTTP 200 + 業務碼）

| 碼 | 官方原文（節選） | 範圍 |
|---|---|---|
| 51024 | "trading is currently unavailable in your verified country or region"（多個變體，含 "This product isn't available in your country or region due to local laws and regulations"） | 交易 |
| 51155 | "Trading of this pair or contract is restricted due to local compliance requirements." | 按交易對／合約 |
| 50051 | "Due to compliance restrictions in your country or region, you cannot use this feature." | 功能 |
| 50052 | "Due to local laws and regulations, you cannot trade with your chosen crypto." | 幣種 |
| 50059 | "you'll need to complete additional steps as required by your local regulators" | 監管步驟 |
| 50060 | "please complete the identity verification process to continue using our services" | KYC |
| 51734 | "User KYC Country is not supported" | KYC 國家 |
| 51773 | "Feature not available in your region" | 功能 |
| 59113、59114 | 當地法規不允許槓桿交易 | 槓桿 |
| 50119 | "API key doesn't exist"；官方 FAQ：通常因賬戶站點與請求域名不符，EEA 用 `eea.okx.com`，美國用 `us.okx.com` | 域名 |

注意：51024 有一個變體是「賬戶可能有合規風險」，另一個是「賬戶受限，已發郵件」，同碼不全是地區原因，展示時必須保留原文。

### Bybit（V5 錯誤碼表，Spot／Margin／Futures 共用）

| 碼 | 官方原文 |
|---|---|
| HTTP 403 | 可能原因之一 "You are using U.S IP"（同碼也表示限頻或空 GET body） |
| 10009 | "Service Restricted: Access is currently unavailable for your region"（中文：您的 IP 屬於限制地區） |
| 10024 | "Compliance rules triggered"（合規牆攔截） |
| 110132 | "Product not available in your region" |
| 170209 | 現貨：該交易對僅對特定地區開放 |

主動查詢：`GET /v5/user/query-api` 返回 `kycRegion`（如 "MYS"）與 `kycLevel`，文檔標註 "Personal account"；子賬戶 Key 是否返回未說明。

### Binance

- U 本位合約：`-4402 COMPLIANCE_BLACK_SYMBOL_RESTRICTION`（"this feature is currently not available in your region"）、`-4403`（地區槓桿上限 10x）、`-4206`（所在國家槓桿上限）。
- 現貨、Portfolio Margin 錯誤碼表無地區條目。官方 HTTP 403 只說明 WAF。
- HTTP 451 "Service unavailable from a restricted location" **官方文檔未列出**，僅爲社區大量實測報告。

### Bitget

- 40092："unavailable due to applicable regulatory requirements or account eligibility conditions"。監管與賬戶資格共用，不能單憑此碼斷定是地區。

### 官方未列出地區錯誤碼

- Gate（標準 API 與 CrossEx）：無地區／合規標籤；`IP_FORBIDDEN` 是 Key 白名單。
- Hyperliquid：錯誤響應文檔無；條款頁爲前端渲染，未能讀取。
- Aster：現貨與合約錯誤碼表均無；服務地區頁返回 403 未讀到。
- Kraken：現貨僅 `EOrder:Cannot open position` 說明中提到部分國家居民不能開倉、`EOrder:Reduce only:Non-ECP` 針對美國零售；`EGeneral:Permission denied` 是 Key 權限。合約錯誤頁 404。

## 3. 設計

### 3.1 Ports

- `OrderExecutionError` 新增 `Restricted { code, message }`：交易所以官方文檔明確的地區、合規或 KYC 原因拒絕本次請求。
- `request_not_accepted()` 加入 `Restricted`：**只有下單響應**據此記零成交拒絕並結束本次 Intent；查詢／撤單收到同類錯誤不能結清歷史原單（與 `InsufficientFunds` 同一規則）。
- `AccountDataError` 新增對應變體，賬戶讀取（驗證、快照、私有流）遇到時直接報告，不當作傳輸錯誤重試。

### 3.2 Adapter 映射（只映射第 2 節官方明確的碼）

| Venue | 映射爲 `Restricted` | 位置 |
|---|---|---|
| OKX | 51024、51155、50051、50052、50059、50060、51734、51773、59113、59114 | `okx/src/execution/shared/order.rs` 的 `order_error`，及共享 REST 賬戶讀取 |
| Bybit | 10009、10024、110132、170209 | `bybit/src/shared/private.rs` 的 `classify_rejection` 新增 `RejectionClass::Restricted`，賬戶與訂單共用 |
| Binance U 本位 | -4402 | `binance/src/shared/private.rs` 共享錯誤分類 |

- HTTP 狀態沿用現有規則：只在 200–499 且非 408／429 時分類。
- OKX 50119 不改類別（仍是認證失敗），只在報錯文案追加「檢查是否使用對應地區域名」。
- Bitget 40092 本次不映射（含義混合），保持現狀；可在報錯文案提示「可能是監管或賬戶資格限制」。
- Binance HTTP 451 與 Bybit 403 "U.S IP"：官方未寫明（451）或同碼多義（403），**不改變訂單結果語義**。只在響應體確認後，於報錯文案標註「疑似出口 IP 所在地受限」。實施前需先抓一次真實響應確認格式。

### 3.3 Engine 行爲

- 下單收到 `Restricted`：記零成交拒絕、結束本次 Intent；AB 前腿被拒時不寫後腿記憶（沿用現有「前腿明確拒絕」規則）。
- 卡片保留交易所、品種、原生碼和原文並暫停自動交易（沿用 prepare/place 具體錯誤的現有路徑），診斷碼 `venue-restricted`。不像資金不足那樣自動停用，因爲換 IP 或 KYC 後才可能恢復，需要人工確認。
- **減倉不受影響**：人工清倉、止損、風險強減照常嘗試。OKX 51024 的變體明確要求用戶「Close all open positions」，說明平倉通常仍被允許；若平倉也被拒，原文直接顯示。
- 對腿：同批開倉時一腿 prepare 被拒，現有屏障已阻止另一開倉腿；place 階段一腿 `Restricted`、另一腿已受理時，按現有單腿提示處理，不自動補單。

### 3.4 控制面與界面

- 卡片和交易所頁顯示「地區／合規受限」，附交易所原文；不翻譯或改寫原文。
- Bybit 賬戶驗證結果顯示 `kycRegion`、`kycLevel`（只讀；已有 `/v5/user/query-api` 調用，見 `bybit/src/diagnostics/account.rs`）。
- 通知插件：新增判定事件 `VenueRestricted`（卡片、腿、Venue、碼），由 Core 判定、插件投遞。

## 4. 分階段

| 階段 | 內容 | 驗收 |
|---|---|---|
| P1 Ports + Adapter | 新錯誤類型；OKX、Bybit、Binance 映射；賬戶讀取同步 | 每個碼的離線分類測試；查詢／撤單收到同碼不結清原單的測試 |
| P2 Engine | 零成交結束 Intent、卡片暫停、減倉不受阻、AB 記憶 | 下單被拒不產生 pending、不重調；人工清倉在受限狀態下仍提交 |
| P3 界面 + 事件 | 卡片／交易所頁展示、Bybit kycRegion、事件與通知 | UI 測試；事件回放 |
| P4（可選） | 抓取 Binance 451、Bybit 403 真實響應後補文案 | 以實測響應爲依據 |

每階段單獨 PR 合入 dev，版本號按當前文件值遞增。實網行爲仍需在部署機器上用真實賬戶驗證，離線測試不代表交易所實際返回。

## 5. 待決定問題

a. 受限後卡片「暫停自動交易」（推薦）還是「直接停用」？
b. 是否在賬戶驗證時主動探測（例如對 OKX／Bybit 調一個只讀接口看是否返回受限碼）？推薦只用已有調用，不新增探測請求。
c. Bitget 40092 是否也映射爲 `Restricted`？推薦不映射，只改文案。
d. Gate、Hyperliquid、Aster、Kraken 是否等實際遇到再補？推薦等實測。
