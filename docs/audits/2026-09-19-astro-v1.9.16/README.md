# Astro v1.9.16 逆向工程規格說明書

本規格固定 **v1.9.16** 發佈包，按實際程序流程還原 core、server 和管理 UI：啓動與配置、行情與賬戶數據、六類策略、下單與恢復、數據庫與收益、管理 API、後臺任務及其經驗時序。相同業務規則集中定義，交易所差異按產品列出；不重複展開編譯器樣板和庫內部實現。

用途是作爲重建 Astro 行爲的參考。**靜態還原不等於整套程序已通過運行驗收**：網絡競態、真實賬戶權限和外部簽名服務等邊界仍須在重建時驗證。本規格不是 arbitern 的生產執行合同，也不表示本項目已經全部對齊。本次只修改文檔及複覈工具，沒有啓動 Astro、部署或真實下單。

## 樣本與證據

| 項目 | 固定值 |
|---|---|
| 調查 / 擴展日期 | 2026-09-19 / 2026-09-21 |
| 用戶確認版本 | v1.9.16 |
| 官方發佈 | [astro-btc/Astro v1.9.16](https://github.com/astro-btc/Astro/releases/tag/v1.9.16) |
| 發佈包 | `astro-1.9.16.zip`，7,123,655字節 |
| SHA-256 | `2fb28299b644d0b9323507f8e421f2c9068da3dcc34d2f1b188db73a9cc267da` |
| 本地原件 | `SourceCode/astro/releases/v1.9.16/`；與v1.8.16並存 |
| 後端輸入 | core 156個（含bin）、server 78個，共234個 `.jsc`；4271個解碼函數 |
| 前端與協議資產 | 27個JS/CSS/HTML/proto/wasm/mjs/package輔助文件摘要；以dist/index.html的實際入口爲準 |
| 版本交叉覈驗 | core/server package版本、前端六類入口、本地化標籤、後端分發 |
| 離線檢查 | 新版17/17通過；複用工具對舊版11/11通過 |

壓縮包摘要與原調查的官方 release asset digest一致，ZIP CRC原檢查通過。當前全部234個模塊均取得 wrapper 並反彙編，261個模塊/輔助資產的本地摘要複驗通過。**函數數量是證據索引，不是逐函數完整審計的證明。** 原[樣本清單](sample-manifest.json)保留，擴展範圍見[程序與函數清單](program-inventory.json)，各章明確靜態事實和未驗證邊界。

SS最初加入版本見官方 [v1.9.4-beta1發佈說明](https://github.com/astro-btc/Astro/releases/tag/v1.9.4-beta1)。本報告最終樣本是用戶確認的v1.9.16；舊SDK的五類類型聲明不作爲新版能力清單。

## 按程序流程閱讀

| 流程 / 問題 | 規格章節 |
|---|---|
| 進程如何啓動、熱加卡片、重連、停止；core/server怎麼通信 | [運行時與IPC](runtime.md) |
| 配置校驗、幣對映射、產品目錄、step/max/minNotional/minQty | [配置與instrument](configuration-and-instruments.md)、[幣對實例](symbols-and-examples.md) |
| 行情端點、訂閱、快照/增量、時間、數量單位與重連 | [核心CEX行情](market-core-cex.md)、[其他CEX行情](market-other-cex.md)、[特殊產品行情](market-special.md) |
| 錢包、倉位、成交、借貸能力、ADL/清算怎樣進入內存 | [賬戶與私有流](accounts-and-private-streams.md) |
| 六類信號、每批數量、搶單/慢速、FR比例、SS | [模式與數量僞代碼](modes.md) |
| 調度、新鮮度、pending、查單、補單與停止語義 | [策略狀態機](state-machine.md) |
| 每個交易產品的訂單字段、簽名、單位與確認 | [核心CEX下單](venues-core-cex.md)、[其他CEX下單](venues-other-cex.md)、[DEX/股票/CFD下單](venues-dex-stock.md) |
| 表結構、遷移、緩存、平均價、利潤結算與重啓恢復 | [持久化與收益](persistence-and-accounting.md)、[10次遷移](database-migrations.sql)、[最終DDL](database-schema.sql) |
| 歷史資金費、借幣利息、整點快照、查詢窗口與重試 | [資金費與歷史數據](funding-history.md) |
| 輔助價格、風險展示、限頻、通知、VIP與完整性分支 | [共享服務](shared-services.md) |
| HTTP/TLS、PM2、WS日誌、日誌輪轉、升級 | [服務端生命週期](server-and-ui.md) |
| 路由、會話/CSRF/設備簽名、配置寫入、UI刷新 | [管理API與UI](server-api-and-ui.md) |
| 管理端資金費/市場列表及TTL | [普通產品](server-market-data.md)、[特殊產品](server-market-special.md) |
| 管理頁賬戶餘額、方向倉位、合約乘數與請求緩存 | [倉位查詢](server-position-query.md) |
| 獨立借幣任務、數量、利率、重試與停止 | [借幣管理](server-borrowing.md) |
| 查一個等待值、輪詢週期或緩存窗口 | [時序與經驗參數索引](timing-index.md) |
| 樣本身份、複覈命令、已驗證項和覆蓋邊界 | [證據與複覈](evidence.md)、[程序清單](program-inventory.json)、[離線結果](offline-results.txt) |

重建時應沿“輸入→內存狀態→觸發條件→輸出→失敗/恢復”逐段實現，再以原包靜態分支和離線檢查對照。遇到樣本可疑行爲（如 SOL 舊價刷新調用 ETH helper、某些序列判定、非事務收益清理），規格保留原行爲並標明含義；是否修正應成爲獨立決策，不能悄悄改成理想流程。

## 六種配對

| 類型 | A：`buyEx` | B：`sellEx` | 標的 | 正常開 / 平 |
|---|---|---|---|---|
| SF | Spot | Future | 共享`name` | 買A賣B / 賣A買B |
| FF | Future | Future | 共享`name`，可分別覆蓋市場symbol | 開多A開空B / 平多A平空B |
| FS | Future | Spot | 共享`name` | 買A賣B / 賣A買B |
| SS | Spot | Spot | 共享`name`，兩腿獨立保證金模式 | 買A賣B / 賣A買B |
| SR | Spot | Future | `raname/rbname` | 買A賣B / 賣A買B，分別定量 |
| FR | Future | Future | `raname/rbname` | 開多A開空B / 平多A平空B，分別定量 |

現貨賣出是否需要庫存、允許借幣或能夠成交，由對應產品和賬戶規則決定。正常開倉採用 A.ask/B.bid，平倉採用 A.bid/B.ask；普通四類比較對稱價差，SR/FR比較 A/B 原始比值，均爲嚴格不等式。

## 與v1.8.16相比，必須修正的認識

| 主題 | v1.9.16實際行爲與影響 |
|---|---|
| 類型數量 | 已有獨立SS後端、前端與雙現貨路由；不是SR別名 |
| FR自定義比例 | 有效範圍0.1–10，比例非1時啓用；開倉按現有成本金額補到比例計劃，特定取整後可只提交一腿；平倉按現有兩腿持倉同比減 |
| 最小交易量 | 新版共享 `applyInstrumentMinQty` 把instrument最小數量納入數量刷新，不能只復刻舊minNotional循環 |
| 滿倉禁開 | 有效執行讀取已擴展至SF、FF、FS及SS的相關checker；仍不等於一輪結束自動停用 |
| 確認保護 | 五個舊類型新增pending確認截止判斷；已定位Bitget CFD寫入45秒截止，SS未調用該helper |
| 路由與特殊產品 | 包含Bitget CFD獨立下單/確認流程、`rh-lighter`部署隔離、`gc-lighter` Future路由；Bitget-r按保證金模式設置category |
| HL下單 | 當前包裝器明確傳IOC及0.1滑價；HL/Lighter/Ondo的reverse-close選項可清除交易所reduce-only，不能只看策略close標誌 |

以上不是完整release changelog，而是本次交易行爲調查中核實的差異或必須單獨記錄的當前分支。各項公式、適用條件和偏移位於對應章節；未把哈希變化本身當作行爲變化。

## 產品路由覆蓋

下表只表示靜態可到達的產品下單分支，不能證明任意幣種、賬戶、借幣權限和交易時段可用。

| 路由標識 | Spot | Future | 對應策略腿 |
|---|---|---|---|
| `binance/okx/bybit/bitget/aster/gate/htx/mexc/kucoin/bp/hl` | 有 | 有 | 按各類型S/F腿組合 |
| `lighter/rh-lighter` | 有 | 有 | 使用各部署對應狀態與配置 |
| `gc-binance/gc-okx/gc-gate/gc-bybit/gc-deribit` | 有 | 有 | Gate CrossEx產品約束仍需滿足 |
| `gc-kraken/gc-hl/gc-lighter` | 無 | 有 | SF/SR的B、FS的A、FF/FR的A/B |
| `ondoperps/gatecfd/bitgetcfd` | 無 | 有 | 同上；CFD各有專門協議 |
| `binances/bitgetr/jup/okxdex/uniswapv3/pancakeswapv3` | 有 | 無 | SF/SR的A、FS的B、SS的A/B |

例如 SS=Binance Spot買入+OKX Spot賣出；FR=OKX BTC Future買入+Bybit ETH Future賣出。每個組合複用模式、幣對與venue規則，不爲全部笛卡爾組合重複一套僞代碼。Lighter具體部署是否有對應現貨目錄仍需運行時驗證。

## 參考行爲與本倉庫合同的邊界

本版仍能觀察到 AB 順序下單、SF/SS交易前單腿再平衡、FR自定義比例單腿、venue內重新生成訂單身份、pending清理以及下單前日誌/數據庫登記。它們都必須作爲**Astro的真實差異**保留，不能爲了貼合本倉庫而在僞代碼中抹掉。

本倉庫已確認的雙腿批准、Tick熱路徑、150ms獨立補倉、未知原單身份保留與非阻塞日誌規則，以[策略合同](../../strategy-consumption.md)及[交易Trace合同](../../trading-trace-logs.md)爲準。本報告沒有授權變更這些規則，也沒有重新做arbitern逐項差距審計。

真實市場清單、私有賬戶權限、跨流成交/倉位競態、網絡異常全集和鏈上最終性未驗證。17項離線檢查只覆蓋共享純模塊，不構成六類策略和全部交易所的端到端交易驗收。

歷史範圍另見[v1.8.16分模式報告](../2026-09-19-astro-pseudocode/README.md)與[v1.8.16狀態機](../2026-09-19-astro-open-close-state-machine.md)；歷史報告保留，不覆蓋爲新版結論。
