//! 单一账户产品快照与私有事件流的启动、重连、取消和健康状态监督器。
//!
//! 本模块接收账户范围、快照/流 Port、共享 Mirror 和取消令牌，持续同步并输出运行状态；凭据发现、
//! 交易所协议、Mirror 内部收敛、执行端口注册和多产品账户编排不属于本模块。

use crate::{
    AccountMirror,
    anomaly_tracker::{AnomalyAction, AnomalyTracker, DataAnomaly},
};
use arb_domain::{
    AccountEvent, AccountScope, AccountSnapshotRequest, MarketType,
    data_anomaly::{DataErrorKind, DataParseError},
};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::sync::{Mutex, Notify, RwLock, watch};
use tokio_util::sync::CancellationToken;

const STREAM_RECONNECT_SECONDS: [u64; 6] = [1, 2, 4, 8, 16, 30];

/// Observable health of one strategy-independent account synchronization runtime.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AccountRuntimeStatus {
    pub account: AccountScope,
    pub running: bool,
    pub snapshot_revision: u64,
    pub stream_attempts: u64,
    pub stream_events: u64,
    pub last_snapshot_at_ns: Option<i64>,
    pub last_event_received_at_ns: Option<i64>,
    pub last_snapshot_error: Option<String>,
    pub last_stream_error: Option<String>,
    pub data_anomaly_since: Option<Instant>,
}

impl AccountRuntimeStatus {
    #[must_use]
    pub fn is_fresh(&self, now_ns: i64, maximum_age: Duration) -> bool {
        let maximum_age_ns = i64::try_from(maximum_age.as_nanos()).unwrap_or(i64::MAX);
        self.last_event_received_at_ns
            .into_iter()
            .chain(self.last_snapshot_at_ns)
            .max()
            .is_some_and(|observed| now_ns.saturating_sub(observed) <= maximum_age_ns)
    }
}

#[derive(Debug, Error)]
pub enum AccountSupervisorError {
    #[error("account snapshot interval must be positive")]
    InvalidSnapshotInterval,
}

/// Owns account synchronization only: initial snapshot, private events, REST reconcile and
/// reconnect. It does not know about opportunities, hedges, targets or order submission.
pub struct AccountSupervisor {
    anomalies: Option<(MarketType, Arc<AnomalyTracker>)>,
    deferred_anomalies: Mutex<Vec<(DataErrorKind, String)>>,
    request: AccountSnapshotRequest,
    snapshot_port: Arc<dyn AccountSnapshotPort>,
    stream_port: Arc<dyn AccountEventStreamPort>,
    mirror: Arc<AccountMirror>,
    snapshot_interval: Duration,
    reconcile_requested: Notify,
    status: Arc<RwLock<AccountRuntimeStatus>>,
    status_sender: watch::Sender<AccountRuntimeStatus>,
}

impl AccountSupervisor {
    #[must_use]
    pub fn new(
        request: AccountSnapshotRequest,
        snapshot_port: Arc<dyn AccountSnapshotPort>,
        stream_port: Arc<dyn AccountEventStreamPort>,
        mirror: Arc<AccountMirror>,
        snapshot_interval: Duration,
    ) -> Self {
        let status = AccountRuntimeStatus {
            account: request.account.clone(),
            running: false,
            snapshot_revision: 0,
            stream_attempts: 0,
            stream_events: 0,
            last_snapshot_at_ns: None,
            last_event_received_at_ns: None,
            last_snapshot_error: None,
            last_stream_error: None,
            data_anomaly_since: None,
        };
        let (status_sender, _receiver) = watch::channel(status.clone());
        Self {
            request,
            anomalies: None,
            deferred_anomalies: Mutex::default(),
            snapshot_port,
            stream_port,
            mirror,
            snapshot_interval,
            reconcile_requested: Notify::new(),
            status: Arc::new(RwLock::new(status)),
            status_sender,
        }
    }

    pub(crate) fn track_anomalies(&mut self, market: MarketType, tracker: Arc<AnomalyTracker>) {
        self.anomalies = Some((market, tracker));
    }

    fn report_data_anomaly(&self, kind: DataErrorKind, field: String) {
        if let Some((market, tracker)) = &self.anomalies {
            tracker.record_for_account(
                DataAnomaly {
                    venue: self.request.account.venue,
                    market: *market,
                    symbol: None,
                    field,
                    kind,
                    action: AnomalyAction::Degraded,
                },
                &self.request.account,
            );
        }
    }

    #[must_use]
    pub fn subscribe_status(&self) -> watch::Receiver<AccountRuntimeStatus> {
        self.status_sender.subscribe()
    }

    /// Requests one additional authoritative REST reconciliation without waiting for the periodic
    /// cadence. Calls coalesce while a reconciliation is already pending; order submission is never
    /// retried by this signal.
    pub fn request_reconcile(&self) {
        self.reconcile_requested.notify_one();
    }

    /// Degrade opening admission immediately and let the background snapshot task publish
    /// the anomaly. Execution and recovery can run while a combo lock is held.
    pub(crate) async fn note_order_data_anomaly(&self, error: DataParseError) {
        {
            let mut pending = self.deferred_anomalies.lock().await;
            self.update_status(|status| {
                pending.push((error.kind, error.field.into()));
                status.data_anomaly_since = Some(Instant::now());
            })
            .await;
        }
        self.request_reconcile();
    }

    /// Explicit liquidation awaits a fresh REST fact after checking/cancelling live orders.
    ///
    /// # Errors
    /// Returns the snapshot or mirror reconciliation error; failure never proves flatness.
    pub async fn reconcile_now(&self) -> Result<(), AccountDataError> {
        let result = self.reconcile_snapshot(false).await;
        if self.status.read().await.data_anomaly_since.is_some() {
            self.request_reconcile();
        }
        result
    }

    async fn reconcile_snapshot(&self, background: bool) -> Result<(), AccountDataError> {
        let started = if background {
            let (started, deferred) = {
                let mut pending = self.deferred_anomalies.lock().await;
                (Instant::now(), std::mem::take(&mut *pending))
            };
            for (kind, field) in deferred {
                self.report_data_anomaly(kind, field);
            }
            Some(started)
        } else {
            None
        };
        match self
            .mirror
            .reconcile_from(self.snapshot_port.as_ref(), &self.request)
            .await
        {
            Ok(()) => {
                self.record_snapshot_success(started).await;
                Ok(())
            }
            Err(error) => {
                self.record_snapshot_error(&error, background).await;
                Err(error)
            }
        }
    }

    /// Runs until cancellation. The private stream starts before the initial REST snapshot, as in
    /// `arbitern`, so account changes during the snapshot request are admitted by the mirror checkpoint
    /// instead of being lost. The initial snapshot remains mandatory before the runtime is ready.
    ///
    /// # Errors
    ///
    /// Returns when the interval is invalid or shutdown is requested.
    pub async fn run(&self, shutdown: CancellationToken) -> Result<(), AccountSupervisorError> {
        if self.snapshot_interval.is_zero() {
            return Err(AccountSupervisorError::InvalidSnapshotInterval);
        }
        self.update_status(|status| status.running = true).await;
        let observed_sink: Arc<dyn AccountEventSink> = Arc::new(ObservedAccountSink {
            inner: Arc::clone(&self.mirror),
            status: Arc::clone(&self.status),
            status_sender: self.status_sender.clone(),
        });
        let stream_loop = self.run_stream_loop(observed_sink, shutdown.clone());
        tokio::pin!(stream_loop);
        let initial_snapshot = self.retry_initial_snapshot(shutdown.clone());
        tokio::pin!(initial_snapshot);
        let snapshot_ready = tokio::select! {
            // arbitern forks the private stream before issuing the initial REST snapshot. Poll this
            // branch first so even an immediately-ready snapshot cannot invert that ordering.
            biased;
            () = &mut stream_loop => false,
            ready = &mut initial_snapshot => ready,
        };
        if !snapshot_ready {
            self.update_status(|status| status.running = false).await;
            return Ok(());
        }
        tokio::join!(self.run_snapshot_loop(shutdown.clone()), &mut stream_loop);
        self.update_status(|status| status.running = false).await;
        Ok(())
    }

    async fn retry_initial_snapshot(&self, shutdown: CancellationToken) -> bool {
        let mut retry_index = 0usize;
        loop {
            if self.reconcile_snapshot(true).await.is_ok() {
                return true;
            }
            let delay = Duration::from_secs(STREAM_RECONNECT_SECONDS[retry_index]);
            retry_index = (retry_index + 1).min(STREAM_RECONNECT_SECONDS.len() - 1);
            tokio::select! {
                () = shutdown.cancelled() => return false,
                () = tokio::time::sleep(delay) => {}
            }
        }
    }

    async fn run_snapshot_loop(&self, shutdown: CancellationToken) {
        let start = tokio::time::Instant::now() + self.snapshot_interval;
        let mut interval = tokio::time::interval_at(start, self.snapshot_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = interval.tick() => {}
                () = self.reconcile_requested.notified() => {}
            }
            let _ = self.reconcile_snapshot(true).await;
        }
    }

    async fn run_stream_loop(&self, sink: Arc<dyn AccountEventSink>, shutdown: CancellationToken) {
        let mut retry_index = 0usize;
        loop {
            if shutdown.is_cancelled() {
                return;
            }
            self.update_status(|status| status.stream_attempts += 1)
                .await;
            let events_before_attempt = self.status.read().await.stream_events;
            let result = self
                .stream_port
                .run_private_stream(self.request.clone(), Arc::clone(&sink), shutdown.clone())
                .await;
            if shutdown.is_cancelled() {
                return;
            }
            let error = result
                .err()
                .unwrap_or(AccountDataError::UnexpectedStreamEnd);
            tracing::warn!(
                venue = self.request.account.venue.as_str(),
                account_id = %self.request.account.account_id,
                error = %error,
                "account private stream ended; reconnecting"
            );
            self.record_stream_error(&error).await;
            if self.status.read().await.stream_events > events_before_attempt {
                retry_index = 0;
            }
            let delay = Duration::from_secs(STREAM_RECONNECT_SECONDS[retry_index]);
            retry_index = (retry_index + 1).min(STREAM_RECONNECT_SECONDS.len() - 1);
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
        }
    }

    async fn record_snapshot_success(&self, started: Option<Instant>) {
        let now = unix_nanos();
        self.update_status(|status| {
            status.snapshot_revision = status.snapshot_revision.saturating_add(1);
            status.last_snapshot_at_ns = Some(now);
            status.last_snapshot_error = None;
            if status
                .data_anomaly_since
                .is_some_and(|detected| started.is_some_and(|started| detected < started))
            {
                status.data_anomaly_since = None;
                if let Some((market, tracker)) = &self.anomalies {
                    tracker.clear_account(&self.request.account, *market);
                }
            }
        })
        .await;
    }

    async fn record_snapshot_error(&self, error: &AccountDataError, background: bool) {
        // Manual verification holds a combo lock. Only the account background task publishes
        // diagnostics and clears this gate, even when a manual verification obtains valid data.
        let anomaly = error.data_anomaly();
        let mut pending = if !background && anomaly.is_some() {
            Some(self.deferred_anomalies.lock().await)
        } else {
            None
        };
        self.update_status(|status| {
            status.last_snapshot_error = Some(error.to_string());
            if let Some((kind, field)) = anomaly {
                status.data_anomaly_since = Some(Instant::now());
                if let Some(pending) = &mut pending {
                    pending.push((kind, field.into()));
                } else {
                    self.report_data_anomaly(kind, field.into());
                }
            }
        })
        .await;
    }

    async fn record_stream_error(&self, error: &AccountDataError) {
        let anomaly = error.data_anomaly();
        self.update_status(|status| {
            status.last_stream_error = Some(error.to_string());
            if let Some((kind, field)) = anomaly {
                status.data_anomaly_since = Some(Instant::now());
                self.report_data_anomaly(kind, field.into());
            }
        })
        .await;
        if anomaly.is_some() {
            self.request_reconcile();
        }
    }

    async fn update_status(&self, update: impl FnOnce(&mut AccountRuntimeStatus)) {
        let mut status = self.status.write().await;
        update(&mut status);
        self.status_sender.send_replace(status.clone());
    }
}

struct ObservedAccountSink {
    inner: Arc<AccountMirror>,
    status: Arc<RwLock<AccountRuntimeStatus>>,
    status_sender: watch::Sender<AccountRuntimeStatus>,
}

#[async_trait]
impl AccountEventSink for ObservedAccountSink {
    async fn apply_account_event(&self, event: AccountEvent) -> Result<(), AccountDataError> {
        self.inner.apply_account_event(event).await?;
        let mut status = self.status.write().await;
        status.stream_events = status.stream_events.saturating_add(1);
        status.last_event_received_at_ns = Some(unix_nanos());
        status.last_stream_error = None;
        self.status_sender.send_replace(status.clone());
        Ok(())
    }
}

fn unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        AccountBalance, AccountFact, AccountOrderCause, AccountOrderKey, AccountOrderUpdate,
        AccountSnapshot, BalanceKey, MarketType, OrderSide, OrderStatus, PositionSide, Venue,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    struct SnapshotStub;

    #[async_trait]
    impl AccountSnapshotPort for SnapshotStub {
        async fn fetch_snapshot(
            &self,
            request: &AccountSnapshotRequest,
        ) -> Result<AccountSnapshot, AccountDataError> {
            Ok(AccountSnapshot {
                account: request.account.clone(),
                covered_positions: Vec::new(),
                covered_balance_markets: vec![MarketType::Spot],
                positions: Vec::new(),
                balances: Vec::new(),
                risks: arb_domain::account_risks(
                    &request.account,
                    [MarketType::Spot],
                    None,
                    unix_nanos(),
                    "test snapshot",
                ),
                observed_at_ns: unix_nanos(),
                source: "test snapshot".into(),
            })
        }
    }

    struct FailOnceSnapshotStub {
        attempts: AtomicUsize,
    }

    #[async_trait]
    impl AccountSnapshotPort for FailOnceSnapshotStub {
        async fn fetch_snapshot(
            &self,
            request: &AccountSnapshotRequest,
        ) -> Result<AccountSnapshot, AccountDataError> {
            if self.attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                return Err(AccountDataError::Transport("temporary failure".into()));
            }
            SnapshotStub.fetch_snapshot(request).await
        }
    }

    struct StreamStub;

    #[async_trait]
    impl AccountEventStreamPort for StreamStub {
        async fn run_private_stream(
            &self,
            request: AccountSnapshotRequest,
            sink: Arc<dyn AccountEventSink>,
            shutdown: CancellationToken,
        ) -> Result<(), AccountDataError> {
            sink.apply_account_event(AccountEvent::Balance(AccountBalance {
                key: BalanceKey {
                    account: request.account.clone(),
                    market_type: MarketType::Spot,
                    asset: "USDT".into(),
                },
                total: rust_decimal::Decimal::ONE,
                available: rust_decimal::Decimal::ONE,
                source_version: Some(1),
                observed_at_ns: unix_nanos(),
                source: "test stream".into(),
            }))
            .await?;
            sink.apply_account_event(AccountEvent::Order(AccountOrderUpdate {
                key: AccountOrderKey {
                    account: request.account,
                    market_type: MarketType::Spot,
                    instrument: "BTCUSDT".into(),
                    venue_order_id: "venue-order-1".into(),
                },
                client_order_id: Some("client-order-1".into()),
                side: OrderSide::Buy,
                position_side: PositionSide::OneWay,
                status: OrderStatus::PartiallyFilled,
                requested_quantity: rust_decimal::Decimal::new(2, 0),
                filled_quantity: rust_decimal::Decimal::ONE,
                average_fill_price: Some(rust_decimal::Decimal::new(100, 0)),
                cause: AccountOrderCause::Regular,
                reason: None,
                source_version: Some(2),
                observed_at_ns: unix_nanos(),
                source: "test stream".into(),
            }))
            .await?;
            shutdown.cancelled().await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn synchronizes_snapshot_and_private_event_without_strategy() {
        let account = AccountScope {
            venue: Venue::Okx,
            account_id: "main".into(),
        };
        let (fact_sender, _facts) = mpsc::channel::<AccountFact>(4);
        let mirror = Arc::new(AccountMirror::new(fact_sender));
        let supervisor = Arc::new(AccountSupervisor::new(
            AccountSnapshotRequest {
                account: account.clone(),
                instruments: Vec::new(),
            },
            Arc::new(SnapshotStub),
            Arc::new(StreamStub),
            Arc::clone(&mirror),
            Duration::from_secs(60),
        ));
        let mut status = supervisor.subscribe_status();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            let shutdown = shutdown.clone();
            async move { supervisor.run(shutdown).await }
        });
        while status.borrow_and_update().stream_events < 2 {
            status.changed().await.unwrap();
        }
        assert_eq!(mirror.balances(&account).await.len(), 1);
        assert_eq!(mirror.orders(&account).await.len(), 1);
        assert!(
            status
                .borrow()
                .is_fresh(unix_nanos(), Duration::from_secs(1))
        );
        shutdown.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn starts_the_private_stream_while_the_initial_snapshot_retries() {
        let account = AccountScope {
            venue: Venue::Binance,
            account_id: "main".into(),
        };
        let (fact_sender, _facts) = mpsc::channel::<AccountFact>(4);
        let mirror = Arc::new(AccountMirror::new(fact_sender));
        let supervisor = Arc::new(AccountSupervisor::new(
            AccountSnapshotRequest {
                account,
                instruments: Vec::new(),
            },
            Arc::new(FailOnceSnapshotStub {
                attempts: AtomicUsize::new(0),
            }),
            Arc::new(StreamStub),
            mirror,
            Duration::from_secs(60),
        ));
        let mut status = supervisor.subscribe_status();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            let shutdown = shutdown.clone();
            async move { supervisor.run(shutdown).await }
        });

        while status.borrow_and_update().stream_events < 2 {
            status.changed().await.unwrap();
        }
        assert_eq!(status.borrow().snapshot_revision, 0);
        assert_eq!(
            status.borrow().last_snapshot_error.as_deref(),
            Some("account transport/protocol error: temporary failure")
        );
        while status.borrow_and_update().snapshot_revision == 0 {
            status.changed().await.unwrap();
        }
        assert!(status.borrow().last_snapshot_error.is_none());
        assert_eq!(status.borrow().snapshot_revision, 1);
        shutdown.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn malformed_stream_requires_a_snapshot_started_after_the_anomaly() {
        let account = AccountScope {
            venue: Venue::Okx,
            account_id: "main".into(),
        };
        let (facts, _receiver) = mpsc::channel(4);
        let supervisor = AccountSupervisor::new(
            AccountSnapshotRequest {
                account,
                instruments: Vec::new(),
            },
            Arc::new(SnapshotStub),
            Arc::new(StreamStub),
            Arc::new(AccountMirror::new(facts)),
            Duration::from_secs(30),
        );
        let started = Instant::now();
        let status = supervisor.subscribe_status();
        supervisor
            .record_stream_error(&DataParseError::missing("pos").into())
            .await;
        assert!(status.borrow().data_anomaly_since.is_some());
        supervisor.record_snapshot_success(Some(started)).await;
        assert!(status.borrow().data_anomaly_since.is_some());
        supervisor.reconcile_now().await.unwrap();
        assert!(status.borrow().data_anomaly_since.is_some());
        supervisor.reconcile_snapshot(true).await.unwrap();
        assert!(status.borrow().data_anomaly_since.is_none());
    }

    #[tokio::test]
    async fn recovery_anomaly_is_published_and_cleared_only_by_background_reconcile() {
        use crate::core_events::{EventDispatcher, Judgement};

        let shutdown = CancellationToken::new();
        let (dispatcher, publisher, stream) = EventDispatcher::start(shutdown.clone()).unwrap();
        let mut events = stream.subscribe(None).unwrap();
        let tracker = Arc::new(AnomalyTracker::default());
        tracker.install_event_publisher(publisher);
        let account = AccountScope {
            venue: Venue::Bybit,
            account_id: "main".into(),
        };
        let (facts, _receiver) = mpsc::channel(4);
        let mut supervisor = AccountSupervisor::new(
            AccountSnapshotRequest {
                account,
                instruments: Vec::new(),
            },
            Arc::new(SnapshotStub),
            Arc::new(StreamStub),
            Arc::new(AccountMirror::new(facts)),
            Duration::from_secs(30),
        );
        supervisor.track_anomalies(MarketType::Futures, tracker.clone());

        let started = Instant::now();
        let status = supervisor.subscribe_status();
        supervisor
            .note_order_data_anomaly(DataParseError::missing("filled_quantity"))
            .await;
        supervisor.record_snapshot_success(Some(started)).await;
        supervisor.reconcile_now().await.unwrap();
        assert!(status.borrow().data_anomaly_since.is_some());
        assert!(tracker.counts().is_empty());

        supervisor.reconcile_snapshot(true).await.unwrap();
        assert!(status.borrow().data_anomaly_since.is_none());
        assert_eq!(tracker.counts()[0].counts.degraded, 1);
        for expected in [false, true] {
            let event = tokio::time::timeout(Duration::from_secs(1), events.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(matches!(
                event.judgement,
                Judgement::DataAnomaly { ref anomaly, cleared } if cleared == expected
                    && anomaly.venue == Venue::Bybit && anomaly.market == MarketType::Futures
                    && anomaly.field == "filled_quantity" && anomaly.kind == DataErrorKind::Missing
            ));
        }
        shutdown.cancel();
        dispatcher.join().await;
    }

    #[tokio::test]
    async fn explicit_reconcile_does_not_wait_for_the_periodic_interval() {
        let account = AccountScope {
            venue: Venue::Bybit,
            account_id: "main".into(),
        };
        let (fact_sender, _facts) = mpsc::channel::<AccountFact>(4);
        let mirror = Arc::new(AccountMirror::new(fact_sender));
        let supervisor = Arc::new(AccountSupervisor::new(
            AccountSnapshotRequest {
                account,
                instruments: Vec::new(),
            },
            Arc::new(SnapshotStub),
            Arc::new(StreamStub),
            mirror,
            Duration::from_secs(60),
        ));
        let mut status = supervisor.subscribe_status();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            let shutdown = shutdown.clone();
            async move { supervisor.run(shutdown).await }
        });

        while status.borrow_and_update().snapshot_revision == 0 {
            status.changed().await.unwrap();
        }
        supervisor.request_reconcile();
        tokio::time::timeout(Duration::from_secs(1), async {
            while status.borrow_and_update().snapshot_revision < 2 {
                status.changed().await.unwrap();
            }
        })
        .await
        .expect("explicit reconciliation should be immediate");

        shutdown.cancel();
        task.await.unwrap().unwrap();
    }
}
