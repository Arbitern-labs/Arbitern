//! 读取 Gate `CrossEx` Futures 账户 REST 快照，并复用公共私有 WS 输出账户事件。
//! 输入 Gate 凭据和指定市场的账户请求，输出统一余额、持仓、风险快照及可取消的事件流；`SINGLE`/`position_qty` 的原生净方向由共享解析器保留。
//! 本模块不提交/查询订单，也不处理公共行情订阅或 `CrossEx` 路由。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    account::shared::account::{
        account_equity_to_maintenance_metric, array_or_data, first_optional_decimal,
        parse_cross_assets, parse_cross_positions,
    },
    shared::private::{GateCredentials, GatePrivateRestError, private_client, signed_request},
};
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType, Venue};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct GateCrossExFuturesAccountAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
    expected_market_type: MarketType,
}

impl GateCrossExFuturesAccountAdapter {
    /// Builds a read-only Gate `CrossEx` Futures account client.
    pub fn new(credentials: GateCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_account)?,
            credentials,
            expected_market_type: MarketType::Futures,
        })
    }

    pub(crate) fn new_for_market_type(
        credentials: GateCredentials,
        market_type: MarketType,
    ) -> Result<Self, AccountDataError> {
        let mut adapter = Self::new(credentials)?;
        adapter.expected_market_type = market_type;
        Ok(adapter)
    }

    async fn get(&self, path: &str) -> Result<Value, AccountDataError> {
        let response = signed_request(
            &self.client,
            &self.credentials,
            reqwest::Method::GET,
            path,
            "",
            "",
            &[],
        )
        .await
        .map_err(GatePrivateRestError::into_account)?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| AccountDataError::Transport(format!("invalid JSON: {error}")))?;
        if !(200..300).contains(&status) {
            return Err(rejected(status, &value));
        }
        Ok(value)
    }

    pub(crate) async fn fetch_position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        let value = self.get("/crossex/positions").await?;
        let rows = array_or_data(&value)?;
        position_instruments_from_rows(rows)
    }
}

#[async_trait]
impl AccountSnapshotPort for GateCrossExFuturesAccountAdapter {
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        self.fetch_position_instruments().await
    }

    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request.account.venue != Venue::GateCrossEx
            || request
                .instruments
                .iter()
                .any(|instrument| instrument.key.market_type != self.expected_market_type)
        {
            return Err(AccountDataError::InvalidRequest(
                "Gate CrossEx Futures account Adapter only implements Gate CrossEx futures".into(),
            ));
        }
        let observed_at_ns = unix_nanos()?;
        let account_value = self.get("/crossex/accounts").await?;
        let position_value = self.get("/crossex/positions").await?;
        let balances = parse_cross_assets(
            request,
            self.expected_market_type,
            &account_value,
            observed_at_ns,
        )?;
        let mut positions = Vec::new();
        parse_cross_positions(
            request,
            self.expected_market_type,
            array_or_data(&position_value)?,
            observed_at_ns,
            &mut positions,
        )?;
        let liquidation_probability = arb_domain::reciprocal_probability(
            rust_decimal::Decimal::ONE,
            first_optional_decimal(&account_value, &["maintenance_margin_rate"]),
        );
        let mut account_metrics = account_equity_to_maintenance_metric(
            &account_value,
            "maintenance_margin_rate",
            observed_at_ns,
            "Gate CrossEx REST /crossex/accounts maintenance_margin_rate",
        );
        account_metrics.push(arb_domain::RiskMetric::available_margin(
            first_optional_decimal(&account_value, &["available_margin"]),
            "USD",
            observed_at_ns,
            "Gate CrossEx /crossex/accounts available_margin",
        ));
        let mut risks = arb_domain::account_risks(
            &request.account,
            [self.expected_market_type],
            liquidation_probability,
            observed_at_ns,
            "Gate CrossEx signed REST futures account snapshot",
        );
        for risk in &mut risks {
            risk.risk_metrics.clone_from(&account_metrics);
        }
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: vec![self.expected_market_type],
            positions,
            balances,
            risks,
            observed_at_ns,
            source: "Gate CrossEx signed REST futures account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for GateCrossExFuturesAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        crate::account::shared::account_stream::run(
            &self.credentials,
            crate::account::shared::account_stream::StreamPlane::CrossEx,
            self.expected_market_type,
            request,
            sink,
            shutdown,
        )
        .await
    }
}

fn rejected(status: u16, value: &Value) -> AccountDataError {
    AccountDataError::Rejected {
        status,
        code: value
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("gate_cross_ex_error")
            .into(),
        message: value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Gate CrossEx account rejection")
            .into(),
    }
}

fn position_instruments_from_rows(rows: &[Value]) -> Result<Vec<String>, AccountDataError> {
    let mut instruments = HashSet::new();
    for row in rows {
        let instrument = crate::account::shared::account::first_text(row, &["symbol"])?;
        if instrument.trim().is_empty() {
            return Err(AccountDataError::Transport(
                "Gate CrossEx position has an empty symbol".into(),
            ));
        }
        let quantity = crate::account::shared::account::first_required_decimal(
            row,
            &["position_qty", "qty", "size", "position_amt"],
        )?;
        if !quantity.is_zero() {
            instruments.insert(instrument.to_owned());
        }
    }
    let mut instruments = instruments.into_iter().collect::<Vec<_>>();
    instruments.sort_unstable();
    Ok(instruments)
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
    use rust_decimal::Decimal;
    use serde_json::json;

    #[test]
    fn position_instruments_prefers_native_quantity_and_rejects_bad_rows() {
        let rows = [
            json!({"symbol":"ETH_USDT", "position_qty":"0"}),
            json!({"symbol":"BTC_USDT", "qty":"2"}),
            json!({"symbol":"BTC_USDT", "position_qty":"-1"}),
        ];
        assert_eq!(
            position_instruments_from_rows(&rows).unwrap(),
            vec!["BTC_USDT"]
        );
        assert!(position_instruments_from_rows(&[json!({"symbol":"BTC_USDT"})]).is_err());
        assert!(position_instruments_from_rows(&[json!({"symbol":"", "qty":"1"})]).is_err());
        assert!(
            position_instruments_from_rows(&[json!({
                "symbol":"BTC_USDT", "position_qty":"bad"
            })])
            .is_err()
        );
    }

    #[test]
    fn native_available_margin_keeps_crossex_usd_currency_and_value() {
        let account = json!({"available_margin": "4.75"});
        let metric = arb_domain::RiskMetric::available_margin(
            first_optional_decimal(&account, &["available_margin"]),
            "USD",
            7,
            "fixture",
        );

        assert_eq!(metric.kind, arb_domain::RiskMetricKind::AvailableMargin);
        assert_eq!(metric.value, Some(Decimal::new(475, 2)));
        assert_eq!(metric.currency.as_deref(), Some("USD"));
    }
}
