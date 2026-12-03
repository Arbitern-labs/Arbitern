//! 读取 Gate Stock 资产与持仓快照，并通过私有 WS 加订单轮询补发账户成交事件。
//! 输入股票账户请求、凭据、事件 sink 和取消令牌，输出统一余额/头寸/成交事件并持续运行到停止。
//! 本模块不提交订单、不负责公共行情订阅；订单接口和股票规则缓存位于 `execution::gate::stock`。
//!

#![allow(clippy::missing_errors_doc)]

use crate::execution::gate::stock::GateStockOrderAdapter;
use crate::{
    account::shared::account::{first_required_decimal, first_u64, position},
    execution::shared::history::map_order_error,
    shared::private::{GateCredentials, GatePrivateRestError, private_client, signed_request},
};
use arb_domain::{
    AccountBalance, AccountEvent, AccountSnapshot, AccountSnapshotRequest, BalanceKey, MarketType,
    PositionSide, TradeFill, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use tokio_util::sync::CancellationToken;

const ORDER_POLL_INTERVAL: Duration = Duration::from_secs(3);
const COMPLETED_ORDER_CAPACITY: usize = 2_000;

/// Gate Stock account snapshot aligned with `arbitern`'s signed stock REST plane.
#[derive(Clone)]
pub struct GateStockAccountAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
}

impl GateStockAccountAdapter {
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
impl AccountSnapshotPort for GateStockAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_request(request)?;
        let assets = self.get("/stock/users/assets").await?;
        if assets.get("user_exists").and_then(Value::as_bool) != Some(true) {
            return Err(AccountDataError::Rejected {
                status: 200,
                code: "gate_stock_account_not_open".into(),
                message: "Gate stock user_exists is false".into(),
            });
        }
        let position_value = self.get("/stock/positions").await?;
        let rows = position_value
            .get("list")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AccountDataError::Transport("Gate stock positions response omitted list".into())
            })?;
        let observed_at_ns = unix_nanos()?;
        let mut positions = Vec::with_capacity(request.instruments.len());
        for instrument in &request.instruments {
            let row = rows.iter().find(|row| {
                row.get("symbol").and_then(Value::as_str)
                    == Some(instrument.key.instrument.as_str())
            });
            positions.push(position(
                request,
                instrument,
                PositionSide::OneWay,
                row.map(|row| first_required_decimal(row, &["volume"]))
                    .transpose()?
                    .unwrap_or(Decimal::ZERO),
                None,
                None,
                None,
                row.and_then(|row| first_u64(row, &["update_time", "time"])),
                observed_at_ns,
                "REST /stock/positions",
            ));
        }
        let equity = first_required_decimal(&assets, &["equity"])?;
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: vec![MarketType::Stock],
            positions,
            balances: vec![AccountBalance {
                key: BalanceKey {
                    account: request.account.clone(),
                    market_type: MarketType::Stock,
                    asset: "USD".into(),
                },
                total: equity,
                available: equity,
                source_version: first_u64(&assets, &["update_time", "time"]),
                observed_at_ns,
                source: "REST /stock/users/assets".into(),
            }],
            risks: arb_domain::account_risks(
                &request.account,
                [MarketType::Stock],
                None,
                observed_at_ns,
                "Gate signed REST stock account snapshot",
            ),
            observed_at_ns,
            source: "Gate signed REST stock account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for GateStockAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        validate_request(&request)?;
        let orders =
            GateStockOrderAdapter::new(self.credentials.clone()).map_err(map_order_error)?;
        let mut completed = CompletedOrderTracker::default();
        completed.seed(orders.poll_terminal_fills(&request.account).await?.iter());
        let mut ticker = interval_at(Instant::now() + ORDER_POLL_INTERVAL, ORDER_POLL_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                _ = ticker.tick() => {
                    for fill in orders.poll_terminal_fills(&request.account).await? {
                        if completed.observe(&fill) {
                            sink.apply_account_event(AccountEvent::Fill(fill)).await?;
                        }
                    }
                }
            }
        }
    }
}

#[derive(Default)]
struct CompletedOrderTracker {
    ids: HashSet<String>,
    insertion_order: VecDeque<String>,
}

impl CompletedOrderTracker {
    fn seed<'a>(&mut self, fills: impl IntoIterator<Item = &'a TradeFill>) {
        for fill in fills {
            self.remember(fill.venue_order_id.clone());
        }
    }

    fn observe(&mut self, fill: &TradeFill) -> bool {
        if self.ids.contains(&fill.venue_order_id) {
            return false;
        }
        self.remember(fill.venue_order_id.clone());
        true
    }

    fn remember(&mut self, order_id: String) {
        if !self.ids.insert(order_id.clone()) {
            return;
        }
        self.insertion_order.push_back(order_id);
        while self.insertion_order.len() > COMPLETED_ORDER_CAPACITY {
            if let Some(expired) = self.insertion_order.pop_front() {
                self.ids.remove(&expired);
            }
        }
    }
}

fn validate_request(request: &AccountSnapshotRequest) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Gate
        || request
            .instruments
            .iter()
            .any(|instrument| instrument.key.market_type != MarketType::Stock)
    {
        return Err(AccountDataError::InvalidRequest(
            "Gate Stock account Adapter only implements Gate stock".into(),
        ));
    }
    Ok(())
}

fn rejected(status: u16, value: &Value) -> AccountDataError {
    AccountDataError::Rejected {
        status,
        code: value
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("gate_stock_error")
            .into(),
        message: value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Gate stock account rejection")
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
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope};

    #[test]
    fn rejects_non_stock_requests_before_network_access() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Gate,
                account_id: "42".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "AAPL_US".into(),
                },
                base_asset: "AAPL".into(),
                quote_asset: "USD".into(),
                settle_asset: Some("USD".into()),
            }],
        };
        assert!(matches!(
            validate_request(&request),
            Err(AccountDataError::InvalidRequest(_))
        ));
    }

    #[test]
    fn arbitern_completed_order_tracker_is_bounded_and_deduplicates() {
        let mut tracker = CompletedOrderTracker::default();
        tracker.remember("seed".into());
        tracker.remember("seed".into());
        assert_eq!(tracker.ids.len(), 1);
        for index in 0..COMPLETED_ORDER_CAPACITY {
            tracker.remember(index.to_string());
        }
        assert_eq!(tracker.ids.len(), COMPLETED_ORDER_CAPACITY);
        assert!(!tracker.ids.contains("seed"));
    }
}
