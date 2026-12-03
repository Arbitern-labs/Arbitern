//! 在 Bybit 账户域实现 Spot 账户快照和可取消的私有事件流。
//! 将签名 REST 与 V5 流载荷转换为 Spot 请求对应的统一余额、仓位、订单和成交；钱包仓位是
//! 不带净仓方向的现金事实。
//! Spot 订单执行、公开行情轮询和 Futures/Cross Margin 账户行为不属于本模块。
use crate::account::shared::protocol;
use crate::shared::private::{BybitCredentials, BybitPrivateRest, BybitPrivateRestError};
use arb_domain::{
    AccountBalance, AccountPosition, AccountSnapshot, AccountSnapshotRequest, BalanceKey,
    MarketType, PositionKey, PositionSide, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct BybitSpotAccountAdapter {
    rest: BybitPrivateRest,
}

impl BybitSpotAccountAdapter {
    /// Builds a Bybit spot account snapshot Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: BybitCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            rest: BybitPrivateRest::new(credentials)
                .map_err(BybitPrivateRestError::into_account)?,
        })
    }

    async fn get(&self, path: &str, query: &str) -> Result<Value, AccountDataError> {
        self.rest
            .signed_get(path, query)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit account rejection"))
            .map_err(BybitPrivateRestError::into_account)
    }
}

#[allow(clippy::too_many_lines)]
#[async_trait]
impl AccountSnapshotPort for BybitSpotAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_request(request)?;
        let observed_at_ns = unix_nanos()?;
        let wallet = self
            .get("/v5/account/wallet-balance", "accountType=UNIFIED")
            .await?;
        let coins = wallet
            .pointer("/result/list/0/coin")
            .and_then(Value::as_array)
            .ok_or_else(|| AccountDataError::Transport("Bybit wallet has no coin list".into()))?;
        let mut balances = Vec::new();
        for row in coins {
            let total = crate::shared::private::required_decimal(row, "walletBalance")?;
            let available = optional_decimal(row, "availableToWithdraw").unwrap_or(total);
            balances.push(AccountBalance {
                key: BalanceKey {
                    account: request.account.clone(),
                    market_type: MarketType::Spot,
                    asset: text(row, "coin")?.into(),
                },
                total,
                available,
                source_version: wallet.get("time").and_then(Value::as_u64),
                observed_at_ns,
                source: "REST /v5/account/wallet-balance".into(),
            });
        }
        let mut positions = Vec::new();
        for instrument in &request.instruments {
            let quantity = coins
                .iter()
                .find(|row| row.get("coin").and_then(Value::as_str) == Some(&instrument.base_asset))
                .map(|row| crate::shared::private::required_decimal(row, "walletBalance"))
                .transpose()?
                // An omitted coin row represents no holdings in the snapshot.
                .unwrap_or(Decimal::ZERO);
            positions.push(position(
                request,
                instrument,
                PositionSide::OneWay,
                quantity,
                None,
                None,
                None,
                wallet.get("time").and_then(Value::as_u64),
                observed_at_ns,
                "REST /v5/account/wallet-balance",
            ));
        }
        let mut risks = arb_domain::account_risks(
            &request.account,
            [MarketType::Spot],
            arb_domain::clamp_probability(
                wallet
                    .pointer("/result/list/0")
                    .and_then(|row| optional_decimal(row, "accountMMRate")),
            ),
            observed_at_ns,
            "Bybit REST accountMMRate",
        );
        let wallet_metrics = protocol::account_risk_metrics(
            wallet.pointer("/result/list/0"),
            observed_at_ns,
            "Bybit REST /v5/account/wallet-balance",
        );
        for risk in &mut risks {
            risk.risk_metrics.clone_from(&wallet_metrics);
        }
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: vec![MarketType::Spot],
            positions,
            balances,
            risks,
            observed_at_ns,
            source: "Bybit signed REST account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for BybitSpotAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        crate::account::shared::account_stream::run(
            self.rest.credentials(),
            MarketType::Spot,
            request,
            sink,
            shutdown,
        )
        .await
    }
}

fn validate_request(request: &AccountSnapshotRequest) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Bybit {
        return Err(AccountDataError::InvalidRequest(
            "Bybit account Adapter received another venue".into(),
        ));
    }
    if request
        .instruments
        .iter()
        .any(|instrument| instrument.key.market_type != MarketType::Spot)
    {
        return Err(AccountDataError::InvalidRequest(
            "Bybit spot account Adapter only accepts Spot instruments".into(),
        ));
    }
    Ok(())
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
    source_version: Option<u64>,
    observed_at_ns: i64,
    source: &str,
) -> AccountPosition {
    AccountPosition {
        key: PositionKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            side,
        },
        risk_metrics: Vec::new(),
        net_side: None,
        quantity,
        entry_price,
        liquidation_price,
        leverage,
        source_version,
        observed_at_ns,
        source: source.into(),
    }
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| AccountDataError::Transport(format!("missing Bybit field {field}")))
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
                venue: Venue::Bybit,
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
}
