# 定長實時行情幀

`MarketFrame` 是 Adapter 解析交易所 JSON 後、實時內部管線唯一傳輸的行情結構。當前 schema version 爲 `1`，結構固定爲 192 字節並按 64 字節對齊。它的目標是讓有界 MPSC、Consumer 和 TickStore 不再重複解析 JSON，也不在每條實時行情中攜帶字符串或動態數組。

## 內存佈局

| 偏移 | 長度 | 字段 | 語義 |
|---:|---:|---|---|
| 0 | 8 | `pair_id` | `hash(venue, market_type, instrument)` 的穩定 `u64` |
| 8 | 8 | `source_sequence` | 交易所 sequence；是否存在由 flags 指示 |
| 16 | 8 | `time_ns` | 行情事件 Unix 納秒時間 |
| 24 | 8 | `timeliness_ns` | 本機接收時間減事件時間，單位納秒 |
| 32 | 2 | `schema_version` | 當前爲 `1` |
| 34 | 1 | `value_count` | 有效值數量，範圍 `1..=4` |
| 35 | 1 | `flags` | 當前 bit 0 表示 source sequence 存在 |
| 36 | 12 | `reserved` | 全零，留給兼容擴展 |
| 48 | 128 | `values[4]` | 四個固定 32B `TickValue` 槽 |
| 176 | 16 | `tail_reserved` | 全零，使 64B 對齊後的總長顯式固定爲 192B |

每個 `TickValue` 的佈局爲：16B `i128 mantissa`、1B `TickType`、1B scale、2B flags、12B 全零保留區。十進制值按 `mantissa × 10^-scale` 還原，不使用 `f64`，也不在熱路徑保留 `Decimal` 或數字字符串。

## 原子邊界

- 完整 BBO 使用一個幀攜帶 `BidPrice`、`BidSize`、`AskPrice`、`AskSize`。
- 單邊 OKX BBO 仍使用一個幀，但只攜帶存在一側的價格和數量。
- 同一 REST 響應中的相關值儘可能合併，例如 base/quote volume、mark/index/funding/settle 和 base/quote OI。
- MarketIngestor 通過 TickStore 對一幀只獲取一次寫鎖，幀內所有值使用同一個 `frame_version`；寫入完成後才向 MarketChangeHub 發佈該版本，策略讀取 `market_snapshot` 時不會看到同一幀更新到一半的狀態。

## 契約門禁

- `MarketFrame`、`TickValue` 的大小和 MarketFrame 對齊都有編譯期斷言；佈局變化會令構建失敗。
- Domain 單元測試另外檢查關鍵字段偏移、PairId 穩定性、定點數往返、重複 TickType 拒絕和 BBO 同幀。
- `TickType` 使用顯式 `u8` 判別值；新增或重排類型屬於二進制 schema 變更，必須更新 schema version、固定槽數量、測試、本文和架構圖。
- 市場配置加載時檢查不同 venue/market_type/instrument 是否生成相同 PairId；碰撞會在啓動任何網絡任務前報錯。

## 邊界與後續演進

當前幀是同一進程、同一編譯產物內的 Rust 內存契約。雖然保留字節已顯式清零，但不應通過 `unsafe` 把結構體原始內存直接當作持久化或跨機器協議：字節序、無效 enum、版本兼容和校驗仍需要正式定義。將來需要落盤、共享內存或跨進程時，應在 MarketFrame 之外增加顯式 encode/decode 層，並通過 schema version 做兼容處理。

低頻 `ReferenceData` 包含可變長度的 K 線和歷史費率快照，因此由 Adapter 內同級 REST Producer 通過 `MarketStoreWriter` 直接寫共享 MarketStore，不進入實時 MarketFrame MPSC。這項拆分避免爲了低頻歷史數組把每一條 BBO 都擴成更大的固定包。Store 上限和排序見 [共享 Store 數據契約](./store-contracts.md)，當前隊列語義與後續 SPSC 原位槽位方案見 [實時行情隊列演進計劃](./realtime-queue-plan.md)。
