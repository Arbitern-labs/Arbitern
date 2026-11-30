//! 读取 Gate 经典 `CrossMargin` REST 账户快照，并复用 Gate 私有 WS 发送账户事件。
//! 输入凭据和 `CrossMargin` 账户请求，输出统一余额/现金头寸/风险信息及可取消的事件流。
//! 本模块不提交订单、不处理公共行情，也不承担跨市场账户编排。
//!

#![allow(clippy::missing_errors_doc)]

use crate::{
    account::shared::account::parse_gate_margin,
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
pub struct GateCrossMarginAccountAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
}

impl GateCrossMarginAccountAdapter {
    pub fn new(credentials: GateCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_account)?,
            credentials,
        })
    }

    async fn get(&self) -> Result<Value, AccountDataError> {
        let path = "/margin/accounts";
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
impl AccountSnapshotPort for GateCrossMarginAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request.account.venue != Venue::Gate
            || request
                .instruments
                .iter()
                .any(|instrument| instrument.key.market_type != MarketType::CrossMargin)
        {
            return Err(AccountDataError::InvalidRequest(
                "Gate CrossMargin account Adapter only implements Gate cross margin".into(),
            ));
        }
        let observed_at_ns = unix_nanos()?;
        let mut positions = Vec::<AccountPosition>::new();
        let mut balances = Vec::<AccountBalance>::new();
        parse_gate_margin(
            &self.get().await?,
            request,
            observed_at_ns,
            &mut positions,
            &mut balances,
        )?;
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: vec![MarketType::CrossMargin],
            positions,
            balances,
            risks: arb_domain::account_risks(
                &request.account,
                [MarketType::CrossMargin],
                None,
                observed_at_ns,
                "Gate signed REST cross-margin account snapshot",
            ),
            observed_at_ns,
            source: "Gate signed REST cross-margin account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for GateCrossMarginAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        crate::account::shared::account_stream::run(
            &self.credentials,
            crate::account::shared::account_stream::StreamPlane::Gate,
            MarketType::CrossMargin,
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
