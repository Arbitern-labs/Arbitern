# Hypothesis Scoreboard

> Research: 免費工具的嵌入式用量分成
> Last updated: Round 3 Checker (CONVERGED)

| Hypothesis | Status | Supporting Evidence | Weakening Evidence | Confidence (0-100) |
|------------|--------|--------------------|--------------------|---------------------|
| H1a：廣義“免費工具 + 下游事件變現”跨行業廣泛存在 | Leading | E001–E019、E029–E047 已覆蓋支付、雲、能源、瀏覽器、房地產、金融、物流、旅行、製造和資源共享 | 部分案例只是限額 free tier、免費試用或供應方展示費 | 95 |
| H1b-u：獨立工具從第三方獲得 vendor-paid usage/instance/request share | Plausible | 按付款計劃去重後主要是 Railway、Open Source Cloud、Mellowtel；PanelAlpha 按安裝收入，Stripe Connect 有條件且費率私有 | Railway 的多個 OSS 夥伴只算一個計劃；嚴格當前 A 級獨立計劃不足以證明“同樣廣泛” | 70 |
| H1b-r：免費/OSS 工具獲得 vendor-paid recurring subscription/booking affiliate | Leading | Firecrawl、ScrapingBee、Kinsta、Apify、PanelAlpha、Skyscanner 均有當前計劃級證據 | 常依賴 cookie/link，可能封頂、限期或未公開實際參與者 | 86 |
| H2：真正永久按 GB/API/交易量公開分成很少 | Leading | E020、E027–E028、E042–E043 及 Round 2 的 UpCloud/Hetzner/OpenRouter 等反例顯示大量計劃只是 bounty、限期或無現金分成 | Railway、OSC、Mellowtel 等確有按用量/實例/請求持續分成 | 93 |
| H3：轉售/垂直整合比第三方佣金更常見 | Leading | E001–E006、E009–E010、E017–E018、E027–E028、E036、E041、E045–E046 多由平臺直接控制履約、價差、存款或支付 | Railway、Stripe Connect、瀏覽器搜索等是真正第三方分成 | 84 |
| H4：掌握可結算對象決定耐久性 | Leading | E021–E040、E044–E047 進一步覆蓋 template ID、部署賬單、請求、connected charge、卡交易、query 與智能電錶事件 | 點擊/lead 也能收費，但歸因更脆弱、議價權較低 | 97 |
| H5：高利潤直覺受倖存者偏差和信息不透明影響 | Leading | E026、E030、E038–E043 以及大量私有費率、封頂、地區/期限限制；Quartzy 與代理 SDK 提供失敗/風險證據 | Opera、Railway 等證明在足夠分發規模下確能成爲大收入 | 93 |

## Status Legend
- **Leading**: Best supported by current evidence
- **Plausible**: Possible but insufficient evidence
- **Weak**: More evidence against than for
- **Refuted**: Strong evidence against, effectively eliminated
- **→ merged into HX**: Combined with another hypothesis
- **→ split into HXa, HXb**: Decomposed into sub-hypotheses
