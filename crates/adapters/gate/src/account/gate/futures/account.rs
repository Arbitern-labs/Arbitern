//! 实现 Gate USDT Futures/Swap 账户 REST 快照与私有 WebSocket 事件流。
//! 输入凭据、市场类型、合约规格和账户请求，输出余额、持仓、风险与统一账户事件；单向合约 `size` 乘以 catalog multiplier 后保留 `OneWay` 净方向，双向 `mode` 保留 Long/Short，直到取消。
//! 合约账户尚未激活（Gate `USER_NOT_FOUND`）时快照为零余额、无持仓。
//! 本模块不提交订单、不采集公共行情；订单逻辑位于 `execution::gate::futures` 模块。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    account::shared::account::{
        account_equity_to_maintenance_metric, array_or_data, first_optional_decimal,
        first_required_decimal, first_u64, position, position_side,
    },
    shared::private::{
        GateContractSpec, GateCredentials, GatePrivateRestError, futures_account_inactive,
        private_client, signed_request,
    },
};
use arb_domain::{
    AccountBalance, AccountPosition, AccountSnapshot, AccountSnapshotRequest, BalanceKey,
    MarketType, PositionSide, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct GateFuturesAccountAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
    contracts: HashMap<String, Decimal>,
    expected_market_type: MarketType,
}

impl GateFuturesAccountAdapter {
    /// Builds a read-only Gate USDT Futures account client.
    pub fn new(credentials: GateCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_account)?,
            credentials,
            contracts: HashMap::new(),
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

    #[must_use]
    pub fn with_contracts(mut self, contracts: impl IntoIterator<Item = GateContractSpec>) -> Self {
        self.contracts = contracts
            .into_iter()
            .map(|spec| (spec.instrument, spec.quanto_multiplier))
            .collect();
        self
    }

    async fn get(&self, path: &str) -> Result<Value, AccountDataError> {
        let response = signed_request(
            &self.client,
            &self.credentials,
            reqwest::Method::GET,
            path,
            "",
            "",
            &[("X-Gate-Size-Decimal", "1")],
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

    /// 合约账户尚未激活时返回 `None`（余额与持仓都为零），其他拒绝照常返回错误。
    async fn get_unless_inactive(&self, path: &str) -> Result<Option<Value>, AccountDataError> {
        match self.get(path).await {
            Err(error) if futures_account_inactive(&error) => Ok(None),
            other => other.map(Some),
        }
    }

    pub(crate) async fn fetch_position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        let Some(value) = self.get_unless_inactive("/futures/usdt/positions").await? else {
            return Ok(Vec::new());
        };
        let rows = array_or_data(&value)?;
        position_instruments_from_rows(rows)
    }
}

#[async_trait]
impl AccountSnapshotPort for GateFuturesAccountAdapter {
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        self.fetch_position_instruments().await
    }

    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request.account.venue != Venue::Gate
            || request
                .instruments
                .iter()
                .any(|instrument| instrument.key.market_type != self.expected_market_type)
        {
            return Err(AccountDataError::InvalidRequest(
                "Gate Futures account Adapter only implements Gate futures".into(),
            ));
        }
        let observed_at_ns = unix_nanos()?;
        // 未激活的合约账户：持仓为空，余额与可用保证金按 0 记录，账户保持同步而不是报错。
        let position_value = self
            .get_unless_inactive("/futures/usdt/positions")
            .await?
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let account_value = self
            .get_unless_inactive("/futures/usdt/accounts")
            .await?
            .unwrap_or_else(|| serde_json::json!({"total": "0", "available": "0"}));
        let (liquidation_probability, mut account_metrics) = if first_u64(
            &account_value,
            &["margin_mode"],
        )
        .is_some_and(|mode| matches!(mode, 1 | 2))
        {
            let unified_account = self.get("/unified/accounts").await?;
            let mut metrics = account_equity_to_maintenance_metric(
                &unified_account,
                "total_maintenance_margin_rate",
                observed_at_ns,
                "Gate REST /unified/accounts total_maintenance_margin_rate",
            );
            metrics.push(arb_domain::RiskMetric::available_margin(
                first_optional_decimal(&unified_account, &["total_available_margin"]),
                "USD",
                observed_at_ns,
                "Gate REST /unified/accounts total_available_margin",
            ));
            (
                arb_domain::reciprocal_probability(
                    Decimal::ONE,
                    first_optional_decimal(&unified_account, &["total_maintenance_margin_rate"]),
                ),
                metrics,
            )
        } else {
            (None, Vec::new())
        };
        if account_metrics.is_empty() {
            account_metrics.push(arb_domain::RiskMetric::available_margin(
                first_optional_decimal(&account_value, &["available"]),
                "USDT",
                observed_at_ns,
                "Gate REST /futures/usdt/accounts available",
            ));
        }
        let position_rows = array_or_data(&position_value)?;
        let positions = parse_positions(request, position_rows, &self.contracts, observed_at_ns)?;
        let balances = vec![AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type: self.expected_market_type,
                asset: "USDT".into(),
            },
            total: first_required_decimal(&account_value, &["total", "total_balance"])?,
            available: first_required_decimal(&account_value, &["available"])?,
            source_version: first_u64(&account_value, &["update_time"]),
            observed_at_ns,
            source: "REST /futures/usdt/accounts".into(),
        }];
        let mut risks = arb_domain::account_risks(
            &request.account,
            [self.expected_market_type],
            liquidation_probability,
            observed_at_ns,
            "Gate signed REST futures account snapshot",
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
            source: "Gate signed REST futures account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for GateFuturesAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        crate::account::shared::account_stream::run_futures(
            &self.credentials,
            self.expected_market_type,
            request,
            sink,
            shutdown,
            &self.contracts,
        )
        .await
    }
}

fn parse_positions(
    request: &AccountSnapshotRequest,
    rows: &[Value],
    contracts: &HashMap<String, Decimal>,
    observed_at_ns: i64,
) -> Result<Vec<AccountPosition>, AccountDataError> {
    let mut positions = Vec::new();
    for instrument in &request.instruments {
        let multiplier = contract_multiplier(contracts, &instrument.key.instrument)?;
        let mut found = false;
        for row in rows.iter().filter(|row| {
            row.get("contract").and_then(Value::as_str) == Some(instrument.key.instrument.as_str())
        }) {
            found = true;
            let raw = first_required_decimal(row, &["size"])?;
            let signed_quantity = raw * multiplier;
            let side = position_side(row);
            let normalized = position(
                request,
                instrument,
                side,
                signed_quantity.abs(),
                first_optional_decimal(row, &["entry_price"]),
                first_optional_decimal(row, &["liq_price"]),
                first_optional_decimal(row, &["leverage"]),
                first_u64(row, &["update_time"]),
                observed_at_ns,
                "REST /futures/usdt/positions",
            );
            positions.push(if side == PositionSide::OneWay {
                normalized.with_net_quantity(signed_quantity)
            } else {
                normalized
            });
        }
        if !found {
            positions.push(
                position(
                    request,
                    instrument,
                    PositionSide::OneWay,
                    Decimal::ZERO,
                    None,
                    None,
                    None,
                    None,
                    observed_at_ns,
                    "REST /futures/usdt/positions",
                )
                .with_net_quantity(Decimal::ZERO),
            );
        }
    }
    Ok(positions)
}

fn contract_multiplier(
    contracts: &HashMap<String, Decimal>,
    instrument: &str,
) -> Result<Decimal, AccountDataError> {
    contracts.get(instrument).copied().ok_or_else(|| {
        AccountDataError::InvalidRequest(format!(
            "Gate derivative instrument {instrument} has no catalog quanto multiplier"
        ))
    })
}

fn position_instruments_from_rows(rows: &[Value]) -> Result<Vec<String>, AccountDataError> {
    let mut instruments = HashSet::new();
    for row in rows {
        let instrument = crate::account::shared::account::first_text(row, &["contract"])?;
        if instrument.trim().is_empty() {
            return Err(AccountDataError::Transport(
                "Gate Futures position has an empty contract".into(),
            ));
        }
        let size = first_required_decimal(row, &["size"])?;
        if !size.is_zero() {
            instruments.insert(instrument.to_owned());
        }
    }
    let mut instruments = instruments.into_iter().collect::<Vec<_>>();
    instruments.sort_unstable();
    Ok(instruments)
}

fn rejected(status: u16, value: &Value) -> AccountDataError {
    AccountDataError::Rejected {
        status,
        code: value
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("gate_error")
            .into(),
        message: value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Gate account rejection")
            .into(),
    }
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
    use arb_domain::{
        AccountInstrument, AccountInstrumentKey, AccountScope, RiskMetricKind, Venue,
    };
    use serde_json::json;

    #[test]
    fn derivative_multiplier_must_come_from_catalog() {
        assert!(contract_multiplier(&HashMap::new(), "BTC_USDT").is_err());
    }

    fn futures_request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Gate,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Futures,
                    instrument: "BTC_USDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        }
    }

    #[test]
    fn rest_keeps_both_gate_hedge_rows_for_one_instrument() {
        let rows = [
            json!({"contract":"BTC_USDT", "mode":"dual_long", "size":"2"}),
            json!({"contract":"BTC_USDT", "mode":"dual_short", "size":"3"}),
        ];
        let positions = parse_positions(
            &futures_request(),
            &rows,
            &HashMap::from([(String::from("BTC_USDT"), Decimal::ONE)]),
            7,
        )
        .unwrap();

        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].key.side, PositionSide::Long);
        assert_eq!(positions[1].key.side, PositionSide::Short);
        assert_eq!(positions[0].quantity, Decimal::from(2));
        assert_eq!(positions[1].quantity, Decimal::from(3));
        assert_eq!(positions[0].net_side, None);
        assert_eq!(positions[1].net_side, None);
    }

    #[test]
    fn rest_requires_size_but_accepts_a_valid_zero() {
        let contracts = HashMap::from([(String::from("BTC_USDT"), Decimal::ONE)]);
        let request = futures_request();
        let zero = parse_positions(
            &request,
            &[json!({"contract":"BTC_USDT", "mode":"dual_long", "size":"0"})],
            &contracts,
            7,
        )
        .unwrap();
        assert_eq!(zero[0].quantity, Decimal::ZERO);

        assert!(
            parse_positions(
                &request,
                &[json!({"contract":"BTC_USDT", "mode":"dual_long"})],
                &contracts,
                7,
            )
            .is_err()
        );
    }

    #[test]
    fn native_available_margin_keeps_gate_currency_and_value() {
        let account = json!({"available": "12.5"});
        let metric = arb_domain::RiskMetric::available_margin(
            first_optional_decimal(&account, &["available"]),
            "USDT",
            7,
            "fixture",
        );

        assert_eq!(metric.kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metric.value, Some(Decimal::new(125, 1)));
        assert_eq!(metric.currency.as_deref(), Some("USDT"));
    }

    #[test]
    fn native_unified_available_margin_keeps_usd_currency_and_value() {
        let account = json!({"total_available_margin": "8.25"});
        let metric = arb_domain::RiskMetric::available_margin(
            first_optional_decimal(&account, &["total_available_margin"]),
            "USD",
            7,
            "fixture",
        );

        assert_eq!(metric.kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metric.value, Some(Decimal::new(825, 2)));
        assert_eq!(metric.currency.as_deref(), Some("USD"));
    }

    #[test]
    fn position_instruments_keeps_only_nonzero_contracts_and_rejects_bad_rows() {
        let rows = [
            json!({"contract":"ETH_USDT", "size":"0"}),
            json!({"contract":"BTC_USDT", "size":"2"}),
            json!({"contract":"BTC_USDT", "size":"-1"}),
        ];
        assert_eq!(
            position_instruments_from_rows(&rows).unwrap(),
            vec!["BTC_USDT"]
        );
        assert!(position_instruments_from_rows(&[json!({"contract":"BTC_USDT"})]).is_err());
        assert!(position_instruments_from_rows(&[json!({"contract":"", "size":"1"})]).is_err());
    }
}
