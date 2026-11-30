# Round 2 [STATUS: CONTINUE]

## Researcher Task Assignment

- **Verification goal**: 只驗證嚴格口徑——獨立免費工具/OSS 與付費服務商相互獨立，作者是否能從後續用量、訂閱、交易或查詢持續取得第三方支付；同時收集一次性、限期、已關閉和“只是集成”的反例。
- **Target hypotheses**: H1b、H2、H4、H5
- **Verification method**: 官方夥伴條款、技術文檔、SEC/司法文件；逐例提取付款方、結算對象、費率、期限、歸因、賬戶歸屬與當前狀態。

## Executor Evidence Report

### 嚴格正例矩陣

| 工具/項目 | 付款方與結算對象 | 公開經濟條款 | 歸因與賬戶 | 嚴格分類 |
|---|---|---|---|---|
| Railway OSS/Technology Partners（Prisma、Redis、Bun、Drizzle、PostHog、Cal.com、Wasp、ParadeDB、FalkorDB、Mathesar 等） | Railway；模板服務的按比例資源成本 | 15%；支持 bonus 後最高 25%，隨模板運行用量結算 | template/technology mapping；用戶直接付 Railway | 真正 vendor-paid usage share |
| Docmost / PanelAlpha | 託管計劃或 panel license 歸因到運行安裝 | 10% lifetime，月付 | install/catalog identity；可遷到自有服務器 | vendor-paid lifetime share |
| Open Source Cloud Builders | 每個託管 service instance 扣成本後的平臺收入 | recurring，比例未公開 | 項目認領 + 實例賬本；可自行託管 | vendor-paid instance share |
| Apify OSS Fair Share / Actor | 新 Apify 客戶；可選 Actor event/run/usage | affiliate 20% recurring（營銷頁另列 20–30%、每客戶上限 $2,500）；直接收費另算 | link/Actor page；用戶付 Apify | affiliate 與作者定價並存 |
| Mellowtel 集成 App/擴展 | AI/data 客戶購買的 public-web request | 開發者 55%，Mellowtel 45% | SDK key + 用戶明確 opt-in | vendor-paid resource/request share |
| Firecrawl OSS maintainer | 被推薦用戶訂閱賬單 | 前 12 個月 25%，之後訂閱存續期 15% | Dub referral link；用戶擁有賬戶 | 持續訂閱 affiliate |
| ScrapingBee OSS 數據工具 | 被推薦用戶訂閱賬單 | 25%，客戶停用才停；單客戶最高 $62.25/月 | link/cookie；用戶擁有賬戶 | 持續但封頂 affiliate |
| Kinsta OSS/CMS/部署指南 | 被推薦託管訂閱 | 10% customer-lifetime + $50–$500 首獎 | link、repo、transfer ID、60-day cookie | lifetime affiliate |
| Stripe Connect 平臺 | connected accounts 的在線卡支付 | revenue-share 費率私有；另可自設每筆 markup | Connect 賬本；資格約需 $1M volume run rate | 合格平臺 vendor-paid share |
| Firefox / Opera | 搜索引擎、電商與 AI query 合作方；合格查詢/動作 | 費率私有；Opera 2025 query revenue $216.832M | 瀏覽器默認入口/query code | 大規模 vendor-paid query share |
| Skyscanner 工具/widget | 供應商佣金中的一部分；最終合格 booking | 比例私有，30-day referral data | Impact partner ID / widget / link | booking affiliate |

### 反例與“長得像但不是”

| 項目 | 官方事實 | 正確分類 |
|---|---|---|
| Railway generic affiliate | 只分享前 12 個月 invoice 的 15% | 限期獲客，不是永久用量 |
| Railway 2025 $1M boost | 50% 只持續到 $1M 池耗盡 | 臨時促銷 |
| UpCloud | 試用、首付和半年用量閾值共固定最高 $160 | 里程碑 bounty |
| Bunny | 新付費客戶固定 $20 | 一次性獲客 |
| DigitalOcean | 用戶累計賬單到 $25 後固定 $25 | 一次性獲客 |
| Hetzner | 歷史 referral 只給 credits；現已終止 | 已關閉非現金計劃 |
| Backblaze B2 | 明確不付 commission，夥伴可自定終端價格 | 轉售毛利 |
| Cloudflare R2 | 只有公開價格/企業夥伴路徑，無 OSS 按 GB 自助 tag | 無公開嚴格計劃 |
| Netlify OSS plan | 給項目免費託管/credits | 贊助成本，不是收入 |
| Cal.com + Stripe | BYOC Stripe，僅連接賬戶 | 集成，不等於 Stripe 分成 |
| Stripe application fee | 平臺從連接賬戶交易主動扣 fee | 作者通行費，不是 vendor rebate |
| Apify Actor monetization | 作者自己定價，取得收入扣平臺成本 | Marketplace 銷售 |
| 0x / LI.FI integrator fee | 作者把 fee 寫入 swap/bridge | 用戶支付通行費 |
| OpenRouter app attribution | header 只換排名和 analytics | 可測量但無 payout |
| Booking.com NA Awin | 2026-06-30 已關閉 | 區域終止 |

## Researcher Hypothesis Update

- **H1b** 從 Plausible 提升爲“Leading（集中型）”：嚴格模式確實跨雲部署、OSS 託管、API SaaS、支付、瀏覽器、旅行與資源共享存在，但公開、可自助的強計劃主要集中在少數平臺，不能說每個行業都普遍提供。
- **H2** 增強：大量所謂 recurring 實際是 12–24 個月、單次 bounty、credits、作者自加 fee 或轉售毛利。真正公開、持續按 GB/API/usage 支付的項目數量明顯更少。
- **H4** 增強：所有強例都能命名唯一結算對象和歸因鍵——template ID、service instance、subscription invoice、request、connected charge、query code、booking ID 或 wallet。
- **H5** 增強：公開網頁常出現“有費率無參與者”或“有參與者無費率”；計劃可封頂、改條款、限地區或關閉。公開 recurring 不能直接推出真實淨利潤。

## Scoreboard Snapshot

見 `scoreboard.md` Round 2 版本。

## Checker Judgment

- **Judgment**: CONTINUE
- **Reasoning**: 數量與行業廣度滿足，但 Railway 的多個項目屬於同一付款計劃，不能當成多個獨立機制；H1b 混入訂閱 affiliate、作者自加 fee 與轉售；統一可審計矩陣和機會篩選框架尚未落地。
- **Open concerns**: 應按付款計劃去重；分開 vendor-paid usage share 與 recurring affiliate；嚴格區分真正免費、試用、歷史/當前；不能把計劃條款存在推斷爲真實收入或高利潤；arbitern 尚未裝配真實自動執行，不能把一般交易量分成直接當成已可落地能力。
- **Round 3 focus**: 不再泛搜案例，只統一重分類、建立 hard gates/評分/拒絕條件、做量綱正確的經濟模型，並映射到免費上傳工具和 arbitern。
