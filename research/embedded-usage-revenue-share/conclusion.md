# 結論：免費工具如何截獲“經濟尾流”

**研究狀態：CONVERGED。廣義模式置信度高；嚴格 vendor-paid usage share 置信度中等。**

## 核心判斷

免費工具通過用戶後續產生的交易、資源消耗、搜索、部署、支付、履約或節省結果獲取收入，已經跨支付、雲基礎設施、金融、保險、旅行、物流、製造/設計、能源、瀏覽器/搜索、房地產和終端資源共享等行業重複出現。它不是單一的 affiliate 模式，更準確的名稱是：**免費工作流截獲其下游經濟事件的部分價值**。

典型鏈路是：

```text
免費工作流 → 用戶自然觸發下游事件 → 供應商形成可計費對象 → 歸因賬本自動分賬
```

真正決定模式是否耐久的不是行業，而是工具能否控制一個可審計的結算對象，例如 charge、deployment、invoice、card purchase、query、booking、shipping label、sample order 或 smart-meter event。

## 必須分開的機制

1. **第三方按用量/實例/請求分成**：Railway、Open Source Cloud、Mellowtel；嚴格匹配，但公開計劃很少。
2. **持續訂閱或預訂 affiliate**：Firecrawl、ScrapingBee、Kinsta、Apify、Skyscanner；可以持續，但不是原始 GB/API 用量分成。
3. **嵌入式支付和 interchange 分賬**：Stripe Connect、Unit、Ramp；潛在基數大，實際費率與准入通常通過合同確定。
4. **默認搜索/query royalties**：Opera、Vivaldi、Firefox；分發規模足夠大時可成爲公司級收入。
5. **供應方資助的專業工作流**：OpenSolar、Material Bank、TraceParts；工具免費，供應商爲觸達、集成、線索或訂單入口付費。
6. **轉售/批發毛利**：Gusto Embedded、Backblaze B2 reseller、Cloudflare PowerUP 部分路徑；作者持有客戶賬單並承擔支持責任，不是返傭。
7. **作者設置的交易通行費**：0x、LI.FI、Stripe application fee；由用戶支付，不是供應商獎勵作者。
8. **結果分成**：OhmConnect、Rocket Money、AirHelp；在節能、降費或索賠成功後按結果結算。
9. **垂直整合履約毛利**：EasyEDA/JLCPCB、Printful、Canva Print、Pirate Ship；免費軟件爲自營製造、物流或服務導流。
10. **終端資源共享 SDK**：Mellowtel、Bright SDK；最接近“使用即分錢”，也有最高的同意、安全、商店政策和品牌信任風險。
11. **假朋友**：DigitalOcean、Bunny 的一次性 bounty，Netlify 的限期分成，免費 credits，以及 Cloudflare R2 當前不存在的公開按 GB 返傭。

## 收益不能只看 headline rate

```text
淨收入 = 活躍用戶 × 觸發率 × 每用戶事件量 × 供應商每事件收入 × 作者份額
         − 支持、退款、欺詐、合規、結算和機會成本
```

“25% 分成”通常是供應商收入或訂閱賬單的 25%，不是用戶 GMV 的 25%。Railway 的公開例子是模板產生 $200 合格用量時，15% 爲 $30，含支持獎勵的 25% 爲 $50。ScrapingBee 的 $99/月客戶在 25% 下是 $24.75/月。Opera 2025 年 query revenue 達 $216.832M，說明模式可做大，但這是巨大默認分發規模的結果，不能代表普通工具的收入中位數。

## 機會篩選

先設硬門檻：當前書面計劃；供應商是真正付款方；下游事件由核心工作流自然產生；結算對象和歸因鍵唯一可審計；期限、封頂、退款、地區和提款規則可覈對；用戶價格與選擇權透明；可對賬、可退出、可遷移；淨收入足以覆蓋支持和合規成本。

通過硬門檻後，對工作流必然性、頻率、收入密度、歸因質量、持續性、供應商可替代性、實現/對賬成本、合規風險和用戶利益一致性逐項打分。Cookie-only、一次性 bounty、未知費率、隱藏 tag、作者暗加 fee、未經同意的帶寬/設備變現，以及把試用包裝成永久免費，應直接排除。

## 對當前兩個想法的結論

- **R2 上傳工具**：Cloudflare 沒有公開、自助、按 R2 GB 給 OSS 作者分成的計劃。保持 provider-neutral；若想驗證嚴格 usage share，只在拿到費率、實例賬本、期限、地區、遷移和價格中性承諾後，試談 Storj channel/technology pilot。PowerUP 或統一代收再採購 R2 屬於合作/轉售經濟，不是公開返傭。
- **arbitern**：當前只有 OKX 客戶端支持顯式、可選、經交易所批准的 `broker_tag`，且生產自動執行、完整風控、恢復和返傭對賬尚未裝配。先完成執行閉環，再籤官方 broker agreement，並讓用戶知情、可選擇；不能把一個可選字段當成現成收入能力。

## 最終限制

公開材料可以證明這些機制真實存在、跨行業重複出現，也能證明在大規模分發下收入可觀；但不能推出市場採用率、普通項目收入中位數或淨利潤。許多關鍵費率、實際參與項目、歸因留存和終止條款仍是私有信息。
