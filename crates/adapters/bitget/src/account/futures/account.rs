//! 在 Bitget 账户域实现 USDT-Futures 账户快照和私有事件流接入。
//! 将签名 REST 响应与可取消的 WebSocket 事件转换为统一账户余额、仓位、订单和成交。
//! UTA `OneWay` 仓位按 `posSide` 保留净方向，Classic 的显式 `posMode` 与 UTA `holdMode`
//! 均按协议归一化；Futures 订单执行、公开行情轮询和 Spot 账户行为不属于本模块。
use super::protocol;
use crate::diagnostics::account::{BitgetAccountMode, BitgetConnectionDiagnosticsAdapter};
use crate::shared::private::{BitgetCredentials, BitgetPrivateRest, BitgetPrivateRestError};
use arb_domain::{
    AccountBalance, AccountPosition, AccountSnapshot, AccountSnapshotRequest, BalanceKey,
    MarketType, PositionKey, PositionSide, RiskMetric, RiskMetricKind, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

const ADL_TIMEOUT: Duration = Duration::from_secs(2);
const ADL_MIN_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone)]
struct AdlSnapshot {
    rows: Vec<Value>,
    observed_at_ns: i64,
}

#[derive(Default)]
struct AdlCache {
    last_attempt: Option<Instant>,
    snapshot: Option<AdlSnapshot>,
}

#[derive(Clone)]
pub struct BitgetFuturesAccountAdapter {
    rest: BitgetPrivateRest,
    account_mode: Arc<OnceCell<BitgetAccountMode>>,
    adl_cache: Arc<Mutex<AdlCache>>,
}

impl BitgetFuturesAccountAdapter {
    /// Builds a Bitget USDT-futures account snapshot Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: BitgetCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            rest: BitgetPrivateRest::new(credentials)
                .map_err(BitgetPrivateRestError::into_account)?,
            account_mode: Arc::new(OnceCell::new()),
            adl_cache: Arc::new(Mutex::new(AdlCache::default())),
        })
    }

    async fn account_mode(&self) -> Result<BitgetAccountMode, AccountDataError> {
        let credentials = self.rest.credentials().clone();
        self.account_mode
            .get_or_try_init(|| async move {
                BitgetConnectionDiagnosticsAdapter::new(credentials)?
                    .account_mode()
                    .await
            })
            .await
            .copied()
    }

    async fn get(&self, path: &str, query: &str) -> Result<Value, AccountDataError> {
        self.rest
            .signed_request(Method::GET, path, query, "", &[])
            .await
            .and_then(|response| response.into_value("unknown Bitget account rejection"))
            .map_err(BitgetPrivateRestError::into_account)
    }

    async fn fetch_position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        let account_mode = self.account_mode().await?;
        let mut rows = Vec::new();
        for category in crate::FUTURES_PRODUCT_TYPES {
            let value = match account_mode {
                BitgetAccountMode::Classic => {
                    self.get(
                        "/api/v2/mix/position/all-position",
                        &format!("productType={category}"),
                    )
                    .await?
                }
                BitgetAccountMode::Unified => {
                    self.get(
                        "/api/v3/position/current-position",
                        &format!("category={category}"),
                    )
                    .await?
                }
            };
            match account_mode {
                BitgetAccountMode::Classic => rows.extend(data_rows(&value)?.iter().cloned()),
                BitgetAccountMode::Unified => rows.extend(data_list_rows(&value)?.iter().cloned()),
            }
        }
        position_instruments_from_rows(&rows)
    }

    async fn adl_snapshot(&self, fallback_observed_at_ns: i64) -> Option<AdlSnapshot> {
        let mut cache = self.adl_cache.lock().await;
        if cache
            .last_attempt
            .is_some_and(|last_attempt| last_attempt.elapsed() < ADL_MIN_INTERVAL)
        {
            return cache.snapshot.clone();
        }

        // Keep this lock across the bounded request: concurrent reconcile calls share one
        // in-flight attempt and cannot violate the endpoint's one-request-per-second UID limit.
        let snapshot = tokio::time::timeout(ADL_TIMEOUT, self.get("/api/v3/position/adlRank", ""))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|value| {
                let rows = value.get("data")?.as_array()?.clone();
                Some(AdlSnapshot {
                    rows,
                    observed_at_ns: request_time_ns(&value, fallback_observed_at_ns),
                })
            });
        cache.last_attempt = Some(Instant::now());
        cache.snapshot.clone_from(&snapshot);
        snapshot
    }
}

#[allow(clippy::too_many_lines)]
#[async_trait]
impl AccountSnapshotPort for BitgetFuturesAccountAdapter {
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        self.fetch_position_instruments().await
    }

    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_request(request)?;
        let markets: HashSet<_> = request
            .instruments
            .iter()
            .map(|instrument| instrument.key.market_type)
            .collect();
        let observed_at_ns = unix_nanos()?;
        let mut balances = Vec::new();
        let mut positions = Vec::new();
        let mut account_risk_metrics = Vec::new();
        let derivative_markets: Vec<_> = markets.iter().copied().collect();
        if !derivative_markets.is_empty() {
            let account_mode = self.account_mode().await?;
            let (position_value, account_value, position_source, account_source) =
                match account_mode {
                    BitgetAccountMode::Classic => (
                        self.get(
                            "/api/v2/mix/position/all-position",
                            "productType=USDT-FUTURES",
                        )
                        .await?,
                        self.get("/api/v2/mix/account/accounts", "productType=USDT-FUTURES")
                            .await?,
                        "REST /api/v2/mix/position/all-position",
                        "REST /api/v2/mix/account/accounts",
                    ),
                    BitgetAccountMode::Unified => (
                        self.get("/api/v3/position/current-position", "category=USDT-FUTURES")
                            .await?,
                        self.get("/api/v3/account/assets", "").await?,
                        "REST /api/v3/position/current-position",
                        "REST /api/v3/account/assets",
                    ),
                };
            let position_rows = match account_mode {
                BitgetAccountMode::Classic => data_rows(&position_value)?,
                BitgetAccountMode::Unified => data_list_rows(&position_value)?,
            };
            // ADL rank is an optional UTA-only enrichment. The core position/account snapshot is
            // authoritative without it, so an unsupported permission, timeout, or malformed
            // optional response must never prevent positions from synchronizing.
            let adl_snapshot = if account_mode == BitgetAccountMode::Unified {
                self.adl_snapshot(observed_at_ns).await
            } else {
                None
            };
            account_risk_metrics = match account_mode {
                BitgetAccountMode::Classic => {
                    let mut metrics = position_rows
                        .iter()
                        .filter(|row| row.get("marginCoin").and_then(Value::as_str) == Some("USDT"))
                        .map(|row| {
                            protocol::classic_account_risk_metrics(
                                row,
                                observed_at_ns,
                                position_source,
                            )
                        })
                        .find(|metrics| {
                            metrics.iter().any(|metric| {
                                metric.kind == RiskMetricKind::AccountMaintenanceRatio
                            })
                        })
                        .unwrap_or_default();
                    metrics.extend(data_rows(&account_value)?.iter().filter_map(|row| {
                        protocol::classic_available_margin_metric(
                            row,
                            observed_at_ns,
                            account_source,
                        )
                    }));
                    metrics
                }
                BitgetAccountMode::Unified => account_value
                    .pointer("/data")
                    .map(|row| {
                        protocol::uta_account_risk_metrics(row, observed_at_ns, account_source)
                    })
                    .unwrap_or_default(),
            };
            for market_type in derivative_markets {
                match account_mode {
                    BitgetAccountMode::Classic => {
                        for row in data_rows(&account_value)? {
                            balances.push(AccountBalance {
                                key: BalanceKey {
                                    account: request.account.clone(),
                                    market_type,
                                    asset: text(row, "marginCoin")?.into(),
                                },
                                total: crate::shared::private::required_decimal(
                                    row,
                                    &["accountEquity"],
                                )?,
                                available: crate::shared::private::required_decimal(
                                    row,
                                    &["available"],
                                )?,
                                source_version: account_value
                                    .get("requestTime")
                                    .and_then(Value::as_u64),
                                observed_at_ns,
                                source: account_source.into(),
                            });
                        }
                    }
                    BitgetAccountMode::Unified => {
                        let total = crate::shared::private::required_decimal(
                            &account_value["data"],
                            &["usdtEquity"],
                        )?;
                        balances.push(AccountBalance {
                            key: BalanceKey {
                                account: request.account.clone(),
                                market_type,
                                asset: "USDT".into(),
                            },
                            total,
                            available: total,
                            source_version: account_value
                                .get("requestTime")
                                .and_then(Value::as_u64),
                            observed_at_ns,
                            source: account_source.into(),
                        });
                    }
                }
                for instrument in request
                    .instruments
                    .iter()
                    .filter(|instrument| instrument.key.market_type == market_type)
                {
                    let matching: Vec<_> = position_rows
                        .iter()
                        .filter(|row| {
                            row.get("symbol").and_then(Value::as_str)
                                == Some(&instrument.key.instrument)
                        })
                        .collect();
                    if matching.is_empty() {
                        positions.push(position(
                            request,
                            instrument,
                            PositionSide::OneWay,
                            Decimal::ZERO,
                            None,
                            None,
                            None,
                            Vec::new(),
                            position_value.get("requestTime").and_then(Value::as_u64),
                            observed_at_ns,
                            position_source,
                        ));
                    }
                    for row in matching {
                        let (side, signed_quantity) = match account_mode {
                            BitgetAccountMode::Classic => {
                                let quantity = protocol::required_position_quantity(row, "total")?;
                                let side = protocol::classic_position_side(row);
                                (side, protocol::classic_signed_quantity(quantity, row))
                            }
                            BitgetAccountMode::Unified => {
                                let quantity = protocol::required_position_quantity(row, "total")?;
                                let side = protocol::uta_position_side(row);
                                (side, protocol::signed_uta_quantity(quantity, row))
                            }
                        };
                        let mut risk_metrics = match account_mode {
                            BitgetAccountMode::Classic => protocol::classic_position_risk_metrics(
                                row,
                                observed_at_ns,
                                position_source,
                            ),
                            BitgetAccountMode::Unified => protocol::uta_position_risk_metrics(
                                row,
                                observed_at_ns,
                                position_source,
                            ),
                        };
                        if let (BitgetAccountMode::Unified, Some(adl_snapshot)) =
                            (account_mode, adl_snapshot.as_ref())
                            && let Some(metric) = protocol::adl_metric_for_position(
                                &adl_snapshot.rows,
                                &instrument.key.instrument,
                                row.get("marginCoin").and_then(Value::as_str),
                                side,
                                signed_quantity,
                                adl_snapshot.observed_at_ns,
                                "REST /api/v3/position/adlRank",
                            )
                        {
                            risk_metrics.push(metric);
                        }
                        let normalized = position(
                            request,
                            instrument,
                            side,
                            signed_quantity.abs(),
                            optional_decimal(row, "openPriceAvg")
                                .or_else(|| optional_decimal(row, "avgPrice")),
                            risk_metrics
                                .iter()
                                .find(|metric| {
                                    metric.kind == arb_domain::RiskMetricKind::LiquidationPrice
                                })
                                .and_then(|metric| metric.value),
                            optional_decimal(row, "leverage"),
                            risk_metrics,
                            row.get("uTime")
                                .or_else(|| row.get("updatedTime"))
                                .and_then(Value::as_str)
                                .and_then(|value| value.parse().ok()),
                            observed_at_ns,
                            position_source,
                        );
                        positions.push(
                            if side == PositionSide::OneWay
                                && match account_mode {
                                    BitgetAccountMode::Classic => {
                                        protocol::classic_has_explicit_one_way_mode(row)
                                    }
                                    BitgetAccountMode::Unified => {
                                        protocol::uta_has_explicit_one_way_mode(row)
                                    }
                                }
                            {
                                normalized.with_net_quantity(signed_quantity)
                            } else {
                                normalized
                            },
                        );
                    }
                }
            }
        }
        let mut risks = arb_domain::account_risks(
            &request.account,
            markets.iter().copied(),
            None,
            observed_at_ns,
            "Bitget futures account risk unavailable in arbitern",
        );
        for risk in &mut risks {
            risk.risk_metrics.clone_from(&account_risk_metrics);
        }
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: markets.into_iter().collect(),
            positions,
            balances,
            risks,
            observed_at_ns,
            source: "Bitget signed REST account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for BitgetFuturesAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        let account_mode = self.account_mode().await?;
        let market_type = request
            .instruments
            .first()
            .map_or(MarketType::UsdmFutures, |item| item.key.market_type);
        crate::account::shared::account_stream::run(
            self.rest.credentials(),
            account_mode,
            market_type,
            request,
            sink,
            shutdown,
        )
        .await
    }
}

fn validate_request(request: &AccountSnapshotRequest) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Bitget {
        return Err(AccountDataError::InvalidRequest(
            "Bitget account Adapter received another venue".into(),
        ));
    }
    if request
        .instruments
        .iter()
        .any(|instrument| !is_futures_market(instrument.key.market_type))
    {
        return Err(AccountDataError::InvalidRequest(
            "Bitget futures account Adapter only accepts swap and USDT-futures instruments".into(),
        ));
    }
    Ok(())
}

const fn is_futures_market(market_type: MarketType) -> bool {
    matches!(
        market_type,
        MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
    )
}

fn data_rows(value: &Value) -> Result<&Vec<Value>, AccountDataError> {
    value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountDataError::Transport("Bitget response has no data array".into()))
}

fn data_list_rows(value: &Value) -> Result<&[Value], AccountDataError> {
    match value.pointer("/data/list") {
        Some(Value::Array(rows)) => Ok(rows),
        Some(Value::Null) => Ok(&[]),
        _ => Err(AccountDataError::Transport(
            "Bitget UTA positions has no list array or null empty-set marker".into(),
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn position(
    request: &AccountSnapshotRequest,
    instrument: &arb_domain::AccountInstrument,
    side: PositionSide,
    quantity: Decimal,
    entry_price: Option<Decimal>,
    liquidation_price: Option<Decimal>,
    leverage: Option<Decimal>,
    risk_metrics: Vec<RiskMetric>,
    source_version: Option<u64>,
    observed_at_ns: i64,
    source: &str,
) -> AccountPosition {
    AccountPosition {
        net_side: None,
        key: PositionKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            side,
        },
        quantity,
        entry_price,
        liquidation_price,
        leverage,
        risk_metrics,
        source_version,
        observed_at_ns,
        source: source.into(),
    }
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| AccountDataError::Transport(format!("missing Bitget field {field}")))
}

fn optional_decimal(value: &Value, field: &str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
        .filter(|value| *value != Decimal::ZERO)
}

fn unix_nanos() -> Result<i64, AccountDataError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AccountDataError::Transport("system clock before Unix epoch".into()))?
        .as_nanos();
    i64::try_from(nanos)
        .map_err(|_| AccountDataError::Transport("system clock is out of range".into()))
}

fn request_time_ns(value: &Value, fallback: i64) -> i64 {
    value
        .get("requestTime")
        .and_then(Value::as_u64)
        .map_or(fallback, |millis| {
            i64::try_from(millis.saturating_mul(1_000_000)).unwrap_or(i64::MAX)
        })
}

fn position_instruments_from_rows(rows: &[Value]) -> Result<Vec<String>, AccountDataError> {
    let mut instruments = HashSet::new();
    for row in rows {
        let instrument = text(row, "symbol")?;
        if instrument.trim().is_empty() {
            return Err(AccountDataError::Transport(
                "Bitget position has an empty symbol".into(),
            ));
        }
        let quantity = protocol::required_position_quantity(row, "total")?;
        if !quantity.is_zero() {
            instruments.insert(instrument.to_owned());
        }
    }
    let mut instruments = instruments.into_iter().collect::<Vec<_>>();
    instruments.sort_unstable();
    Ok(instruments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope};

    #[test]
    fn rejects_spot_account_requests_before_network_io() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bitget,
                account_id: "test".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: None,
            }],
        };
        assert!(matches!(
            validate_request(&request),
            Err(AccountDataError::InvalidRequest(_))
        ));
    }

    #[test]
    fn reads_uta_positions_from_the_nested_list() {
        let value = serde_json::json!({
            "data": {"list": [{"symbol": "BTCUSDT", "posSide": "long", "total": "1"}]}
        });
        let rows = data_list_rows(&value).unwrap();
        assert_eq!(text(&rows[0], "symbol").unwrap(), "BTCUSDT");
        assert_eq!(
            crate::shared::private::required_decimal(&rows[0], &["total"]).unwrap(),
            Decimal::ONE
        );
    }

    #[test]
    fn treats_uta_null_position_list_as_empty_like_arbitern() {
        let value = serde_json::json!({"data": {"list": null}});

        assert!(data_list_rows(&value).unwrap().is_empty());
    }

    #[test]
    fn position_instruments_keeps_only_nonzero_symbols_and_rejects_bad_rows() {
        let rows = [
            serde_json::json!({"symbol":"ETHUSDT", "total":"0"}),
            serde_json::json!({"symbol":"BTCUSDT", "total":"2"}),
            serde_json::json!({"symbol":"BTCUSDT", "total":"-1"}),
        ];
        assert_eq!(
            position_instruments_from_rows(&rows).unwrap(),
            vec!["BTCUSDT"]
        );
        assert!(
            position_instruments_from_rows(&[serde_json::json!({
                "symbol":"BTCUSDT"
            })])
            .is_err()
        );
        assert!(
            position_instruments_from_rows(&[serde_json::json!({
                "symbol":"", "total":"1"
            })])
            .is_err()
        );
    }

    #[test]
    fn uta_one_way_position_preserves_short_direction_and_magnitude() {
        let short = serde_json::json!({
            "holdMode":"one_way_mode", "posSide":"short", "total":"-2"
        });
        assert_eq!(protocol::uta_position_side(&short), PositionSide::OneWay);
        assert_eq!(
            protocol::signed_uta_quantity(
                crate::shared::private::required_decimal(&short, &["total"]).unwrap(),
                &short
            ),
            Decimal::from(-2)
        );

        let long = serde_json::json!({
            "holdMode":"one_way_mode", "posSide":"long", "total":"2"
        });
        assert_eq!(protocol::uta_position_side(&long), PositionSide::OneWay);
        assert_eq!(
            protocol::signed_uta_quantity(
                crate::shared::private::required_decimal(&long, &["total"]).unwrap(),
                &long
            ),
            Decimal::from(2)
        );

        let zero = serde_json::json!({
            "holdMode":"one_way_mode", "posSide":"long", "total":"0"
        });
        assert_eq!(
            protocol::signed_uta_quantity(
                crate::shared::private::required_decimal(&zero, &["total"]).unwrap(),
                &zero
            ),
            Decimal::ZERO
        );

        let net = serde_json::json!({
            "holdMode":"one_way_mode", "posSide":"net", "total":"-2"
        });
        assert_eq!(protocol::uta_position_side(&net), PositionSide::OneWay);
        assert_eq!(
            protocol::signed_uta_quantity(
                crate::shared::private::required_decimal(&net, &["total"]).unwrap(),
                &net
            ),
            Decimal::from(-2)
        );
        assert!(protocol::uta_has_explicit_one_way_mode(&net));

        let missing_mode = serde_json::json!({"posSide":"short", "total":"-2"});
        assert_eq!(
            protocol::uta_position_side(&missing_mode),
            PositionSide::Short
        );
        assert!(!protocol::uta_has_explicit_one_way_mode(&missing_mode));

        let unknown_mode = serde_json::json!({
            "holdMode":"unexpected_mode", "posSide":"long", "total":"2"
        });
        assert_eq!(
            protocol::uta_position_side(&unknown_mode),
            PositionSide::Long
        );
    }
}
