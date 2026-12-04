# 本地開發

## 當前狀態

項目核心是單一 Cargo workspace；[React 控制檯](/web/control-ui) 的 production build 由 `arb-engine` 同源託管。沒有 Makefile、Justfile、容器開發環境或固定的 Rust toolchain 文件。Rust 構建使用 Cargo，前端使用 npm/Vite。

2026-08-11 的本地核對環境爲 `rustc 1.92.0` / `cargo 1.92.0`；這是一次驗證環境記錄，不是已承諾的 MSRV。

## 關鍵文件與目錄

- [根 Cargo 清單](/Cargo.toml)：workspace 成員、共享包信息、依賴和 lint。
- [SQLite Persistence Adapter](/crates/adapters/sqlite)：使用 bundled SQLite，首次打開數據庫文件時冪等創建 schema 與 append-only 觸發器。
- [Cargo.lock](/Cargo.lock)：workspace 當前依賴鎖定結果；應用型倉庫應隨依賴變更一併提交。
- [.gitignore](/.gitignore)：當前忽略構建產物、IDE 目錄和本地 `.env`。
- [apps](/apps)：可執行程序。
- [crates](/crates)：共享庫與外部適配器。
- [configs](/configs)：交易所原生行情市場訂閱配置與 JSON Schema。
- [scripts](/scripts)：默認質量檢查，以及供用戶手動執行的架構生成與一致性檢查。
- [web/control-ui](/web/control-ui)：React/Vite PWA；開發與預覽服務器固定監聽 `127.0.0.1:5173`，端口占用時直接失敗，並把 `/api`、WebSocket 和 `/plugin-panels` 代理到固定後端 `127.0.0.1:8787`。
- 暫不使用 GitHub Actions CI；質量檢查在本地運行 `scripts/check.sh`。

## 環境準備

1. 安裝支持 Rust 2024 edition 的穩定 Rust 工具鏈，幷包含 `rustfmt` 與 `clippy`。
2. 在倉庫根目錄解析依賴並檢查整個 workspace：

```bash
rustc --version
cargo --version
cargo fetch
cargo check --workspace
```

不添加賬戶時只需要公共外網訪問。控制服務端口固定爲 `8787`；仍可讀取 `ARBITERN_CONTROL_UI_DIR`、`ARBITERN_CONTROL_DATA_DIR` 和 `ARBITERN_CONTROL_MASTER_KEY`，具體安全約束見[安全邊界](./security.md)。

本地插件運行時優先使用 `ARBITERN_DENO_BIN` 指定的執行檔，未設定時從 `PATH` 查找 `deno`。建議使用與 Dockerfile 相同的版本。

## 常用命令

```bash
# 快速編譯檢查
cargo check --workspace

# 全部單元測試
cargo test --workspace

# 格式與 lint
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# 推薦的默認 Rust 門禁（不運行前端或 Archify）
scripts/check.sh

# 單獨檢查“平衡 Tick 雙腿下單 + 150ms 單腿補倉”強制合同
scripts/check-execution-contract.sh

# 用戶手動重新生成並校驗架構 HTML
scripts/render-architecture.sh

# 生產裝配入口（持續聯網，Ctrl-C 停止）
cargo run -p arb-engine

# 使用自定義市場配置
cargo run -p arb-engine -- configs/markets.json

# 獨立實驗程序（會聯網）
cargo run -p playground

# 查看 workspace 包結構
cargo metadata --no-deps --format-version 1

# 控制檯前端（先啓動 arb-engine，Vite 僅監聽本機）
cd web/control-ui
npm install
npm run dev
npm run build
```

GitHub Actions 將 `scripts/check.sh` 與前端 `npm ci && npm run build` 作爲兩個並行任務執行；本地提交前若修改了控制檯，需要同時運行兩組檢查。

控制檯文案多語言：界面文案統一寫成 `t("中文原文")`（插值用 `t("共 {0} 條", [n])`），中文原文即翻譯鍵，英文譯文在 [`src/i18n/en.ts`](/web/control-ui/src/i18n/en.ts) 中按同一鍵補充，缺失時回退顯示中文。不要把 `t()` 結果與後端返回的中文值或類型字面量比較；身份判斷繼續使用原始值或枚舉。語言在 `main.tsx` 渲染前確定，切換後整頁重載，因此模塊級常量也可以直接使用 `t()`。

聯網運行的預期和限制見 [測試指南](/docs/testing.md)；故障處理見 [運維文檔](/docs/operations.md)。

## 開發流程

1. 根據 [系統架構](/docs/architecture.md) 確定改動所在層次，找到最小改動範圍。
2. 修改共享模型前先確認所有下游 crate；修改外部協議前先更新或新增脫敏 fixture 測試。
3. 新增 workspace 依賴時優先放入 [根 Cargo 清單](/Cargo.toml) 的 `workspace.dependencies`，成員清單通過 `workspace = true` 引用。
4. 新增成員時同時更新根 `members`、相關文檔；不要把臨時實驗誤標爲生產組件。
5. 修改套利執行路徑時先運行 `scripts/check-execution-contract.sh` 和目標 package 測試，再運行 `scripts/check.sh`；Archify 對齊由用戶自行運行 `scripts/render-architecture.sh`，Agent 不執行。

## 重要約定

- 遵守 `unsafe_code = "forbid"`，Clippy `all` 與 `pedantic` 的 workspace 配置；GitHub Actions 與本地 `scripts/check.sh` 都強制執行套利下單合同，但不默認運行 Archify。
- 架構圖逐變更對齊暫時停用；`scripts/render-architecture.sh` 和 `scripts/check-architecture.sh` 只作爲用戶手動入口，Agent 不執行。恢復爲合併門禁前再同步調整 CI 與分支保護。
- 保持 crate 邊界，依賴方向詳見 [架構文檔](/docs/architecture.md)。
- 不手工編輯 [Cargo.lock](/Cargo.lock)；讓 Cargo 在依賴變更時更新。
- 不提交構建產物、IDE 狀態或本地祕密。未來若新增配置加載器，應提供不含祕密的示例配置和顯式校驗。
- 不依賴 live endpoint 作爲普通單元測試；確定性協議測試使用最小 JSON fixture。

## 已知問題

- 沒有 `rust-toolchain.toml` 或 `rust-version`，不同開發機的工具鏈兼容邊界不明確。
- 市場訂閱只在啓動時讀取，尚未實現每秒重載；網絡端點、超時和隊列容量仍是源碼常量。
- 架構 JSON/HTML 允許暫時滯後於代碼；CI 和默認本地門禁均不檢查其語義或確定性重生成結果。

## 後續待辦

- 確定 MSRV 或固定團隊工具鏈，並在 Cargo/工具鏈配置中聲明。
- 爲 CI 增加依賴審計和祕密掃描；需要恢復架構門禁時，再加入 Archify 語義與逐字節重生成檢查。
- 按 [配置說明](/docs/configuration.md) 實現 last-known-good 的每秒熱重載。
- 根據實際調試需求決定是否增加可控的日誌過濾配置。

## 待確認事項

- 團隊是否要求固定 Rust 版本、支持哪些操作系統，以及是否需要容器化開發環境。
- [Playground](/apps/playground) 的保留週期和允許依賴範圍。
- 是否將 Clippy warning 在配置層直接設爲 deny，還是繼續通過命令行 `-D warnings` 執行。
