# 樣本證據與離線複覈

返回[總入口](README.md)。報告使用匹配發布字節碼的 **Node v23.11.1 / V8 12.9.202.28-node.14**。本目錄不提交發布二進制和大量可再生成的反彙編；原件保存在被忽略的 `SourceCode/astro/releases/v1.9.16/`，摘要固定在[sample-manifest.json](sample-manifest.json)。

## 1. 證據層級

| 證據 | 已做什麼 | 不證明什麼 |
|---|---|---|
| 發佈樣本身份 | ZIP SHA-256對照官方asset digest，CRC通過，core/server版本1.9.16 | 後端源碼可得、每個交易所當前接口可用 |
| 後端靜態讀取 | core 156個（含bin）+ server 78個，共234個 `.jsc` 接受cachedData並取得wrapper；展開4271個函數及必要常量 | 每個函數均已完成業務審計或運行驗證 |
| 策略人工還原 | 六類計算、數量、信號、狀態、主要checker與其共享調用 | 已運行六種完整策略 |
| venue靜態讀取 | 本報告列出的下單模塊、映射、轉換、確認及若干DEX helper | 賬戶權限、借貸額度、網絡響應或成交最終性 |
| 前端交叉覈對 | dist/index.html實際入口、類型/卡片、API攔截器、設備簽名與組件timer | 打包殘留資產都是當前入口、所有UI配置有效 |
| 原模塊離線調用 | 8個白名單模塊，17項可重複檢查 | 所有交易所訂單端到端成功 |

靜態讀取時只執行 cachedData 的外層表達式以取得CommonJS wrapper，**不調用策略、下單或應用模塊的wrapper**。讀取工具僅在內存調整V8緩存兼容字段，原始 `.jsc` 不改寫；原件哈希用於標識樣本。離線檢查單獨允許執行8個白名單模塊，替換配置、文件、時間、定時器和外部依賴，沒有真實網絡下單能力。

## 2. 重現單模塊反彙編

在倉庫根目錄，準備匹配版本Node，並設 `ASTRO_NODE` 指向該二進制。複用既有[dump.py](../2026-09-17-astro-comparison/dump.py)、[load.cjs](../2026-09-17-astro-comparison/load.cjs)、[readable.py](../2026-09-17-astro-comparison/readable.py)：

```bash
export ASTRO_NODE=/absolute/path/to/node-v23.11.1-linux-x64/bin/node
python3 docs/audits/2026-09-17-astro-comparison/dump.py \
  SourceCode/astro/releases/v1.9.16/extracted/astro-core/src/strategy-SS.jsc \
  > /tmp/astro-1.9.16-SS.txt
python3 docs/audits/2026-09-17-astro-comparison/readable.py \
  /tmp/astro-1.9.16-SS.txt
```

原始輸出應有 `rejected false`，可讀輸出爲 `/tmp/astro-1.9.16-SS.readable.txt`。報告 `calculateSS @9379` 指該函數內部指令偏移，不是輸出文本行號；匿名函數還需按其創建位置和捕獲作用域區分。

交易專項先對複用工具做了兩個必要修正：`readable.py` 不再把 `BOILERPLATE` 後的對象字段索引混入函數常量池；`dump.py` 遞歸展開對象、數組及FixedArray，避免漏掉嵌套訂單字段。前者影響常量標註的正確性，後者用於確認SS再平衡venue白名單和HL嵌套IOC對象。最終重新生成SS反彙編，去掉進程地址後與調查使用的可讀指令一致，並再次確認四個白名單元素。不能只看動態屬性賦值就認定固定字面量字段不存在。

2026-09-21 擴展時又修正 `dump.py`：同一 `expand_objects` 同時作用於模塊根常量和函數常量；遞歸發現字面量中的函數；V8簡略輸出可能截斷長字符串或損壞雙字節字符，因此顯式 DebugPrint 長字符串/Unicode字符串。由此完整恢復原先不可見的10段數據庫遷移SQL，包括第10版的 `profit.startTs`。這項修正通過“原始dump解碼SQL→內存SQLite→與文檔最終DDL逐列/索引對比”驗證；不是僅檢查字符串出現。SS去地址後的可讀指令再次與舊dump一致。

V8比較指令按**寄存器左操作數、累加器右操作數**解釋。用同版本Node編譯 `function compareProbe(a,b){return a>=b}`，可觀察 `Ldar a1; TestGreaterThanOrEqual a0`，並斷言 `compareProbe(7,3)===true`、`compareProbe(3,7)===false`。本輪據此複覈並修正行情序列比較；不能把 `TestGreaterThanOrEqual rX` 反讀爲累加器≥rX。

批量讀取遍歷 core/server 的全部 `*.jsc`（含bin/upgrade），不是另一套解碼器。原始dump中的運行地址隨進程變化；比較時可以去掉地址，但不能忽略捕獲變量綁定和對象常量後就宣稱函數語義完全相同。

## 3. 離線檢查命令與結果

複用[astro-offline.cjs](../2026-09-17-astro-comparison/astro-offline.cjs)，新增受限版本參數；不提供參數仍檢查v1.8.16。

```bash
"$ASTRO_NODE" docs/audits/2026-09-17-astro-comparison/astro-offline.cjs v1.9.16
"$ASTRO_NODE" docs/audits/2026-09-17-astro-comparison/astro-offline.cjs v1.8.16
```

新版結果：[17 PASS / 0 FAIL](offline-results.txt)；舊版兼容復跑：11 PASS / 0 FAIL。新版模擬環境登記2個定時器、待消費immediate爲0、文件寫入爲0；定時器登記不代表啓動真實後臺交易。

| 檢查組 | 項數 | 直接驗證的行爲 |
|---|---:|---|
| `strategy-queue` | 3 | 同key保留最新、不同key獨立、單批最多32個key |
| `areBooksFresh` | 3 | 950ms邊界包含、嚴格拒絕超前2000ms以上、模式倍率 |
| `properCount` | 3 | SF普通塊、雙腿分別定量、SS加入普通塊 |
| `pending-orders` | 2 | 同pair/type/coin跨venue替換、舊reqId刪除不影響替代項 |
| `terminal-order-utils` | 1 | 有限且非正成交量的保留判定 |
| `position-value-ratio` | 4 | 比例範圍及scale、受容量限制的補入、單腿必須改善誤差、同比平倉最小塊與雙尾判定 |
| `confirmation-state` | 1 | 僅有限且尚未到期的deadline阻塞 |

其中有些檢查組含多個assert；17表示腳本報告的case數量，不是全部輸入組合數。未爲文檔變更運行Rust全量測試，未運行生產程序或聯網煙測；工作區其他任務已存在的實現修改不屬於本報告驗證範圍。

## 4. 關鍵定位索引

| 模塊 | 複覈入口 |
|---|---|
| `strategy` | `startStrategy @57–80`；`calculate @27–49`啓動等待、`@459–523` SS分發 |
| `strategy-SF/FF/FS/SS/SR/FR` | 各`calculate*`及`openTrade/closeTrade`或對應命名函數；具體分支見[modes](modes.md)和[state-machine](state-machine.md) |
| `strategy-utils` | `properCount @0–354`；`areBooksFresh @0–1276`；`tradeSpot/tradeFuture`路由 |
| `utils/index` | `applyInstrumentMinQty @0–175` |
| `utils/position-value-ratio` | `planOpenValues @0–170`、`singleOpenOrderImprovesRatio @0–139`、`ensureProportionalCloseMinRate @0–109` |
| `utils/market-symbols` | `isLegSpot @0–54`、`getLegCoin @0–76`、`getLegMarketSymbol @0–172` |
| `trade/confirmation-state` | `hasPendingTradeConfirmation`的有限數與嚴格截止比較 |
| `trade/bitget-cfd-trade` | `markPending`、`bitgetCfdFutureTrade`、`executeTrade`、`submitOrder`、`settleBitgetCfdOrder` |
| `trade/_order-check` | `startOrderCheck @17–36`；匿名消費函數`@92–175`選擇查單延時 |
| `trade/hl-trade`、`trade/_hl-helper` | `hlTrade @1493–1615` payload及嵌套常量；`orderToWire`與IOC價格計算 |
| `utils/gate-crossex` | 8個alias配置、產品准入、symbol構造與行情路由 |

## 5. 前端字節位置與實際入口

以下保留原交易專項使用的文件UTF-8**字節**偏移，不是JS字符索引或行號。當前 `dist/index.html` 加載 **index-8Yi8AkNZ.js**，該入口在UTF-8字節541230附近通過 `m.lazy(()=>Ic(()=>import("./index-7UXlNyu3.js").then(e=>e.s)...))` 實際懶加載交易頁面。因此下面的交易頁面bundle屬於活動依賴圖，不是僅憑包內存在認定使用。實際入口的API、設備簽名、六類型與timer交叉覈驗見[管理API與UI](server-api-and-ui.md)。兩個bundle及入口HTML均在擴展清單中固定摘要。

| 文件 | 位置與內容 |
|---|---|
| `astro-admin/dist/assets/index-7UXlNyu3.js` | `494641`：六類`Td`數組；`627922`：`Td.map`渲染 |
| 同上 | `507019`：`xT`包含SS雙Spot映射；`557136`附近：導入SS獨立保證金字段 |
| `astro-admin/dist/assets/zh-TW-CMf_Sbg-.js` | `7132`：六類中文`typeLabel` |

新版類型覈對的初始證據還保留在[六類型專項](../2026-09-19-astro-v1.9.16-types.md)，本報告進一步覆蓋了行爲。版本與字節位置固定後，後續新包應另建樣本和報告，不在本目錄悄悄替換依據。

## 6. 全程序規格的可重複檢查

[program-inventory.json](program-inventory.json)固定234個後端模塊與27個輔助資產的相對路徑、大小、SHA-256、每模塊解碼函數數與命名函數入口。命名函數列表不含匿名函數的全部語義；臨時dump路徑只用於本次工作，重建時按第2節從固定樣本再生成即可。配置文件、`.env`、實際賬號、密鑰與簽名串不入清單或規格。

運行[verify-spec.py](verify-spec.py)：

```bash
python3 docs/audits/2026-09-19-astro-v1.9.16/verify-spec.py
python3 docs/audits/2026-09-19-astro-v1.9.16/verify-spec.py --dumps /tmp/astro-spec-full
```

`--dumps` 目錄中文件名以樣本相對路徑去掉`.jsc`、`/`替換爲`__`，再加`.txt`；例如 `astro-core__src__database__migrations.txt`。檢查覆蓋：本目錄Markdown本地鏈接、10次遷移與最終DDL一致、4表/3顯式索引/已刪除grid列、樣本模塊集合和261個摘要、234個dump接受狀態與函數數、10段原始SQL解碼結果。未提供本地樣本時摘要明確顯示SKIP，不能報爲樣本通過。

2026-09-21重複運行原17項離線檢查全部通過，未新增交易執行或網絡調用。以上驗收仍不能證明全部私有流競態、簽名服務、鏈上最終性和前端瀏覽器交互；這些是規格中的運行驗證邊界，不用文檔鏈接/計數通過代替。

本次最終 `verify-spec.py --dumps /tmp/astro-spec-full`：261個文件摘要、234個模塊及10段遷移字面量、129個本地文檔鏈接、4表/3顯式索引均通過，0失敗；新增文檔空白檢查與兩個Python工具語法檢查通過。該檢查驗證材料一致性，不驗證所有文字解釋或端到端交易行爲。
