# Astro 價格告警

`crates/engine/src/astro_price_alert.rs` 保留 Astro v1.9.16 價格告警的純計算語義。調用方在行情計算和執行 Future 返回後提供當前值、卡片配置與進程內告警狀態；函數只返回展示值、告警事件和下一份狀態，不訪問 SQLite、網絡或通知渠道。

普通策略和比值策略都可以使用 `price_alert`。兩條腿分別以自己的平均開倉價計算：

```text
change = (current_mid_price - average_open_price) / average_open_price * 100
```

首次計算只初始化告警時間。之後只有當前時間與上次價格告警時間的差值嚴格大於 10 秒，且任一有效變化量超過閾值時才產生價格變化事件。`price_alert_only_rise=true` 使用 `change > threshold`；否則使用 `abs(change) > threshold`。無效或缺失閾值、變化量不會觸發，等於閾值也不會觸發。

普通策略比較當前開/平倉對稱價差與閾值（API 均使用 bps，展示百分比）；零和負閾值有效。比值策略額外計算開倉點和清倉點的 greater/less 告警。原始點和閾值先乘 `rate_multiply`；當顯示迴歸零點 `R`（API 原始 regression_ratio × rate_multiply）爲正數時，再統一轉換爲：

```text
200 * (R - displayed_ratio) / (R + displayed_ratio)
```

轉換後的點與對應閾值使用嚴格的 `>` 和 `<` 比較，任一有效點滿足條件即產生相應事件。倍率無效時按 1 處理，非正比值、非正迴歸值和非正閾值顯示爲 `--` 或不參與比較。迴歸標籤固定兩位小數加 `%`，普通標籤最多十二位小數並去掉末尾零。

源碼 SF/FR 等策略在整個提醒塊之前共用嚴格大於 10 秒的時間檢查，包括價格變化與 greater/less；任一提醒更新時間。當前價格使用各腿 bid/ask 中間價。API `price_alert` 使用百分比數值（5 表示 5%，最小 0.01%），導入原版小數閾值時乘 100。獨立通知消費者按 888ms/954ms 規則合併發送。
