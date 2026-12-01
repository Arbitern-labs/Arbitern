# 延遲基線

架構升級（P0–P4）改動前的 Tick→place 紙面基線，後續每個階段用同一命令對比，判斷熱路徑是否劣化。

命令（release，手動運行）：

```bash
cargo test --release -p arb-engine-core --lib benchmark_tick_to_trade_paper_pair -- --ignored --nocapture
```

該測試在內存中走完整的 Watch 喚醒 → 普通信號 → 組合鎖 → 規劃 → 模擬 place，不訪問網絡；OKX BTC-USDT-SWAP 多 + Binance BTCUSDT 空，100 個樣本。

## 2026-12-01 基線（P0 前，dev `7211d21`）

運行環境：2 vCPU，Linux，`rust-toolchain.toml` 指定工具鏈。

| 區間 | min | p50 | p95 | p99 | max | mean |
| :-- | --: | --: | --: | --: | --: | --: |
| tick → 第一條腿模擬 place | 124.1µs | 144.5µs | 241.6µs | 1037.4µs | 2086.4µs | 194.3µs |
| tick → 兩條腿模擬 place | 157.8µs | 180.4µs | 300.3µs | 1072.1µs | 2120.8µs | 230.6µs |

單次 100 樣本的 p99/max 受調度抖動影響較大，對比時以 p50/p95 爲主，並在同一機器上重複運行。
