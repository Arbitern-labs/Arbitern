//! 读取 Gate Spot 账户 REST 余额快照，并复用 Gate 私有 WebSocket 输出账户事件。
//! 输入凭据和 Spot 账户请求，输出统一余额、现金头寸、风险以及可取消的账户事件流。
//! 本模块不提交订单、不消费公共行情，也不负责账户运行时重连策略。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    account::shared::account::{
        account_equity_to_maintenance_metric, first_optional_decimal, parse_gate_cash,
    },
    shared::private::{GateCredentials, GatePrivateRestError, private_client, signed_request},
};
use arb_domain::{
    AccountBalance, AccountPosition, AccountSnapshot, AccountSnapshotRequest, MarketType, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct GateSpotAccountAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
}

impl GateSpotAccountAdapter {
    /// Builds a read-only Gate Spot account client.
    pub fn new(credentials: GateCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_account)?,
            credentials,
        })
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
}

#[async_trait]
impl AccountSnapshotPort for GateSpotAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request.account.venue != Venue::Gate
            || request
                .instruments
                .iter()
                .any(|instrument| instrument.key.market_type != MarketType::Spot)
        {
            return Err(AccountDataError::InvalidRequest(
                "Gate Spot account Adapter only implements Gate spot".into(),
            ));
        }
        let observed_at_ns = unix_nanos()?;
        let unified_mode = self.get("/unified/unified_mode").await?;
        let mode = unified_mode.get("mode").and_then(Value::as_str);
        let uses_unified_risk = matches!(mode, Some("multi_currency" | "portfolio"));
        let mut positions = Vec::<AccountPosition>::new();
        let mut balances = Vec::<AccountBalance>::new();
        parse_gate_cash(
            &self.get("/spot/accounts").await?,
            request,
            MarketType::Spot,
            observed_at_ns,
            &mut positions,
            &mut balances,
        )?;
        let (liquidation_probability, account_metrics) = if uses_unified_risk {
            let unified_account = self.get("/unified/accounts").await?;
            (
                arb_domain::reciprocal_probability(
                    rust_decimal::Decimal::ONE,
                    first_optional_decimal(&unified_account, &["total_maintenance_margin_rate"]),
                ),
                account_equity_to_maintenance_metric(
                    &unified_account,
                    "total_maintenance_margin_rate",
                    observed_at_ns,
                    "Gate REST /unified/accounts total_maintenance_margin_rate",
                ),
            )
        } else {
            (None, Vec::new())
        };
        let mut risks = arb_domain::account_risks(
            &request.account,
            [MarketType::Spot],
            liquidation_probability,
            observed_at_ns,
            "Gate signed REST spot account snapshot",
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
            covered_balance_markets: vec![MarketType::Spot],
            positions,
            balances,
            risks,
            observed_at_ns,
            source: "Gate signed REST spot account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for GateSpotAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        crate::account::shared::account_stream::run(
            &self.credentials,
            crate::account::shared::account_stream::StreamPlane::Gate,
            MarketType::Spot,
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
