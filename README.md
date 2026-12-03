<div align="center">

<a href="https://arbitern.com/"><img src="docs/assets/logo.svg" width="112" alt="Arbitern"></a>

# Arbitern

### Cross-exchange arbitrage. One engine. Self-hosted.

**Spot against perp. Binance against OKX. Funding rate against funding rate.**<br>
Connect the exchange accounts you already have, pick the two legs, and Arbitern watches the spread and trades both sides for you.<br>
Your keys stay on your own server, encrypted, and never leave it.

![Rust](https://img.shields.io/badge/Rust-2024-111111?logo=rust&logoColor=white) ![React](https://img.shields.io/badge/React-PWA-111111?logo=react&logoColor=white) ![Docker](https://img.shields.io/badge/Docker-2496ED?logo=docker&logoColor=white) ![Exchanges](https://img.shields.io/badge/exchanges-8-111111)

**[Website](https://arbitern.com/)** &nbsp;·&nbsp; **[Deploy](docs/deployment.md)** &nbsp;·&nbsp; **[Configuration](docs/configuration.md)** &nbsp;·&nbsp; **[Architecture](docs/architecture.md)** &nbsp;·&nbsp; **English** · [简体中文](README.zh-CN.md)

</div>

<br>

## Is Arbitern for you?

The same coin trades at different prices on different exchanges and products, and perpetual funding rates differ between venues. Catching those gaps by hand means watching many order books at once and placing two orders at the same moment. Arbitern does that in one process:

- **Watch every spread you care about**: spot, stocks, futures and perpetual swaps, 20 products across eight exchanges, side by side in one console.
- **Trade both legs together**: when the signal is there, both legs are prepared first and only then sent, so one leg never opens alone because the other failed a pre-trade check.
- **Spread and funding-rate strategies**: normal spread hedging, plus funding-rate (FR) and spread-rate (SR) modes, each with its own open/close thresholds, max position and stop loss.
- **Never lose track of an order**: every order keeps its original identity; a dedicated repair loop re-checks unknown orders and closes stranded legs reduce-only.
- **Keep your keys at home**: API keys are encrypted on disk, the console listens on `127.0.0.1` by default, and nothing is sent anywhere except to the exchanges.

It's for you if you run spread or funding-rate arbitrage across more than one exchange and want it on your own machine. If you trade on one venue only, you don't need it.

> [!WARNING]
> Arbitern places real orders with real money. Start with small sizes, read the [execution contract](docs/strategy-consumption.md), and use it at your own risk.

## Quick start

**1 · Install.** On Debian or Ubuntu (amd64), run:

```sh
curl -fsSL https://github.com/Arbitern-labs/Arbitern/releases/latest/download/install.sh | sudo bash
```

**2 · Set up the console and add an account.** Open the `http://<host>:8888` address printed by the installer. Enter its setup code and bind a TOTP authenticator. In **Settings**, add an exchange API key with withdrawals disabled and an IP allowlist. Put a TLS reverse proxy in front of the console for encrypted access. See [installation and online updates](docs/deployment.md#一鍵安裝與在線更新).

**3 · Add a spread.** Press <kbd>N</kbd>, choose the two legs, set the thresholds and size, and enable it.

Or build from source:

```sh
cd web/control-ui && npm ci && npm run build && cd ../..
cargo run -p arb-engine                                         # http://127.0.0.1:8787
cargo run -p arb-engine -- configs/markets.json configs/strategy.json
```

## Supported exchanges

| Exchange | Products |
| :-- | :-- |
| Binance | Spot · Stock · USDⓈ-M Futures |
| OKX | Spot · Swap |
| Bybit | Spot · Futures |
| Bitget | Spot · Futures |
| Gate | Spot · Stock · Futures · CrossEx Spot · CrossEx Futures |
| Hyperliquid | Spot · Futures |
| Aster | Spot · Futures |
| Kraken | Spot · Futures |

<sub>Each exchange is its own crate, and each product runs its own connection, queue and lifecycle. Coin-margined (inverse) products are not supported yet. Endpoints and unit formulas per product are in the [adapter contracts](docs/adapters/README.md).</sub>

## How it fits together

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

A Rust workspace in hexagonal layers: `domain` holds the shared model, `ports` the contracts, `engine` the exchange-independent behaviour, `adapters` the exchange protocols, and `apps/arb-engine` wires it all together. See [architecture](docs/architecture.md).

## What it does

### Fast path stays in memory

From a market tick to `place`, the engine reads only in-memory snapshots: ticks, instruments, account mirror and the execution registry. No database, no log queue and no balance lookup per order. Available margin is kept up to date by background account frames.

| | |
| :-- | :-- |
| **Two-leg lock** | An order is woken only by a change on its two legs and takes an exact lock on that pair, so two strategies never trade the same legs at once |
| **Prepare, then place** | Each leg runs its own product's pre-trade rules; if either fails, the other opening leg is not sent |
| **Funds refused** | A funds rejection keeps the exchange's code and reason, settles the zero-fill intent and pauses the card until you re-enable it |
| **Pending too long** | After 8 s a normal order is repriced at most twice and a risk reduction at most 12 times, each with a new client ID, while the original stays queryable |
| **Repair loop** | Every 333 ms, orders older than 4.8 s (600 ms on Gate CrossEx) are queried by their original locator; stranded legs are closed reduce-only |
| **One-click close** | Explicit close-all overrides auto-stop and pending legs, reducing each leg by its confirmed position without duplicating close orders |

### A ledger you can trust

Orders, fills and funding payments are written to an append-only ledger in SQLite. Logs are operational only, kept for three days, and never used as the source of truth. Closing a card resets its accounting view after 2.5 s but never the real orders, fills or positions. See [account convergence](docs/account-convergence.md).

### A console on your own server

A React PWA served by the engine on port `8787`: watchlist, opportunities, profit, monitors and settings, in English and Simplified Chinese, light and dark. Optional TOTP adds a short-lived HttpOnly session with CSRF checks. See the [control API](docs/control-api.md).

## Documentation

| | |
| :-- | :-- |
| [Deployment](docs/deployment.md) | Docker build, volumes, environment variables |
| [Configuration](docs/configuration.md) | Market subscriptions, fixed monitors, schemas |
| [Execution contract](docs/strategy-consumption.md) | How signals become orders, repair and close rules |
| [Order execution](docs/order-execution.md) | Per-product signing, pre-trade checks, unknown orders |
| [Operations](docs/operations.md) | Start, stop, logs, reconnects |
| [Security](docs/security.md) | Keys, authentication, what is stored where |
| [Development](docs/development.md) | Local setup and quality checks (`scripts/check.sh`) |
