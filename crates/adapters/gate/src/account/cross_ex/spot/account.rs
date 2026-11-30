//! 读取 Gate `CrossEx` Spot 账户资产并把公共私有 WS 事件交给账户事件 sink。
//! 输入 `CrossEx` 凭据和 Spot/`CrossMargin` 账户请求，输出统一现金余额、资产头寸和可取消事件流。
//! 本模块不执行订单、不处理公共行情，也不参与 `CrossEx` 路由表重建。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    account::shared::account::{
        account_equity_to_maintenance_metric, first_optional_decimal, parse_cross_spot_assets,
    },
    shared::private::{GateCredentials, GatePrivateRestError, private_client, signed_request},
};
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType, Venue};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct GateCrossExSpotAccountAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
    expected_market_type: MarketType,
}

impl GateCrossExSpotAccountAdapter {
    /// Builds a read-only Gate `CrossEx` Spot account client.
    pub fn new(credentials: GateCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_account)?,
            credentials,
            expected_market_type: MarketType::Spot,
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
}

#[async_trait]
impl AccountSnapshotPort for GateCrossExSpotAccountAdapter {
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
                "Gate CrossEx Spot account Adapter only implements Gate CrossEx spot".into(),
            ));
        }
        let observed_at_ns = unix_nanos()?;
        let account_value = self.get("/crossex/accounts").await?;
        let mut balances = Vec::new();
        let mut positions = Vec::new();
        parse_cross_spot_assets(
            request,
            &account_value,
            observed_at_ns,
            &mut positions,
            &mut balances,
        )?;
        let liquidation_probability = arb_domain::reciprocal_probability(
            rust_decimal::Decimal::ONE,
            first_optional_decimal(&account_value, &["maintenance_margin_rate"]),
        );
        let account_metrics = account_equity_to_maintenance_metric(
            &account_value,
            "maintenance_margin_rate",
            observed_at_ns,
            "Gate CrossEx REST /crossex/accounts maintenance_margin_rate",
        );
        let mut risks = arb_domain::account_risks(
            &request.account,
            [self.expected_market_type],
            liquidation_probability,
            observed_at_ns,
            "Gate CrossEx signed REST spot account snapshot",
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
            source: "Gate CrossEx signed REST spot account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for GateCrossExSpotAccountAdapter {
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

fn unix_nanos() -> Result<i64, AccountDataError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AccountDataError::Transport("system clock before Unix epoch".into()))?
        .as_nanos();
    i64::try_from(nanos)
        .map_err(|_| AccountDataError::Transport("system clock is out of range".into()))
}
