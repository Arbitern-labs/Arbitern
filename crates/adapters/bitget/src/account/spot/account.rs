//! 在 Bitget 账户域实现 Spot 账户快照和私有事件流接入。
//! 将签名 REST 响应与可取消事件转换为 Spot 请求对应的统一余额、仓位、订单和成交。
//! Spot 订单执行、公开行情轮询和 Futures 账户行为不属于本模块。
use crate::account::shared::protocol;
use crate::diagnostics::account::{BitgetAccountMode, BitgetConnectionDiagnosticsAdapter};
use crate::shared::private::{BitgetCredentials, BitgetPrivateRest, BitgetPrivateRestError};
use arb_domain::{
    AccountBalance, AccountPosition, AccountSnapshot, AccountSnapshotRequest, BalanceKey,
    MarketType, PositionKey, PositionSide, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct BitgetSpotAccountAdapter {
    rest: BitgetPrivateRest,
    account_mode: Arc<OnceCell<BitgetAccountMode>>,
}

impl BitgetSpotAccountAdapter {
    /// Builds a Bitget spot-account snapshot Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: BitgetCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            rest: BitgetPrivateRest::new(credentials)
                .map_err(BitgetPrivateRestError::into_account)?,
            account_mode: Arc::new(OnceCell::new()),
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
}

#[allow(clippy::too_many_lines)]
#[async_trait]
impl AccountSnapshotPort for BitgetSpotAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_request(request)?;
        // Spot balances are product-scoped account facts and remain available before any
        // instrument is watched. Keep the balance coverage explicit so the initial account
        // snapshot can start independently from market metadata.
        let markets = HashSet::from([MarketType::Spot]);
        let observed_at_ns = unix_nanos()?;
        let mut balances = Vec::new();
        let mut positions = Vec::new();
        let mut liquidation_probability = None;
        let mut account_risk_metrics = Vec::new();
        if markets.contains(&MarketType::Spot) {
            let account_mode = self.account_mode().await?;
            let (value, source) = match account_mode {
                BitgetAccountMode::Classic => (
                    self.get("/api/v2/spot/account/assets", "").await?,
                    "REST /api/v2/spot/account/assets",
                ),
                BitgetAccountMode::Unified => (
                    self.get("/api/v3/account/assets", "").await?,
                    "REST /api/v3/account/assets",
                ),
            };
            let rows = match account_mode {
                BitgetAccountMode::Classic => data_rows(&value)?,
                BitgetAccountMode::Unified => {
                    liquidation_probability = arb_domain::clamp_probability(
                        value
                            .get("data")
                            .and_then(|row| optional_decimal(row, "mgnRatio")),
                    );
                    account_risk_metrics = value
                        .pointer("/data")
                        .map(|row| protocol::uta_account_risk_metrics(row, observed_at_ns, source))
                        .unwrap_or_default();
                    data_asset_rows(&value)?
                }
            };
            for row in rows {
                let (total, available) = match account_mode {
                    BitgetAccountMode::Classic => {
                        let available =
                            crate::shared::private::required_decimal(row, &["available"])?;
                        let frozen = crate::shared::private::required_decimal(row, &["frozen"])?;
                        let locked = crate::shared::private::required_decimal(row, &["locked"])?;
                        (available + frozen + locked, available)
                    }
                    BitgetAccountMode::Unified => {
                        let balance = crate::shared::private::required_decimal(row, &["balance"])?;
                        // Debt is applicable only to margin orders.
                        let debt = crate::shared::private::optional_decimal(row, &["debt"])?
                            .unwrap_or(Decimal::ZERO);
                        let net = balance - debt;
                        (net, net)
                    }
                };
                balances.push(AccountBalance {
                    key: BalanceKey {
                        account: request.account.clone(),
                        market_type: MarketType::Spot,
                        asset: text(row, "coin")?.into(),
                    },
                    total,
                    available,
                    source_version: value.get("requestTime").and_then(Value::as_u64),
                    observed_at_ns,
                    source: source.into(),
                });
            }
            for instrument in request
                .instruments
                .iter()
                .filter(|instrument| instrument.key.market_type == MarketType::Spot)
            {
                let quantity = balances
                    .iter()
                    .find(|balance| {
                        balance.key.market_type == MarketType::Spot
                            && balance
                                .key
                                .asset
                                .eq_ignore_ascii_case(&instrument.base_asset)
                    })
                    .map_or(Decimal::ZERO, |balance| balance.total);
                positions.push(position(
                    request,
                    instrument,
                    PositionSide::OneWay,
                    quantity,
                    None,
                    None,
                    None,
                    Vec::new(),
                    value.get("requestTime").and_then(Value::as_u64),
                    observed_at_ns,
                    source,
                ));
            }
        }
        let mut risks = arb_domain::account_risks(
            &request.account,
            markets.iter().copied(),
            liquidation_probability,
            observed_at_ns,
            "Bitget Spot arbitern account mgnRatio",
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
impl AccountEventStreamPort for BitgetSpotAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        let account_mode = self.account_mode().await?;
        crate::account::shared::account_stream::run(
            self.rest.credentials(),
            account_mode,
            MarketType::Spot,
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
        .any(|instrument| instrument.key.market_type != MarketType::Spot)
    {
        return Err(AccountDataError::InvalidRequest(
            "Bitget spot account Adapter only accepts Spot instruments".into(),
        ));
    }
    Ok(())
}

fn data_rows(value: &Value) -> Result<&Vec<Value>, AccountDataError> {
    value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountDataError::Transport("Bitget response has no data array".into()))
}

fn data_asset_rows(value: &Value) -> Result<&Vec<Value>, AccountDataError> {
    value
        .pointer("/data/assets")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountDataError::Transport("Bitget UTA assets has no assets array".into()))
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
    risk_metrics: Vec<arb_domain::RiskMetric>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope};

    #[test]
    fn rejects_futures_account_requests_before_network_io() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bitget,
                account_id: "test".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Futures,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        };
        assert!(matches!(
            validate_request(&request),
            Err(AccountDataError::InvalidRequest(_))
        ));
    }

    #[test]
    fn accepts_empty_spot_scope_for_product_balance_snapshot() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bitget,
                account_id: "test".into(),
            },
            instruments: Vec::new(),
        };

        assert!(validate_request(&request).is_ok());
    }

    #[test]
    fn reads_uta_assets_from_the_nested_assets_array() {
        let value = serde_json::json!({
            "data": {"assets": [{"coin": "BTC", "balance": "2", "debt": "0.5"}]}
        });
        let rows = data_asset_rows(&value).unwrap();
        assert_eq!(text(&rows[0], "coin").unwrap(), "BTC");
        assert_eq!(
            crate::shared::private::required_decimal(&rows[0], &["balance"]).unwrap()
                - crate::shared::private::required_decimal(&rows[0], &["debt"]).unwrap(),
            Decimal::new(15, 1)
        );
    }
}
