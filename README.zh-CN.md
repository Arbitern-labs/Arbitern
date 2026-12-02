<div align="center">

<a href="https://arbitern.com/"><img src="docs/assets/logo.svg" width="112" alt="Arbitern"></a>

# Arbitern

### 跨所套利，一个引擎，自托管。

**现货对永续，Binance 对 OKX，资金费率对资金费率。**<br>
接入你已有的交易所账户，选好两条腿，Arbitern 盯着价差并替你同时下两边的单。<br>
API Key 加密保存在你自己的服务器上，不会离开它。

![Rust](https://img.shields.io/badge/Rust-2024-111111?logo=rust&logoColor=white) ![React](https://img.shields.io/badge/React-PWA-111111?logo=react&logoColor=white) ![Docker](https://img.shields.io/badge/Docker-2496ED?logo=docker&logoColor=white) ![Exchanges](https://img.shields.io/badge/exchanges-8-111111)

**[官网](https://arbitern.com/)** &nbsp;·&nbsp; **[部署](docs/deployment.md)** &nbsp;·&nbsp; **[配置](docs/configuration.md)** &nbsp;·&nbsp; **[架构](docs/architecture.md)** &nbsp;·&nbsp; [English](README.md) · **简体中文**

</div>

<br>

## Arbitern 适合你吗？

同一个币在不同交易所、不同产品上的价格不一样，各家永续的资金费率也不一样。手动抓这些差价，要同时盯很多盘口，还要在同一时刻下两笔单。Arbitern 在一个进程里把这些都做了：

- **盯住你关心的每个价差**：现货、股票、交割和永续合约，八个交易所共 20 个产品，在一个控制台里并排看。
- **两条腿一起下**：信号出现时先把两条腿都做完下单前检查，再一起发出；任一条腿检查不通过，另一条开仓腿也不会单独发出。
- **价差与资金费率策略**：普通价差对冲，以及资金费率（FR）和价差率（SR）模式，各自有开平仓阈值、最大仓位和止损。
- **不丢任何一笔订单**：每笔订单保留原始身份；独立的补仓循环会重新查询状态未知的订单，并以只减仓方式平掉落单的腿。
- **密钥留在本地**：API Key 加密落盘，控制台默认只监听 `127.0.0.1`，除了交易所不向任何地方发送数据。

如果你在多个交易所之间做价差或资金费率套利，并且想跑在自己的机器上，它适合你。如果你只在一个交易所交易，就用不上它。

> [!WARNING]
> Arbitern 会用真金白银下真实订单。请先用小仓位，读一遍[执行合同](docs/strategy-consumption.md)，风险自担。

## 快速开始

**1 · 运行。** 在装有 Docker 的全新机器上运行已发布的镜像：

```sh
mkdir arbitern && cd arbitern
curl -fsSLO https://github.com/Arbitern-labs/Arbitern/releases/latest/download/docker-compose.yml
docker compose up -d
```

<sub>用 `ARBITERN_VERSION=1.2.0 docker compose up -d` 固定版本。若要从源码构建，克隆仓库后运行 `docker compose up -d --build`。控制台只发布在 `127.0.0.1:8888`。生产环境请设置 `ARBITERN_CONTROL_MASTER_KEY` 和 `ARBITERN_AUTH_MASTER_KEY`（32 字节 Base64）；不设置时会在数据目录旁生成密钥文件。需要从其他机器访问时，请放在带认证的隧道或反向代理后面。详见 [Docker 部署](docs/deployment.md) 与 [安全](docs/security.md)。</sub>

**2 · 添加账户。** 打开 `http://127.0.0.1:8888`，进入**设置**，选择交易所并粘贴 API Key。Arbitern 会识别这个账户能交易哪些产品。

**3 · 添加价差。** 按 <kbd>N</kbd>，选好两条腿，设置阈值和数量，然后启用。

或从源码构建：

```sh
cd web/control-ui && npm ci && npm run build && cd ../..
cargo run -p arb-engine                                         # http://127.0.0.1:8787
cargo run -p arb-engine -- configs/markets.json configs/strategy.json
```

## 支持的交易所

| 交易所 | 产品 |
| :-- | :-- |
| Binance | 现货 · 股票 · U 本位合约 |
| OKX | 现货 · 永续 |
| Bybit | 现货 · 合约 |
| Bitget | 现货 · 合约 |
| Gate | 现货 · 股票 · 合约 · CrossEx 现货 · CrossEx 合约 |
| Hyperliquid | 现货 · 合约 |
| Aster | 现货 · 合约 |
| Kraken | 现货 · 合约 |

<sub>每个交易所是独立的 crate，每个产品拥有独立的连接、队列和生命周期。暂不支持币本位（inverse）产品。各产品的端点和单位公式见 [Adapter 数据契约](docs/adapters/README.md)。</sub>

## 整体结构

```text
 Exchange WS + REST ──→ Adapters ──→ Frame queues ──→ TickStore / MarketStore
                                                            │
                                          Watch (both legs) ▼
 Accounts ──→ AccountSupervisor ──→ AccountMirror ──→ HedgingRuntime ──→ prepare ──→ place
                                          │                 │
                                          ▼                 ▼
                                  Ledger (SQLite)    RepairCoordinator (333 ms)
                                          │
                                          ▼
                               Control API + PWA console :8787
```

Rust workspace，按六边形架构分层：`domain` 是共享模型，`ports` 是契约，`engine` 是与交易所无关的行为，`adapters` 处理交易所协议，`apps/arb-engine` 负责装配。详见 [系统架构](docs/architecture.md)。

## 它做了什么

### 热路径只走内存

从行情 Tick 到 `place`，引擎只读取内存快照：行情、合约信息、账户镜像和执行注册表。每笔订单不查数据库、不碰日志队列、不逐单查余额，可用保证金由后台账户帧持续更新。

| | |
| :-- | :-- |
| **两腿组合锁** | 订单只由两条腿的行情变化唤醒，并锁住这一对腿，两个策略不会同时交易同一对腿 |
| **先检查，后下单** | 每条腿按自身产品规则做下单前检查；任一失败，另一条开仓腿不会发出 |
| **资金不足被拒** | 保留交易所错误码和原因，结清本次零成交的意图，并暂停该卡片，直到你重新启用 |
| **挂单过久** | 超过 8 秒，普通订单最多重新报价 2 次，风险减仓最多 12 次，每次使用新的 client ID，原订单仍可查询 |
| **补仓循环** | 每 333ms 按原定位信息查询超过 4.8 秒（Gate CrossEx 为 600ms）的订单；落单的腿以只减仓方式平掉 |
| **一键清仓** | 显式清仓优先于自动停单和待成交的腿，按各腿已确认的仓位分别减仓，不会重复下平仓单 |

### 可信的账本

订单、成交和资金费写入 SQLite 中只追加的账本。日志只用于运维，保留 3 天，从不作为事实来源。关闭卡片 2.5 秒后只重置其账务视图，不会动真实订单、成交或仓位。详见 [账户事实与仓位收敛](docs/account-convergence.md)。

### 跑在你自己服务器上的控制台

由引擎在 `8787` 端口提供的 React PWA：自选、机会、利润、监控和设置，支持中文和英文、浅色和深色主题。可选绑定 TOTP，绑定后启用短期 HttpOnly 会话与 CSRF 校验。详见 [控制台 API](docs/control-api.md)。

## 文档

| | |
| :-- | :-- |
| [部署](docs/deployment.md) | Docker 构建、数据卷、环境变量 |
| [配置](docs/configuration.md) | 行情订阅、固定监控、Schema |
| [执行合同](docs/strategy-consumption.md) | 信号如何变成订单，补仓与清仓规则 |
| [订单执行](docs/order-execution.md) | 各产品签名、下单前检查、未知订单 |
| [运维](docs/operations.md) | 启停、日志、断线重连 |
| [安全](docs/security.md) | 密钥、认证、数据存放位置 |
| [开发](docs/development.md) | 本地环境与质量检查（`scripts/check.sh`） |
