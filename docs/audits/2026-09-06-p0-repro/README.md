# 離線事故探針

本包配合 [審查報告](/docs/audits/2026-09-06-p0-review.md)，不屬於生產 workspace。

重要：這些斷言確認的是當前缺陷能夠發生。8 個測試通過表示 8 個場景復現成功，不表示系統已修復或安全。修復生產代碼後，相關斷言應失敗，再將正確行爲寫入正式迴歸測試。

從倉庫根目錄運行：

```bash
cargo test --manifest-path docs/audits/2026-09-06-p0-repro/Cargo.toml --offline -- --nocapture
```

只使用合成行情/倉位、mock prepare/place 與臨時 SQLite，不加載真實賬戶或啓動生產服務。ADL 測試在系統臨時目錄留下 `arbitern-audit-cross-role-*.sqlite3` 合成數據文件，便於複查。無交易所聯網調用；離線構建需要本機已有 Cargo 依賴緩存。
