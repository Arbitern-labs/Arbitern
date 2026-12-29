//! In-memory execution routing and admission for exact account products.
//! The account supervisor publishes ready routes and withdraws them on shutdown. Trading
//! reads the routes and their health, while submission records a non-blocking latency sample.
//! Product construction, order confirmation and fact persistence belong to other components.

use crate::latency_metrics::{Counter, Metric, count, record_duration};
use crate::{AccountRuntimeStatus, AccountSupervisor};
use arb_domain::{
    AccountScope, AccountWalletProfile, LeverageLimits, MarketType, OrderAcknowledgement,
    OrderLocator, OrderState, PrepareOrder, SubmitOrder, Venue,
};
use arb_ports::{
    ExecutionHistoryPort, ExecutionHistoryResolverPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort, account_repository::RuntimeAccount,
    venue_module::ExecutionPorts,
};
use async_trait::async_trait;
use serde::Serialize;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use tokio::sync::{RwLock, watch};

const ACCOUNT_FRESHNESS_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Hash, Eq, PartialEq)]
struct ExecutionRoute {
    account: AccountScope,
    market_type: MarketType,
}

/// 一个账户产品 Adapter 暴露给 Engine 的下单准备、确认执行和历史能力。
#[derive(Clone)]
pub struct AccountExecutionPorts {
    pub order_latency: Arc<Mutex<Option<OrderLatencySample>>>,
    pub preparation: Arc<dyn OrderPreparationPort>,
    pub execution: Arc<dyn OrderExecutionPort>,
    pub recovery: Option<Arc<dyn OrderRecoveryPort>>,
    pub supervisor: Option<Arc<AccountSupervisor>>,
    pub history: Option<Arc<dyn ExecutionHistoryPort>>,
    pub health: Option<AccountExecutionHealth>,
    pub managed_instruments: Option<Arc<HashSet<String>>>,
    pub opening_balance_policy: OpeningBalancePolicy,
}

/// 组合根声明资金校验语义，执行层不得根据余额缺失/为零临时改变策略。
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub enum OpeningBalancePolicy {
    /// 现货类产品按订单全额检查现金可用余额，并据此裁剪批次金额。
    #[default]
    CashAvailable,
    /// 合约按「名义金额 ÷ 杠杆」检查后台维护的可用保证金，不把钱包现金当名义本金上限。
    ExchangeMargin,
}

impl OpeningBalancePolicy {
    /// 只在产品装配时使用已发现的账户模式；不增加热路径查询或推测虚拟余额。
    /// 经典与统一账户的合约都走保证金检查：杠杆只降低保证金占用，不改变订单名义金额。
    const fn for_route(venue: Venue, market: MarketType, profile: AccountWalletProfile) -> Self {
        match (venue, market, profile) {
            (Venue::Binance, MarketType::UsdmFutures, _)
            | (Venue::Bitget | Venue::Gate | Venue::Aster | Venue::GateCrossEx, MarketType::Futures, _)
            // These supported product adapters already use unified/cross-margin accounts.
            | (Venue::Bybit | Venue::Hyperliquid | Venue::Kraken, MarketType::Futures, AccountWalletProfile::Standard)
            | (Venue::Okx, MarketType::Swap, AccountWalletProfile::Standard) => Self::ExchangeMargin,
            _ => Self::CashAvailable,
        }
    }
}

#[derive(Clone)]
pub struct AccountExecutionHealth {
    status: watch::Receiver<AccountRuntimeStatus>,
    maximum_age: Duration,
}

impl AccountExecutionPorts {
    /// arbitern checks both exact account-product instances before reading positions, even for a
    /// reduction. The managed scope is our equivalent of that product's initial position set;
    /// freshness remains a separate opening-only check.
    #[must_use]
    pub fn has_initial_positions(&self, instrument: &str) -> bool {
        self.managed_instruments
            .as_ref()
            .is_none_or(|managed| managed.contains(instrument))
            && self.health.as_ref().is_none_or(|health| {
                let status = health.status.borrow();
                status.running && status.snapshot_revision > 0
            })
    }

    #[cfg(test)]
    fn from_adapter_with_history<T>(adapter: T) -> Self
    where
        T: OrderPreparationPort
            + OrderExecutionPort
            + OrderRecoveryPort
            + ExecutionHistoryPort
            + 'static,
    {
        Self::from_ports(arb_ports::venue_module::ExecutionPorts::from_adapter(
            adapter,
        ))
    }

    /// Wraps the product's order ports and applies its route's opening balance policy.
    #[must_use]
    pub fn for_account(ports: ExecutionPorts, account: &RuntimeAccount) -> Self {
        let mut execution = Self::from_ports(ports);
        execution.opening_balance_policy = OpeningBalancePolicy::for_route(
            account.venue,
            account.market_type,
            account.wallet_profile,
        );
        execution
    }

    fn from_ports(ports: arb_ports::venue_module::ExecutionPorts) -> Self {
        let order_latency = Arc::new(Mutex::new(None));
        // Return the raw submit result; background recovery owns every query/cancel wait.
        let execution: Arc<dyn OrderExecutionPort> =
            MeasuredOrderExecution::wrap(ports.submit, Arc::clone(&order_latency));
        Self {
            order_latency,
            preparation: ports.prepare,
            execution,
            recovery: Some(ports.recovery),
            supervisor: None,
            history: Some(ports.history),
            health: None,
            managed_instruments: None,
            opening_balance_policy: OpeningBalancePolicy::CashAvailable,
        }
    }

    pub(crate) fn with_managed_instruments(mut self, instruments: HashSet<String>) -> Self {
        self.managed_instruments = Some(Arc::new(instruments));
        self
    }

    pub(crate) fn attach_supervisor(
        mut self,
        supervisor: Arc<AccountSupervisor>,
        status: watch::Receiver<AccountRuntimeStatus>,
        snapshot_interval: Duration,
    ) -> Self {
        self.supervisor = Some(Arc::clone(&supervisor));
        if let Some(inner) = self.recovery.take() {
            self.recovery = Some(Arc::new(ObserveOrderRecovery {
                inner,
                supervisor: Arc::clone(&supervisor),
            }));
        }
        self.preparation = Arc::new(ObserveOrderPreparation {
            inner: self.preparation,
            supervisor: Arc::clone(&supervisor),
        });
        self.execution = Arc::new(ReconcileAfterOrderFailure {
            inner: Arc::clone(&self.execution),
            supervisor,
        });
        self.health = Some(AccountExecutionHealth {
            status,
            maximum_age: snapshot_interval.saturating_add(ACCOUNT_FRESHNESS_GRACE),
        });
        self
    }

    /// Exposure-reducing orders remain allowed when account truth is stale. A new opening order is
    /// admitted only after this exact account product has a fresh authoritative observation.
    #[must_use]
    pub fn allows_opening(&self, now_ns: i64, instrument: &str) -> bool {
        self.managed_instruments
            .as_ref()
            .is_none_or(|managed| managed.contains(instrument))
            && self.health.as_ref().is_none_or(|health| {
                let status = health.status.borrow();
                status.running
                    && status.snapshot_revision > 0
                    && status.data_anomaly_since.is_none()
                    && status.is_fresh(now_ns, health.maximum_age)
            })
    }
}

/// A diagnostic sample only; no account identifiers, payloads or execution state are retained.
#[derive(Debug, Clone, Copy)]
pub struct OrderLatencySample {
    pub completed_at: Instant,
    pub measured_at: OffsetDateTime,
    pub rtt_ms: u64,
    pub status: OrderLatencyStatus,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderLatencyStatus {
    NoSample,
    Acknowledged,
    Rejected,
    Indeterminate,
    Failed,
}

pub(crate) struct MeasuredOrderExecution {
    inner: Arc<dyn OrderExecutionPort>,
    latest: Arc<Mutex<Option<OrderLatencySample>>>,
}

impl MeasuredOrderExecution {
    pub(crate) fn wrap(
        inner: Arc<dyn OrderExecutionPort>,
        latest: Arc<Mutex<Option<OrderLatencySample>>>,
    ) -> Arc<dyn OrderExecutionPort> {
        Arc::new(Self { inner, latest })
    }
}

#[async_trait]
impl OrderExecutionPort for MeasuredOrderExecution {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        let group = (order.venue as u64) * 5 + order.market_type as u64;
        count(group, Counter::AckAttempts);
        let started = Instant::now();
        let result = self.inner.submit_order(order).await;
        let completed_at = Instant::now();
        let status = match &result {
            Ok(_) => OrderLatencyStatus::Acknowledged,
            Err(
                OrderExecutionError::Rejected { .. }
                | OrderExecutionError::InsufficientFunds { .. }
                | OrderExecutionError::NotFilled { .. }
                | OrderExecutionError::OrderNotFound { .. },
            ) => OrderLatencyStatus::Rejected,
            Err(OrderExecutionError::Indeterminate { .. }) => OrderLatencyStatus::Indeterminate,
            // Local validation/authentication failures do not establish an API latency sample.
            Err(
                OrderExecutionError::InvalidOrder(_)
                | OrderExecutionError::UnsupportedMarket { .. }
                | OrderExecutionError::Authentication(_),
            ) => {
                record_duration(
                    group,
                    Metric::AckLocalFailure,
                    completed_at.duration_since(started),
                );
                return result;
            }
            Err(
                OrderExecutionError::Transport(_)
                | OrderExecutionError::Protocol(_)
                | OrderExecutionError::DataParse(_),
            ) => OrderLatencyStatus::Failed,
        };
        let metric = match status {
            OrderLatencyStatus::Acknowledged => Metric::AckSuccess,
            OrderLatencyStatus::Rejected => Metric::AckRejected,
            OrderLatencyStatus::Indeterminate => Metric::AckUncertain,
            OrderLatencyStatus::Failed => Metric::AckFailed,
            OrderLatencyStatus::NoSample => unreachable!(),
        };
        record_duration(group, metric, completed_at.duration_since(started));
        // Never wait for diagnostics, format logs, enqueue records or write SQLite in this path.
        if let Ok(mut latest) = self.latest.try_lock()
            && latest.is_none_or(|sample| sample.completed_at <= completed_at)
        {
            *latest = Some(OrderLatencySample {
                completed_at,
                measured_at: OffsetDateTime::now_utc(),
                rtt_ms: u64::try_from(completed_at.duration_since(started).as_millis())
                    .unwrap_or(u64::MAX),
                status,
            });
        }
        result
    }
}

struct ObserveOrderPreparation {
    inner: Arc<dyn OrderPreparationPort>,
    supervisor: Arc<AccountSupervisor>,
}

#[async_trait]
impl OrderPreparationPort for ObserveOrderPreparation {
    fn instrument_execution_block(&self, instrument: &str) -> Option<&'static str> {
        self.inner.instrument_execution_block(instrument)
    }

    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        let result = self.inner.prepare_order(preparation).await;
        if let Err(OrderExecutionError::DataParse(error)) = &result {
            self.supervisor.note_order_data_anomaly(*error).await;
        } else if let Err(OrderExecutionError::InsufficientFunds { .. }) = &result {
            self.supervisor.request_reconcile();
        }
        result
    }

    async fn leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        self.inner.leverage_limits(instrument).await
    }

    fn cash_balance_asset<'a>(&self, instrument: &str, asset: &'a str) -> Option<Cow<'a, str>> {
        self.inner.cash_balance_asset(instrument, asset)
    }
}

struct ObserveOrderRecovery {
    inner: Arc<dyn OrderRecoveryPort>,
    supervisor: Arc<AccountSupervisor>,
}

impl ObserveOrderRecovery {
    async fn observe<T>(
        &self,
        result: Result<T, OrderExecutionError>,
    ) -> Result<T, OrderExecutionError> {
        if let Err(OrderExecutionError::DataParse(error)) = &result {
            self.supervisor.note_order_data_anomaly(*error).await;
        }
        result
    }
}

#[async_trait]
impl OrderRecoveryPort for ObserveOrderRecovery {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.observe(self.inner.list_open_orders(instruments).await)
            .await
    }

    async fn list_instrument_open_orders(
        &self,
        instruments: &[String],
        instrument: &str,
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.observe(
            self.inner
                .list_instrument_open_orders(instruments, instrument)
                .await,
        )
        .await
    }

    fn cancel_unfilled_after_query(&self) -> bool {
        self.inner.cancel_unfilled_after_query()
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        self.observe(self.inner.query_order(locator).await).await
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        self.observe(self.inner.cancel_order(locator).await).await
    }
}

struct ReconcileAfterOrderFailure {
    inner: Arc<dyn OrderExecutionPort>,
    supervisor: Arc<AccountSupervisor>,
}

#[async_trait]
impl OrderExecutionPort for ReconcileAfterOrderFailure {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        let result = self.inner.submit_order(order).await;
        if let Err(OrderExecutionError::DataParse(error)) = &result {
            self.supervisor.note_order_data_anomaly(*error).await;
        } else if order_result_requires_reconcile(&result) {
            self.supervisor.request_reconcile();
        }
        result
    }
}

fn order_result_requires_reconcile(
    result: &Result<OrderAcknowledgement, OrderExecutionError>,
) -> bool {
    matches!(
        result,
        Err(OrderExecutionError::Rejected { .. }
            | OrderExecutionError::InsufficientFunds { .. }
            | OrderExecutionError::Indeterminate { .. })
    )
}

/// 账户运行时拥有的产品执行路由表；产品停止时同时撤销对应路由。
pub struct AccountExecutionRegistry {
    pub(crate) anomalies: OnceLock<Arc<crate::anomaly_tracker::AnomalyTracker>>,
    routes: RwLock<HashMap<ExecutionRoute, AccountExecutionPorts>>,
    updates: watch::Sender<u64>,
}

impl Default for AccountExecutionRegistry {
    fn default() -> Self {
        let (updates, _receiver) = watch::channel(0);
        Self {
            routes: RwLock::new(HashMap::new()),
            anomalies: OnceLock::new(),
            updates,
        }
    }
}

impl AccountExecutionRegistry {
    pub fn install_anomaly_tracker(&self, tracker: Arc<crate::anomaly_tracker::AnomalyTracker>) {
        let _ = self.anomalies.set(tracker);
    }

    pub async fn register(
        &self,
        account: AccountScope,
        market_type: MarketType,
        ports: AccountExecutionPorts,
    ) {
        self.routes.write().await.insert(
            ExecutionRoute {
                account,
                market_type,
            },
            ports,
        );
        self.publish_update();
    }

    /// Copies small in-memory samples; route removal also removes its diagnostic history.
    pub async fn order_latencies(&self) -> HashMap<Venue, (MarketType, OrderLatencySample)> {
        let mut latest = HashMap::<Venue, (MarketType, OrderLatencySample)>::new();
        for (route, ports) in self.routes.read().await.iter() {
            let sample = ports
                .order_latency
                .try_lock()
                .ok()
                .and_then(|sample| *sample);
            if let Some(sample) = sample {
                let entry = latest
                    .entry(route.account.venue)
                    .or_insert((route.market_type, sample));
                if sample.completed_at > entry.1.completed_at {
                    *entry = (route.market_type, sample);
                }
            }
        }
        latest
    }

    pub async fn resolve(
        &self,
        account: &AccountScope,
        market_type: MarketType,
    ) -> Option<AccountExecutionPorts> {
        self.routes
            .read()
            .await
            .get(&ExecutionRoute {
                account: account.clone(),
                market_type,
            })
            .cloned()
    }

    pub async fn unregister(&self, account: &AccountScope, market_type: MarketType) {
        let removed = self.routes.write().await.remove(&ExecutionRoute {
            account: account.clone(),
            market_type,
        });
        if removed.is_some() {
            self.publish_update();
        }
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        *self.updates.borrow()
    }

    fn publish_update(&self) {
        let next = self.revision().wrapping_add(1);
        self.updates.send_replace(next);
    }

    pub async fn route_count(&self) -> usize {
        self.routes.read().await.len()
    }
}

#[async_trait]
impl ExecutionHistoryResolverPort for AccountExecutionRegistry {
    async fn resolve_history(
        &self,
        account: &AccountScope,
        market_type: MarketType,
    ) -> Option<Arc<dyn ExecutionHistoryPort>> {
        self.resolve(account, market_type).await?.history
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, OrderLocator, OrderState,
        PrepareOrder, TradeFill,
    };
    use arb_ports::AccountDataError;
    use rust_decimal::Decimal;

    struct MockExecutionAdapter;

    #[test]
    fn opening_balance_policy_is_explicit_per_account_product() {
        use AccountWalletProfile as Profile;
        use OpeningBalancePolicy::{CashAvailable, ExchangeMargin};
        let margin_routes = [
            (
                Venue::Binance,
                MarketType::UsdmFutures,
                Profile::BinancePortfolio,
            ),
            (Venue::Bitget, MarketType::Futures, Profile::BitgetUnified),
            (Venue::Gate, MarketType::Futures, Profile::GateUnified),
            (
                Venue::GateCrossEx,
                MarketType::Futures,
                Profile::GateClassic,
            ),
            (
                Venue::GateCrossEx,
                MarketType::Futures,
                Profile::GateUnified,
            ),
            (Venue::Bybit, MarketType::Futures, Profile::Standard),
            (Venue::Okx, MarketType::Swap, Profile::Standard),
            (Venue::Hyperliquid, MarketType::Futures, Profile::Standard),
            (Venue::Kraken, MarketType::Futures, Profile::Standard),
            (
                Venue::Binance,
                MarketType::UsdmFutures,
                Profile::BinanceClassic,
            ),
            (Venue::Binance, MarketType::UsdmFutures, Profile::Standard),
            (Venue::Bitget, MarketType::Futures, Profile::BitgetClassic),
            (Venue::Bitget, MarketType::Futures, Profile::Standard),
            (Venue::Gate, MarketType::Futures, Profile::GateClassic),
            (Venue::Gate, MarketType::Futures, Profile::Standard),
            (Venue::Aster, MarketType::Futures, Profile::Standard),
        ];
        for (venue, market, profile) in margin_routes {
            assert_eq!(
                OpeningBalancePolicy::for_route(venue, market, profile),
                ExchangeMargin,
                "{venue:?}/{market:?}/{profile:?}"
            );
            assert_eq!(
                OpeningBalancePolicy::for_route(venue, MarketType::Spot, profile),
                CashAvailable,
                "margin exemption must not leak into {venue:?} Spot"
            );
        }
        for (venue, market, profile) in [
            (Venue::Binance, MarketType::Stock, Profile::BinancePortfolio),
            (
                Venue::Binance,
                MarketType::CrossMargin,
                Profile::BinanceClassic,
            ),
            (Venue::Gate, MarketType::Stock, Profile::GateUnified),
            (Venue::Aster, MarketType::Spot, Profile::Standard),
            (Venue::GateCrossEx, MarketType::Spot, Profile::GateClassic),
        ] {
            assert_eq!(
                OpeningBalancePolicy::for_route(venue, market, profile),
                CashAvailable,
                "{venue:?}/{market:?}/{profile:?}"
            );
        }
    }

    #[async_trait]
    impl OrderPreparationPort for MockExecutionAdapter {
        async fn prepare_order(
            &self,
            _preparation: &PrepareOrder,
        ) -> Result<(), OrderExecutionError> {
            Ok(())
        }
    }

    #[async_trait]
    impl OrderExecutionPort for MockExecutionAdapter {
        async fn submit_order(
            &self,
            order: SubmitOrder,
        ) -> Result<OrderAcknowledgement, OrderExecutionError> {
            tokio::time::sleep(Duration::from_millis(10)).await;
            match order.instrument.as_str() {
                "invalid" => Err(OrderExecutionError::InvalidOrder("invalid".into())),
                "rejected" => Err(OrderExecutionError::rejected(400, "rejected", "rejected")),
                "indeterminate" => Err(OrderExecutionError::indeterminate(&order, "timeout")),
                "failed" => Err(OrderExecutionError::Transport("offline".into())),
                _ => Ok(OrderAcknowledgement {
                    venue: order.venue,
                    market_type: order.market_type,
                    instrument: order.instrument,
                    venue_order_id: "test-order".into(),
                    client_order_id: order.client_order_id,
                    immediately_filled: Decimal::ZERO,
                }),
            }
        }
    }

    #[async_trait]
    impl OrderRecoveryPort for MockExecutionAdapter {
        async fn query_order(
            &self,
            _locator: &OrderLocator,
        ) -> Result<OrderState, OrderExecutionError> {
            panic!("raw submit must not synchronously query confirmation")
        }

        async fn cancel_order(
            &self,
            _locator: &OrderLocator,
        ) -> Result<OrderState, OrderExecutionError> {
            unreachable!()
        }
    }

    #[async_trait]
    impl ExecutionHistoryPort for MockExecutionAdapter {
        async fn fetch_fills(
            &self,
            _query: &ExecutionHistoryQuery,
        ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
            Ok(ExecutionHistoryPage {
                items: Vec::new(),
                next_cursor: None,
            })
        }

        async fn fetch_fundings(
            &self,
            _query: &ExecutionHistoryQuery,
        ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
            Ok(ExecutionHistoryPage {
                items: Vec::new(),
                next_cursor: None,
            })
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // Deliberately contend diagnostics while submitting.
    async fn order_latency_tracks_raw_results_excludes_confirmation_and_follows_routes() {
        let ports = AccountExecutionPorts::from_adapter_with_history(MockExecutionAdapter);
        let registry = AccountExecutionRegistry::default();
        let account = AccountScope {
            venue: Venue::Bybit,
            account_id: "test".into(),
        };
        registry
            .register(account.clone(), MarketType::Futures, ports.clone())
            .await;
        assert!(registry.order_latencies().await.is_empty());
        let mut order = SubmitOrder {
            order_type: arb_domain::OrderType::Limit,
            quote_quantity: None,
            venue: Venue::Bybit,
            market_type: MarketType::Futures,
            instrument: "BTCUSDT".into(),
            side: arb_domain::OrderSide::Buy,
            position_side: arb_domain::PositionSide::Long,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: arb_domain::TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("latency-test").unwrap(),
        };
        assert!(ports.execution.submit_order(order.clone()).await.is_ok());
        let samples = registry.order_latencies().await;
        let (market, sample) = samples[&Venue::Bybit];
        assert_eq!(market, MarketType::Futures);
        assert_eq!(sample.status, OrderLatencyStatus::Acknowledged);
        assert!(sample.rtt_ms >= 10);
        for (instrument, status) in [
            ("rejected", OrderLatencyStatus::Rejected),
            ("indeterminate", OrderLatencyStatus::Indeterminate),
            ("failed", OrderLatencyStatus::Failed),
        ] {
            order.instrument = instrument.into();
            assert!(ports.execution.submit_order(order.clone()).await.is_err());
            assert_eq!(
                registry.order_latencies().await[&Venue::Bybit].1.status,
                status
            );
        }
        let previous = registry.order_latencies().await[&Venue::Bybit]
            .1
            .completed_at;
        order.instrument = "invalid".into();
        assert!(ports.execution.submit_order(order.clone()).await.is_err());
        assert_eq!(
            registry.order_latencies().await[&Venue::Bybit]
                .1
                .completed_at,
            previous
        );
        // Contention drops telemetry, while the original order result still returns.
        let guard = ports.order_latency.lock().unwrap();
        order.instrument = "rejected".into();
        assert!(matches!(
            ports.execution.submit_order(order).await,
            Err(OrderExecutionError::Rejected { .. })
        ));
        drop(guard);
        assert_eq!(
            registry.order_latencies().await[&Venue::Bybit]
                .1
                .completed_at,
            previous
        );
        registry.unregister(&account, MarketType::Futures).await;
        assert!(registry.order_latencies().await.is_empty());
    }

    #[tokio::test]
    async fn execution_lifecycle_is_scoped_by_account_and_product() {
        let registry = AccountExecutionRegistry::default();
        let account = AccountScope {
            venue: Venue::Binance,
            account_id: "uid-1".into(),
        };
        registry
            .register(
                account.clone(),
                MarketType::Spot,
                AccountExecutionPorts::from_adapter_with_history(MockExecutionAdapter),
            )
            .await;
        assert!(registry.resolve(&account, MarketType::Spot).await.is_some());
        assert!(
            registry
                .resolve(&account, MarketType::UsdmFutures)
                .await
                .is_none()
        );
        registry.unregister(&account, MarketType::Spot).await;
        assert_eq!(registry.route_count().await, 0);
    }

    #[test]
    fn stale_account_truth_blocks_only_new_opening_admission() {
        let account = AccountScope {
            venue: Venue::Binance,
            account_id: "main".into(),
        };
        let (sender, receiver) = watch::channel(AccountRuntimeStatus {
            account,
            running: true,
            snapshot_revision: 1,
            stream_attempts: 1,
            stream_events: 0,
            last_snapshot_at_ns: Some(1_000),
            last_event_received_at_ns: None,
            last_snapshot_error: None,
            last_stream_error: None,
            data_anomaly_since: None,
        });
        let mut ports = AccountExecutionPorts::from_adapter_with_history(MockExecutionAdapter);
        ports.health = Some(AccountExecutionHealth {
            status: receiver,
            maximum_age: Duration::from_nanos(100),
        });

        sender.send_modify(|status| status.data_anomaly_since = Some(Instant::now()));
        assert!(!ports.allows_opening(1_100, "DOGEUSDT"));
        assert!(ports.has_initial_positions("DOGEUSDT"));
        sender.send_modify(|status| status.data_anomaly_since = None);
        assert!(ports.allows_opening(1_100, "DOGEUSDT"));
        assert!(!ports.allows_opening(1_101, "DOGEUSDT"));
        assert!(
            ports.has_initial_positions("DOGEUSDT"),
            "stale is not unsynchronized"
        );
        let mut unsynchronized = sender.borrow().clone();
        unsynchronized.snapshot_revision = 0;
        unsynchronized.stream_events = 5;
        sender.send_replace(unsynchronized);
        assert!(
            !ports.has_initial_positions("DOGEUSDT"),
            "a private heartbeat is not an initial position set"
        );
        let mut stopped = sender.borrow().clone();
        stopped.running = false;
        sender.send_replace(stopped);
        assert!(!ports.allows_opening(1_000, "DOGEUSDT"));
        assert!(!ports.has_initial_positions("DOGEUSDT"));
    }

    #[test]
    fn opening_requires_the_instrument_to_be_in_the_supervisor_scope() {
        let ports = AccountExecutionPorts::from_adapter_with_history(MockExecutionAdapter)
            .with_managed_instruments(HashSet::from(["DOGEUSDT".into()]));

        assert!(ports.allows_opening(0, "DOGEUSDT"));
        assert!(!ports.allows_opening(0, "BTCUSDT"));
        assert!(ports.has_initial_positions("DOGEUSDT"));
        assert!(!ports.has_initial_positions("BTCUSDT"));
    }

    #[test]
    fn rejected_unfunded_and_indeterminate_results_request_reconcile() {
        assert!(order_result_requires_reconcile(&Err(
            OrderExecutionError::rejected(400, "10001", "rejected")
        )));
        assert!(order_result_requires_reconcile(&Err(
            OrderExecutionError::insufficient_funds("-2019", "Margin is insufficient.")
        )));
        assert!(order_result_requires_reconcile(&Err(
            OrderExecutionError::Indeterminate {
                client_order_id: "client-1".into(),
                detail: "timeout".into(),
            }
        )));
        assert!(!order_result_requires_reconcile(&Err(
            OrderExecutionError::Transport("offline".into())
        )));
    }
}
