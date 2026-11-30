# Round 1 [STATUS: CONTINUE]

## Researcher Task Assignment
- **Verification goal**: 建立跨行業廣度，並檢驗耐久收入是否依賴可審計的結算對象。
- **Target hypotheses**: H1、H2、H3、H4
- **Verification method**: web_search，以官方定價、文檔、幫助中心和 SEC 文件爲主。

## Executor Evidence Report

本輪取得 E001–E020 共 20 條證據。逐例標準化如下：

| 項目 | 免費入口 | 付費/結算對象 | 收入接收方關係 | 機制分類 | 持續性/限制 |
|---|---|---|---|---|---|
| Square POS | 免費 POS 軟件 | 支付交易 | 同一平臺直接收費 | 逐筆交易費 | 每筆持續 |
| Stripe | 無開戶/月費的支付工具 | 成功 charge | 同一平臺直接收費 | 逐筆交易費 | 每筆持續 |
| WooCommerce/WooPayments | 開源商城核心 | 支付與訂單 | 關聯支付產品直接收費 | 逐筆交易費 | 每筆持續 |
| Grafana | OSS 自託管 | Cloud 遙測/host-hour | 同一廠商雲服務 | 用量訂閱 | 隨雲用量 |
| Vercel | Hobby 免費層 | 部署資源用量 | 同一平臺 | 用量訂閱 | 免費層限非商業 |
| Moodle | OSS LMS | 託管/服務合同 | 官方雲與認證服務商 | 託管/轉售 | 合同持續 |
| Twilio | 30 天試用 | 消息/通話/API | 同一平臺 | 按量收費 | 不是長期免費 |
| Plaid | Sandbox + 限額 Trial | Item/API 請求 | 同一平臺 | 按賬戶/請求 | 正式費率多不公開 |
| Shippo | 限額免費層 | 運輸標籤 | 同一平臺/承運商關係 | 標籤費/轉售 | 每標籤 |
| Pirate Ship | 完全免費軟件 | USPS/UPS 標籤 | 第三方承運商合作收入 | 合作收入/可能價差 | 費率不公開 |
| Credit Karma | 免費信用工具 | 推薦產品獲批 | 第三方金融機構佣金 | 批准動作佣金 | 費率/期限不公開 |
| NerdWallet | 免費比較與計算器 | lead、放款、AUM | 第三方金融機構 | 動作費；部分 AUM 月分成 | 僅部分費率公開 |
| LendingTree Spring | 免費信用工具 | 請求傳給合作方 | 第三方 lender/lead buyer | lead fee | 可早於真正成交 |
| Policygenius | 免費保險比較 | 保單售出 | 保險公司佣金 | 保單佣金 | 續期規則不公開 |
| Skyscanner | 免費搜索/widget | 合資格預訂 | 分享第三方供應商佣金 | 預訂收入分成 | 歸因窗口有限 |
| KAYAK | 免費旅行搜索 | 轉介/預訂/廣告 | 第三方 OTA/供應商 | 轉介佣金/廣告 | 合同費率不公開 |
| Printful | 免費設計器 | 產品生產履約訂單 | 自營/批發履約 | 垂直整合毛利 | 每訂單 |
| Canva | 免費設計層 | 印刷訂單 | 自營/合作履約 | 垂直整合毛利 | 每訂單，毛利不公開 |
| Octopart | 免費元件搜索 | 廣告/API 數據 | 廣告主/數據客戶 | 廣告/數據收入 | 無最終元件訂單分成證據 |
| DigitalOcean Referral | 推薦入口 | 首次賬單達閾值 | 第三方雲商 bounty | 一次性獲客 | 固定 $25，非持續 |

完整證據、URL 與等級見 `evidence-log.md`。

## Researcher Hypothesis Update
- **Changes**: H1 拆分爲 H1a（廣義平臺自身變現）與 H1b（獨立工具取得第三方持續分成）。
- **Reasoning**: 本輪足以證明廣義家族跨行業存在，卻不能用 Square、Stripe、Vercel 等平臺自營收入替代用戶真正關心的“獨立工具/OSS 作者獲得第三方用量分成”。H4 獲得最強支持：強案例都能落到唯一支付、請求、標籤、批准、保單、預訂或訂單對象。H2/H5 也增強，因爲期限和真實費率經常被隱藏或誤寫爲 recurring。

## Scoreboard Snapshot

| Hypothesis | Status | Supporting Evidence | Weakening Evidence | Confidence (0-100) |
|------------|--------|--------------------|--------------------|---------------------|
| H1a：廣義“免費工具 + 下游事件變現”跨行業廣泛存在 | Leading | E001–E019 覆蓋支付、雲、教育、通信、物流、金融、保險、旅行、製造和創意工具 | 部分只是限額 free tier 或免費試用 | 85 |
| H1b：獨立工具作者從第三方獲得持續按使用分成也同樣廣泛 | Plausible | E012、E015 顯示第三方可以按 AUM 或已完成預訂結算 | 多數案例其實由工具所屬平臺直接收費，不能證明獨立作者分成 | 45 |
| H2：真正永久按 GB/API/交易量公開分成很少 | Leading | E007、E008、E019、E020 分別是短期試用、限額試用、廣告和一次性 bounty；大量費率保密 | E012 有按 AUM 月付的公開個案；支付處理本身可無限逐筆收費 | 75 |
| H3：轉售/垂直整合比第三方佣金更常見 | Leading | E001–E006、E009、E010、E017、E018 多由平臺直接控制支付、雲賬單、物流或履約 | 金融、保險和旅行存在真正第三方佣金 | 78 |
| H4：掌握可結算對象決定耐久性 | Leading | E001–E018 的強案例都落在支付、API Item、標籤、審批、保單、預訂或訂單對象 | E013 的 lead transmission 和 E019 的廣告可在最終成交前收費 | 88 |
| H5：高利潤直覺受倖存者偏差和信息不透明影響 | Plausible | 多數第三方費率和毛利不公開；多種“recurring”含義不同 | 上市公司和少數項目披露收入或費率 | 70 |

## Checker Judgment
- **Judgment**: CONTINUE
- **Reasoning**: 數量和行業廣度已達到，但獨立工具/OSS 作者的嚴格口徑證據不足，不能由平臺自營案例替代；逐例持續期限、終止條件和受款者仍需提取；機會篩選框架尚未完成。
- **Open concerns**: 區分真正免費與試用；區分平臺總收入與第三方作者分成；明確 affiliate 期限；補足終止/反例；避免公開材料的倖存者偏差。
