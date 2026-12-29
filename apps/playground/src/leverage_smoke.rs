//! 显式运行八个 Venue、每个至少 BTC/ETH 两合约的生产杠杆查询烟测。
//! 只从环境取凭据，完成账户/受测合约双向模式初始化后调用 `leverage_limits`，输出脱敏的逐合约结果；
//! 不启动生产运行时，不调用 prepare、设置杠杆、下单、撤单或持久化账户。

mod kraken;

use std::{future::Future, io, time::Duration};

use adapter_aster::{AsterCredentials, AsterFuturesOrderAdapter};
use adapter_binance::{BinanceCredentials, BinanceUsdmFuturesOrderAdapter};
use adapter_bitget::{BitgetCredentials, BitgetFuturesOrderAdapter};
use adapter_bybit::{BybitCredentials, BybitFuturesOrderAdapter};
use adapter_gate::{GateCredentials, GateCrossExFuturesOrderAdapter, GateFuturesOrderAdapter};
use adapter_hyperliquid::{HyperliquidCredentials, HyperliquidFuturesOrderAdapter};
use adapter_okx::{OkxCredentials, OkxSwapOrderAdapter};
use arb_domain::LeverageLimits;
use arb_ports::{OrderExecutionError, OrderPreparationPort};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const USDT_CONTRACTS: [&str; 2] = ["BTCUSDT", "ETHUSDT"];
const TIMEOUT: Duration = Duration::from_secs(20);

pub(super) async fn run() -> Result<(), Box<dyn std::error::Error>> {
    // 各产品查询互不依赖；主函数持有全部 Future，超时即取消，不留下后台任务。
    // 同一产品先只读初始化，再顺序查询两个合约，减少账户模式和全市场元数据并发重读。
    let results = tokio::join!(
        binance(false),
        binance(true),
        probe("bybit", "linear", USDT_CONTRACTS, async {
            BybitFuturesOrderAdapter::new(BybitCredentials::new(
                credential("BYBIT_API_KEY")?,
                credential("BYBIT_API_SECRET")?,
            ))?
            .initialize(&USDT_CONTRACTS.map(str::to_owned))
            .await
        }),
        probe("bitget", "account-mode", USDT_CONTRACTS, async {
            BitgetFuturesOrderAdapter::new(BitgetCredentials::new(
                credential("BITGET_API_KEY")?,
                credential("BITGET_API_SECRET")?,
                credential("BITGET_PASSPHRASE")?,
            ))?
            .initialize(&USDT_CONTRACTS.map(str::to_owned))
            .await
        }),
        probe("gate", "futures", ["BTC_USDT", "ETH_USDT"], async {
            GateFuturesOrderAdapter::new(GateCredentials::new(
                credential("GATE_API_KEY")?,
                credential("GATE_API_SECRET")?,
            ))?
            .initialize()
            .await
        }),
        probe(
            "gate",
            "crossex-futures",
            ["BINANCE_FUTURE_BTC_USDT", "BINANCE_FUTURE_ETH_USDT"],
            async {
                // 风险规则 getter 是公开 GET，不需要 CrossEx 账户或签名。
                GateCrossExFuturesOrderAdapter::new(GateCredentials::new("public-smoke", "unused"))
            }
        ),
        probe("okx", "swap", ["BTC-USDT-SWAP", "ETH-USDT-SWAP"], async {
            // Getter 只调用公共风险档位，不读取或设置账户模式。
            OkxSwapOrderAdapter::new(OkxCredentials::new("public-smoke", "unused", "unused"))
        }),
        probe("hyperliquid", "native-perps", ["BTC", "ETH"], async {
            // 有目标账户时同时验证生产初始化的只读仓位查询，仍不进入 prepare。
            let mut credentials = HyperliquidCredentials::new(
                credential("HYPERLIQUID_API_WALLET_PRIVATE_KEY")?,
                true,
            );
            if let Some(address) = super::optional_env("HYPERLIQUID_ACCOUNT_ADDRESS") {
                credentials = credentials.with_account_address(address);
            }
            HyperliquidFuturesOrderAdapter::initialize(credentials).await
        }),
        probe("aster", "futures", USDT_CONTRACTS, async {
            let credentials = AsterCredentials::new(credential("ASTER_PRIVATE_KEY")?)
                .map_err(|_| OrderExecutionError::Authentication("invalid_credentials".into()))?;
            AsterFuturesOrderAdapter::new(credentials)
        }),
        kraken::run(),
    );
    let rows = [
        results.0, results.1, results.2, results.3, results.4, results.5, results.6, results.7,
        results.8, results.9,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let passed = rows.iter().filter(|row| row["status"] == "passed").count();
    let unsupported = rows
        .iter()
        .filter(|row| row["status"] == "expected_unsupported")
        .count();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "check": "production_adapter_leverage_limits",
            "read_only": true,
            "passed": passed,
            "expected_unsupported": unsupported,
            "total": rows.len(),
            "contracts": rows,
        }))?
    );
    // 缺凭据、账户不适用或协议失败均不能伪装为完整通过。
    if passed + unsupported != rows.len() {
        return Err(io::Error::other("部分合约未通过，见脱敏逐项结果").into());
    }
    Ok(())
}

async fn binance(portfolio_margin: bool) -> Vec<Value> {
    probe(
        "binance",
        if portfolio_margin {
            "portfolio-margin-um"
        } else {
            "usdm-futures"
        },
        USDT_CONTRACTS,
        async {
            let adapter = BinanceUsdmFuturesOrderAdapter::new(BinanceCredentials::new(
                credential("BINANCE_API_KEY")?,
                credential("BINANCE_API_SECRET")?,
            ))?;
            let adapter = if portfolio_margin {
                adapter.with_portfolio_margin()
            } else {
                adapter
            };
            adapter.initialize().await
        },
    )
    .await
}

fn credential(name: &str) -> Result<String, OrderExecutionError> {
    super::optional_env(name)
        .ok_or_else(|| OrderExecutionError::Authentication("missing_credentials".into()))
}

async fn probe<A: OrderPreparationPort>(
    venue: &str,
    product: &str,
    instruments: [&str; 2],
    startup: impl Future<Output = Result<A, OrderExecutionError>>,
) -> Vec<Value> {
    let adapter = match tokio::time::timeout(TIMEOUT, startup).await {
        Ok(Ok(adapter)) => adapter,
        other => {
            let failure = match other {
                Ok(Err(error)) => safe_error(&error),
                _ => json!({"category": "timeout"}),
            };
            return instruments
                .into_iter()
                .map(|instrument| {
                    json!({
                        "venue": venue, "product": product, "instrument": instrument,
                        "status": "failed", "stage": "initialization", "error": failure,
                    })
                })
                .collect();
        }
    };
    let mut rows = Vec::new();
    for instrument in instruments {
        let mut row = json!({"venue": venue, "product": product, "instrument": instrument});
        match tokio::time::timeout(TIMEOUT, adapter.leverage_limits(instrument)).await {
            Ok(Ok(limits)) => {
                row["status"] = json!(if valid_limits(limits) {
                    "passed"
                } else {
                    "failed"
                });
                row["limits"] = json!(limits);
            }
            Ok(Err(error)) => {
                row["status"] = json!("failed");
                row["error"] = safe_error(&error);
            }
            Err(_) => {
                row["status"] = json!("failed");
                row["error"] = json!({"category": "timeout"});
            }
        }
        rows.push(row);
    }
    rows
}

fn valid_limits(limits: LeverageLimits) -> bool {
    limits.is_valid()
        && limits.contains(Decimal::ONE)
        && limits.contains(limits.max)
        && !limits.contains(limits.min - limits.step)
        && !limits.contains(limits.max + limits.step)
        && !limits.contains(limits.min + limits.step / Decimal::TWO)
}

fn safe_error(error: &OrderExecutionError) -> Value {
    // 不输出 Display/Debug：传输错误可能带签名 URL，私有拒绝消息可能含账户信息。
    let category = match error {
        OrderExecutionError::InvalidOrder(_) => "unsupported_or_invalid",
        OrderExecutionError::UnsupportedMarket { .. } => "unsupported_market",
        OrderExecutionError::Authentication(detail) if detail == "missing_credentials" => {
            "missing_credentials"
        }
        OrderExecutionError::Authentication(detail) if detail == "invalid_credentials" => {
            "invalid_credentials"
        }
        OrderExecutionError::Authentication(_) => "credentials_or_account_discovery",
        OrderExecutionError::Transport(_) => "transport",
        OrderExecutionError::Protocol(_) | OrderExecutionError::DataParse(_) => "protocol",
        OrderExecutionError::InsufficientFunds { .. } => "insufficient_funds",
        OrderExecutionError::NotFilled { .. } => "not_filled",
        OrderExecutionError::OrderNotFound { .. } => "order_not_found",
        OrderExecutionError::Rejected { status, code, .. } => {
            return json!({"category": "exchange_rejected", "http_status": status,
                "code": code.chars().filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')).take(64).collect::<String>()});
        }
        OrderExecutionError::Indeterminate { .. } => "indeterminate",
    };
    json!({"category": category})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_range_and_redacts_private_error_details() {
        assert!(valid_limits(LeverageLimits {
            min: Decimal::ONE,
            max: Decimal::from(50),
            step: Decimal::new(1, 2)
        }));
        assert!(!valid_limits(LeverageLimits {
            min: Decimal::ONE,
            max: Decimal::ZERO,
            step: Decimal::ONE
        }));
        let report = safe_error(&OrderExecutionError::rejected(
            403,
            "NO_PERMISSION",
            "secret-sentinel",
        ));
        assert_eq!(report["code"], "NO_PERMISSION");
        assert!(!report.to_string().contains("secret-sentinel"));
    }
}
