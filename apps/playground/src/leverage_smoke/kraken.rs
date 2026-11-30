//! Kraken Futures 的公开目录与全仓杠杆能力只读 smoke 检查。
//!
//! 本模块只读取公开 Futures 品种目录，并调用不发请求的全仓杠杆范围 getter；占位凭据仅用于
//! 构造订单适配器，绝不读取环境变量、访问私有端点、准备或提交订单。

use adapter_kraken::{KrakenCredentials, KrakenFuturesOrderAdapter, KrakenPairCatalogAdapter};
use arb_domain::MarketType;
use arb_ports::{OrderExecutionError, OrderPreparationPort, PairCatalogPort};

const TARGETS: [&str; 2] = ["PF_XBTUSD", "PF_ETHUSD"];
const PLACEHOLDER: &str = "playground-placeholder";

/// Checks the two Kraken Futures contracts without changing account or order state.
pub(super) async fn run() -> Vec<serde_json::Value> {
    let catalog = KrakenPairCatalogAdapter::new();
    let Some(scope) =
        catalog.scopes().iter().copied().find(|scope| {
            scope.id == "futures" && scope.market_types.contains(&MarketType::Futures)
        })
    else {
        return TARGETS
            .into_iter()
            .map(|instrument| {
                row(
                    instrument,
                    "catalog_error",
                    "Kraken Futures public catalog scope is unavailable",
                )
            })
            .collect();
    };

    let entries = match catalog.fetch_catalog(scope).await {
        Ok(entries) => entries,
        Err(error) => {
            let detail = format!("Kraken Futures public catalog read failed: {error}");
            return TARGETS
                .into_iter()
                .map(|instrument| row(instrument, "catalog_error", detail.clone()))
                .collect();
        }
    };

    let adapter = match KrakenFuturesOrderAdapter::new(KrakenCredentials::new(
        PLACEHOLDER,
        PLACEHOLDER,
        PLACEHOLDER,
        PLACEHOLDER,
    )) {
        Ok(adapter) => adapter,
        Err(error) => {
            let detail = format!("Kraken Futures adapter construction failed: {error}");
            return TARGETS
                .into_iter()
                .map(|instrument| row(instrument, "adapter_error", detail.clone()))
                .collect();
        }
    };

    let mut reports = Vec::with_capacity(TARGETS.len());
    for instrument in TARGETS {
        let available = entries.iter().any(|entry| {
            entry.market_type == MarketType::Futures && entry.instrument == instrument
        });
        if !available {
            reports.push(row(
                instrument,
                "catalog_missing",
                "instrument is absent from the public Kraken Futures catalog",
            ));
            continue;
        }

        let report = match adapter.leverage_limits(instrument).await {
            Err(OrderExecutionError::InvalidOrder(detail))
                if detail == "Kraken 当前全仓执行模式不支持固定杠杆；不会自动切换为逐仓。" =>
            {
                row(
                    instrument,
                    "expected_unsupported",
                    format!(
                        "public catalog confirms the contract; Kraken cross leverage getter reports unsupported: {detail}"
                    ),
                )
            }
            Ok(limits) => row(
                instrument,
                "unexpected_supported",
                format!(
                    "public catalog confirms the contract; getter unexpectedly returned range min={} max={} step={}",
                    limits.min, limits.max, limits.step
                ),
            ),
            Err(error) => row(
                instrument,
                "unexpected_error",
                format!(
                    "public catalog confirms the contract; cross leverage getter returned: {error}"
                ),
            ),
        };
        reports.push(report);
    }
    reports
}

fn row(instrument: &str, status: &str, detail: impl Into<String>) -> serde_json::Value {
    serde_json::json!({
        "venue": "kraken",
        "product": "futures-cross",
        "instrument": instrument,
        "status": status,
        "detail": detail.into(),
    })
}
