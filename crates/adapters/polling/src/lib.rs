//! 为 REST 或 REST+WS 公共行情源提供共享轮询生命周期、订阅协调、退避、状态上报和有界帧队列。
//! 价格、辅助和元数据按 instrument 独立调度、限并发且可取消；已停止交易的品种只刷新元数据、跳过行情轮询；另提供一次性 REST 查询（含分钟 K 线、溢价指数与已结算费率历史）和公私有 WS 共用的有界写入。
//! 统一帧保留源时间与有符号接收差值，供共享 Store 精确还原本机到达时间。
//! 交易所 Source 输入原生响应并输出统一帧/元数据；本 crate 不认识 wire 字段，也不处理账户、订单或 Store 实现。

pub mod clock;
pub mod public_ws;
pub mod rest;
pub mod websocket;
pub mod websocket_rpc;

use arb_domain::{
    HistoricalRatePoint, InstrumentMetadata, InstrumentTradingStatus, KlinePoint, MarketFrame,
    MarketFrameError, MarketType, ReferenceData, Subscription, TickType, Venue,
    data_anomaly::DataParseError, market_pair_id,
};
use arb_ports::{
    AdapterCommand, AdapterState, AdapterStatus, MarketDataAdapter, MarketStoreWriter,
    RateHistoryKind, RateHistoryUnsupported,
};
use async_trait::async_trait;
use reqwest::Client;
use rust_decimal::Decimal;
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

pub type SourceError = Box<dyn Error + Send + Sync>;

/// A public REST/WS payload was received, but one required exchange field could not be
/// normalized. The shared polling/runtime boundary uses this typed wrapper to report and drop
/// the row/frame without turning a bad market update into a transport reconnect.
#[derive(Debug, Error)]
#[error("public market data anomaly for {symbol:?}: {error}")]
pub struct PublicDataError {
    pub symbol: Option<String>,
    #[source]
    pub error: DataParseError,
}

const MARKET_QUEUE_CAPACITY: usize = 8192;
const WATCHED_POLL_CONCURRENCY: usize = 16;
pub const PRICE_POLL_INTERVAL: Duration = Duration::from_secs(1);
pub const AUXILIARY_POLL_INTERVAL: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
/// Default metadata refresh; also how soon a delisting is noticed on REST-only sources.
const DEFAULT_METADATA_REFRESH: Duration = Duration::from_mins(30);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
const JITTER_MIN_PER_MILLE: u64 = 800;
const JITTER_MAX_PER_MILLE: u64 = 1_000;

/// Failure retry state shared by REST pollers.
///
/// Failed attempts retry at approximately 1, 2, 4, 8, 16 and 30 seconds. Jitter is downward
/// bounded so the documented 30-second ceiling is never exceeded. A success resets the sequence;
/// callers then schedule their normal field-specific cadence.
#[derive(Debug, Default, Clone, Copy)]
pub struct RetryBackoff {
    failures: u32,
}

impl RetryBackoff {
    #[must_use]
    pub const fn new() -> Self {
        Self { failures: 0 }
    }

    pub fn reset(&mut self) {
        self.failures = 0;
    }

    #[must_use]
    pub fn next_delay(&mut self) -> Duration {
        let nominal = self.next_nominal_delay();
        let per_mille = fastrand::u64(JITTER_MIN_PER_MILLE..=JITTER_MAX_PER_MILLE);
        let jittered_nanos = nominal.as_nanos().saturating_mul(u128::from(per_mille)) / 1_000;
        Duration::from_nanos(u64::try_from(jittered_nanos).unwrap_or(u64::MAX))
    }

    #[must_use]
    pub fn next_nominal_delay(&mut self) -> Duration {
        let seconds = match self.failures {
            0..=4 => 1_u64 << self.failures,
            _ => MAX_RETRY_DELAY.as_secs(),
        };
        self.failures = self.failures.saturating_add(1);
        Duration::from_secs(seconds).min(MAX_RETRY_DELAY)
    }
}

#[must_use]
pub const fn is_price_tick(kind: TickType) -> bool {
    kind.is_price()
}

#[must_use]
pub const fn is_auxiliary_tick(kind: TickType) -> bool {
    !is_price_tick(kind)
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum PollGroup {
    Price,
    Auxiliary,
}

/// Stateless exchange-specific protocol boundary used by the shared polling lifecycle.
///
/// Implementations live in their exchange crate so wire field names never leak into this crate.
#[async_trait]
pub trait PublicMarketSource: Send + Sync + 'static {
    fn venue(&self) -> Venue;
    fn market_type(&self) -> MarketType;
    fn source_name(&self) -> &'static str;

    fn capability_warnings(&self) -> &'static [&'static str] {
        &[]
    }

    fn has_auxiliary_fields(&self) -> bool {
        true
    }

    /// Whether this source owns an additional public WebSocket producer.
    ///
    /// The default keeps REST-only sources on the shared polling lifecycle. Hybrid sources use
    /// the same desired-subscription watch and bounded frame queue for both producers.
    fn has_realtime_stream(&self) -> bool {
        false
    }

    /// Whether the shared REST watched lane owns this cadence group.
    ///
    /// Sources whose reference implementation batches watched instruments across several
    /// exchange partitions may disable this and run the exact batch scheduler from `stream`.
    fn has_watched_poll(&self, _group: PollGroup) -> bool {
        true
    }

    /// Selects fields emitted by the watched lane for one cadence group.
    ///
    /// Most exchanges separate fast prices from slower auxiliary fields. Sources such as Kraken
    /// return arbitern's complete ticker record atomically and override this hook accordingly.
    fn include_watched_tick(&self, group: PollGroup, kind: TickType) -> bool {
        match group {
            PollGroup::Price => is_price_tick(kind),
            PollGroup::Auxiliary => is_auxiliary_tick(kind),
        }
    }

    /// Successful cadence for the watched lane.
    fn watched_poll_interval(&self, group: PollGroup) -> Duration {
        match group {
            PollGroup::Price => PRICE_POLL_INTERVAL,
            PollGroup::Auxiliary => AUXILIARY_POLL_INTERVAL,
        }
    }

    async fn stream(
        &self,
        _desired_rx: watch::Receiver<HashSet<Subscription>>,
        _market_tx: mpsc::Sender<MarketFrame>,
        _lifecycle: LifecycleReporter,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        shutdown.cancelled().await;
        Ok(())
    }

    /// Fetches one instrument's cadence group. `request_started_ns` is not receipt time:
    /// sources must capture the local timestamp after reading each HTTP response body.
    async fn poll(
        &self,
        client: &Client,
        subscriptions: &HashSet<Subscription>,
        request_started_ns: i64,
        group: PollGroup,
    ) -> Result<Vec<MarketFrame>, SourceError>;

    async fn fetch_instrument_metadata(
        &self,
        client: &Client,
        subscription: &Subscription,
        received_timestamp_ns: i64,
    ) -> Result<InstrumentMetadata, SourceError>;

    /// Refresh of changing public rules and trading status, using the existing metadata lane.
    /// The default lets a delisting or suspension be noticed while the product stays subscribed.
    fn metadata_refresh_interval(&self) -> Option<Duration> {
        Some(DEFAULT_METADATA_REFRESH)
    }

    async fn fetch_rest_price(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<Decimal, SourceError> {
        let frames = self
            .poll(
                client,
                &HashSet::from([subscription.clone()]),
                received,
                PollGroup::Price,
            )
            .await?;
        rest_last_price(&frames, subscription)
    }

    /// One-shot settled funding history for card estimates; products without it return unknown.
    async fn fetch_funding_quote(
        &self,
        _client: &Client,
        _subscription: &Subscription,
        _target_ns: i64,
    ) -> Result<Option<arb_domain::FundingRateQuote>, SourceError> {
        Ok(None)
    }

    /// Reads closed one-minute trade candles for the inclusive/exclusive open-time window.
    async fn fetch_minute_candles(
        &self,
        _client: &Client,
        _subscription: &Subscription,
        _from_ns: i64,
        _to_ns: i64,
    ) -> Result<Vec<KlinePoint>, SourceError> {
        Err(Box::new(arb_ports::MinuteCandlesUnsupported))
    }

    /// One-shot premium-index or settled-funding history; markets without a native source say so.
    async fn fetch_rate_history(
        &self,
        _client: &Client,
        _subscription: &Subscription,
        kind: RateHistoryKind,
        _from_ns: i64,
        _to_ns: i64,
    ) -> Result<Vec<HistoricalRatePoint>, SourceError> {
        Err(Box::new(RateHistoryUnsupported(kind)))
    }
}

/// Extracts only the requested instrument's REST last price, never a BBO substitute.
///
/// # Errors
/// Returns an error when the requested instrument has no positive last price.
pub fn rest_last_price(
    frames: &[MarketFrame],
    subscription: &Subscription,
) -> Result<Decimal, SourceError> {
    let pair = market_pair_id(
        subscription.venue,
        subscription.market_type,
        &subscription.instrument,
    );
    frames
        .iter()
        .filter(|frame| frame.pair_id == pair)
        .flat_map(MarketFrame::values)
        .find(|tick| tick.kind == TickType::LastPrice && tick.value() > Decimal::ZERO)
        .map(|tick| tick.value())
        .ok_or_else(|| "REST snapshot has no positive last price".into())
}

#[derive(Debug, Default)]
struct LifecycleState {
    connected: bool,
    epoch: u64,
    desired: HashSet<Subscription>,
    active: HashSet<Subscription>,
}

/// Coordinates truthful connection and subscription status across REST and optional WS producers.
#[derive(Clone)]
pub struct LifecycleReporter {
    venue: Venue,
    market_type: MarketType,
    status: mpsc::Sender<AdapterStatus>,
    state: Arc<Mutex<LifecycleState>>,
}

impl LifecycleReporter {
    /// Builds an isolated reporter, also usable by standalone public-stream diagnostics.
    #[must_use]
    pub fn new(venue: Venue, market_type: MarketType, status: mpsc::Sender<AdapterStatus>) -> Self {
        Self {
            venue,
            market_type,
            status,
            state: Arc::new(Mutex::new(LifecycleState::default())),
        }
    }

    pub fn report(&self, state: AdapterState) {
        let _ = self.status.try_send(AdapterStatus {
            venue: self.venue,
            market_type: self.market_type,
            state,
        });
    }

    pub fn connected(&self) {
        let epoch = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if state.connected {
                return;
            }
            state.connected = true;
            state.epoch = state.epoch.saturating_add(1);
            state.epoch
        };
        self.report(AdapterState::Connected { epoch });
    }

    pub fn reconnecting(&self, delay_ns: u64, reason: String) {
        let should_report = if let Ok(mut state) = self.state.lock() {
            let was_connected = state.connected;
            state.connected = false;
            was_connected
        } else {
            false
        };
        if should_report {
            self.report(AdapterState::Reconnecting { delay_ns, reason });
        }
    }

    fn set_desired(&self, next: HashSet<Subscription>) {
        let removed = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            state.desired = next;
            let removed = state
                .active
                .difference(&state.desired)
                .cloned()
                .collect::<Vec<_>>();
            let desired = state.desired.clone();
            state.active.retain(|item| desired.contains(item));
            removed
        };
        for subscription in removed {
            self.report(AdapterState::Unsubscribed(subscription));
        }
    }

    pub fn observed_instrument(&self, instrument: &str) {
        self.connected();
        let subscriptions = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let newly_active = state
                .desired
                .iter()
                .filter(|item| item.instrument == instrument && !state.active.contains(*item))
                .cloned()
                .collect::<Vec<_>>();
            state.active.extend(newly_active.iter().cloned());
            newly_active
        };
        for subscription in subscriptions {
            self.report(AdapterState::Subscribed(subscription));
        }
    }
}

/// Instruments whose latest metadata says they no longer trade. Pollers skip per-instrument
/// ticker, OI and funding requests for them (the venue rejects those) while the metadata lane
/// keeps refreshing, and log only status transitions instead of one error per request.
#[derive(Debug, Default)]
pub struct HaltedInstruments(Mutex<HashSet<String>>);

impl HaltedInstruments {
    #[must_use]
    pub fn contains(&self, instrument: &str) -> bool {
        self.0
            .lock()
            .is_ok_and(|halted| halted.contains(instrument))
    }

    /// Records the latest trading status of one published metadata entry.
    pub fn note(&self, metadata: &InstrumentMetadata) {
        let halted_now = metadata.trading_status == InstrumentTradingStatus::Halted;
        let changed = self.0.lock().is_ok_and(|mut halted| {
            if halted_now {
                halted.insert(metadata.instrument.clone())
            } else {
                halted.remove(&metadata.instrument)
            }
        });
        if !changed {
            return;
        }
        if halted_now {
            tracing::warn!(
                venue = metadata.venue.as_str(),
                market_type = metadata.market_type.as_str(),
                instrument = %metadata.instrument,
                status = %metadata.status,
                "合约已停止交易，暂停该品种的行情轮询"
            );
        } else {
            tracing::info!(
                venue = metadata.venue.as_str(),
                market_type = metadata.market_type.as_str(),
                instrument = %metadata.instrument,
                status = %metadata.status,
                "合约恢复交易，恢复该品种的行情轮询"
            );
        }
    }
}

/// A physical Adapter lifecycle combining REST snapshots with optional public WebSocket updates.
/// Every instance owns one desired-subscription watch, one bounded frame queue and one consumer.
pub struct PollingAdapter<S> {
    source: S,
    market_tx: mpsc::Sender<MarketFrame>,
    market_rx: Mutex<Option<mpsc::Receiver<MarketFrame>>>,
    status: mpsc::Sender<AdapterStatus>,
    lifecycle: LifecycleReporter,
    /// Instruments whose latest metadata is halted; their price and auxiliary polls are skipped.
    halted: HaltedInstruments,
}

impl<S> PollingAdapter<S>
where
    S: PublicMarketSource,
{
    #[must_use]
    pub fn new(source: S, status: mpsc::Sender<AdapterStatus>) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let (market_tx, market_rx) = mpsc::channel(MARKET_QUEUE_CAPACITY);
        let lifecycle =
            LifecycleReporter::new(source.venue(), source.market_type(), status.clone());
        Self {
            source,
            market_tx,
            market_rx: Mutex::new(Some(market_rx)),
            status,
            lifecycle,
            halted: HaltedInstruments::default(),
        }
    }

    fn report(&self, state: AdapterState) {
        let _ = self.status.try_send(AdapterStatus {
            venue: self.source.venue(),
            market_type: self.source.market_type(),
            state,
        });
    }
}

#[async_trait]
impl<S> MarketDataAdapter for PollingAdapter<S>
where
    S: PublicMarketSource,
{
    fn venue(&self) -> Venue {
        self.source.venue()
    }

    fn market_type(&self) -> MarketType {
        self.source.market_type()
    }

    fn take_realtime_receiver(&self) -> Option<mpsc::Receiver<MarketFrame>> {
        self.market_rx.lock().ok()?.take()
    }

    async fn fetch_instrument_metadata(
        &self,
        subscription: &Subscription,
    ) -> Result<InstrumentMetadata, SourceError> {
        if subscription.venue != self.venue()
            || subscription.market_type != self.market_type()
            || subscription.instrument.trim().is_empty()
        {
            return Err("invalid instrument metadata subscription".into());
        }
        let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        let rules = self
            .source
            .fetch_instrument_metadata(&client, subscription, unix_timestamp_ns()?)
            .await?;
        if rules.venue != subscription.venue
            || rules.market_type != subscription.market_type
            || rules.instrument != subscription.instrument
        {
            return Err("Invalid instrument metadata identity".into());
        }
        Ok(rules)
    }

    async fn fetch_rest_snapshot(
        &self,
        subscription: &Subscription,
    ) -> Result<(InstrumentMetadata, Decimal), SourceError> {
        if subscription.venue != self.venue() || subscription.market_type != self.market_type() {
            return Err("REST snapshot route mismatch".into());
        }
        let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        let received = unix_timestamp_ns()?;
        let (rules, price) = tokio::try_join!(
            self.fetch_instrument_metadata(subscription),
            self.source
                .fetch_rest_price(&client, subscription, received),
        )?;
        if price <= Decimal::ZERO {
            return Err("Invalid REST snapshot identity or price".into());
        }
        Ok((rules, price))
    }

    async fn fetch_funding_quote(
        &self,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Result<Option<arb_domain::FundingRateQuote>, SourceError> {
        if subscription.venue != self.venue() || subscription.market_type != self.market_type() {
            return Err("funding history route mismatch".into());
        }
        let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        self.source
            .fetch_funding_quote(&client, subscription, target_ns)
            .await
    }

    async fn fetch_minute_candles(
        &self,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, SourceError> {
        if subscription.venue != self.venue() || subscription.market_type != self.market_type() {
            return Err("minute history route mismatch".into());
        }
        let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        self.source
            .fetch_minute_candles(&client, subscription, from_ns, to_ns)
            .await
    }

    async fn fetch_rate_history(
        &self,
        subscription: &Subscription,
        kind: RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<HistoricalRatePoint>, SourceError> {
        if subscription.venue != self.venue() || subscription.market_type != self.market_type() {
            return Err("rate history route mismatch".into());
        }
        let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        self.source
            .fetch_rate_history(&client, subscription, kind, from_ns, to_ns)
            .await
    }

    async fn run(
        self: Arc<Self>,
        mut commands: mpsc::Receiver<AdapterCommand>,
        market_store: Arc<dyn MarketStoreWriter>,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        let client = Client::builder().timeout(REQUEST_TIMEOUT).build()?;
        let (desired_tx, desired_rx) = watch::channel(HashSet::new());
        let local_shutdown = CancellationToken::new();

        self.report(AdapterState::Connecting);
        for warning in self.source.capability_warnings() {
            self.report(AdapterState::ProtocolError((*warning).to_owned()));
        }

        let realtime_task = tokio::spawn(run_realtime(
            Arc::clone(&self),
            client,
            desired_rx.clone(),
            local_shutdown.clone(),
        ));
        let stream_task = self.source.has_realtime_stream().then(|| {
            tokio::spawn(run_stream(
                Arc::clone(&self),
                desired_rx.clone(),
                local_shutdown.clone(),
            ))
        });
        let reference_task = tokio::spawn(run_reference(
            Arc::clone(&self),
            Client::builder().timeout(REQUEST_TIMEOUT).build()?,
            desired_rx,
            market_store,
            local_shutdown.clone(),
        ));

        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                command = commands.recv() => match command {
                    Some(AdapterCommand::SetDesiredSubscriptions { subscriptions }) => {
                        self.lifecycle.set_desired(subscriptions.clone());
                        desired_tx.send_replace(subscriptions);
                    }
                    Some(AdapterCommand::Shutdown) | None => break,
                }
            }
        }

        local_shutdown.cancel();
        let _ = realtime_task.await;
        if let Some(task) = stream_task {
            let _ = task.await;
        }
        let _ = reference_task.await;
        self.report(AdapterState::Stopped);
        Ok(())
    }
}

async fn run_stream<S>(
    adapter: Arc<PollingAdapter<S>>,
    desired_rx: watch::Receiver<HashSet<Subscription>>,
    shutdown: CancellationToken,
) where
    S: PublicMarketSource,
{
    if let Err(error) = adapter
        .source
        .stream(
            desired_rx,
            adapter.market_tx.clone(),
            adapter.lifecycle.clone(),
            shutdown.clone(),
        )
        .await
        && !shutdown.is_cancelled()
    {
        let message = format!("{} 公开行情流异常：{error}", adapter.source.source_name());
        adapter.report(AdapterState::ProtocolError(message.clone()));
        tracing::warn!(
            venue = adapter.source.venue().as_str(),
            market_type = adapter.source.market_type().as_str(),
            %message,
            "公开行情流异常停止"
        );
    }
}

async fn run_realtime<S>(
    adapter: Arc<PollingAdapter<S>>,
    client: Client,
    desired_rx: watch::Receiver<HashSet<Subscription>>,
    shutdown: CancellationToken,
) where
    S: PublicMarketSource,
{
    // Price and auxiliary polling share desired ownership and the frame queue, but their
    // network waits must not share a lifetime: a slow auxiliary response cannot delay the next
    // BBO attempt. A child token keeps the two loops' terminal conditions symmetric, so an
    // unexpected queue/watch closure still ends the realtime lane as it did before the split.
    let group_shutdown = shutdown.child_token();
    let price = run_realtime_group(
        Arc::clone(&adapter),
        client.clone(),
        desired_rx.clone(),
        group_shutdown.clone(),
        PollGroup::Price,
    );
    let auxiliary = run_realtime_group(
        adapter,
        client,
        desired_rx,
        group_shutdown,
        PollGroup::Auxiliary,
    );
    tokio::join!(price, auxiliary);
}

async fn run_realtime_group<S>(
    adapter: Arc<PollingAdapter<S>>,
    client: Client,
    desired_rx: watch::Receiver<HashSet<Subscription>>,
    shutdown: CancellationToken,
    group: PollGroup,
) where
    S: PublicMarketSource,
{
    rest::run_poll_jobs(
        desired_rx,
        |desired| {
            if !watched_group_enabled(&adapter, desired, group) {
                return Vec::new();
            }
            instrument_groups(desired)
        },
        Some(adapter.source.watched_poll_interval(group)),
        WATCHED_POLL_CONCURRENCY,
        shutdown.clone(),
        |(instrument, subscriptions)| async {
            match poll_instrument(
                &adapter,
                &client,
                instrument,
                subscriptions,
                group,
                &shutdown,
            )
            .await
            {
                PollAttempt::Succeeded => true,
                PollAttempt::Failed => false,
                PollAttempt::Closed => {
                    shutdown.cancel();
                    false
                }
            }
        },
    )
    .await;
}

fn watched_group_enabled<S>(
    adapter: &PollingAdapter<S>,
    desired: &HashSet<Subscription>,
    group: PollGroup,
) -> bool
where
    S: PublicMarketSource,
{
    if desired.is_empty() {
        return false;
    }
    match group {
        PollGroup::Price => adapter.source.has_watched_poll(PollGroup::Price),
        PollGroup::Auxiliary => {
            adapter.source.has_auxiliary_fields()
                && adapter.source.has_watched_poll(PollGroup::Auxiliary)
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum PollAttempt {
    Succeeded,
    Failed,
    Closed,
}

fn instrument_groups(desired: &HashSet<Subscription>) -> Vec<(String, HashSet<Subscription>)> {
    let mut by_instrument = HashMap::<String, HashSet<Subscription>>::new();
    for subscription in desired {
        by_instrument
            .entry(subscription.instrument.clone())
            .or_default()
            .insert(subscription.clone());
    }
    let mut groups = by_instrument.into_iter().collect::<Vec<_>>();
    groups.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    groups
}

async fn poll_instrument<S>(
    adapter: &PollingAdapter<S>,
    client: &Client,
    instrument: String,
    subscriptions: HashSet<Subscription>,
    group: PollGroup,
    shutdown: &CancellationToken,
) -> PollAttempt
where
    S: PublicMarketSource,
{
    if adapter.halted.contains(&instrument) {
        // Delisted/settling products reject ticker, OI and funding queries; metadata refresh
        // keeps watching for a return to trading.
        return PollAttempt::Succeeded;
    }
    let received = match unix_timestamp_ns() {
        Ok(value) => value,
        Err(error) => {
            adapter.report(AdapterState::ProtocolError(error.to_string()));
            return PollAttempt::Failed;
        }
    };
    let poll_result = tokio::select! {
        () = shutdown.cancelled() => return PollAttempt::Closed,
        result = adapter.source.poll(client, &subscriptions, received, group) => result,
    };
    let frames = match poll_result {
        Ok(frames) => frames,
        Err(error) => {
            if let Some(data_error) = error.downcast_ref::<PublicDataError>() {
                adapter.report(AdapterState::DataAnomaly {
                    symbol: data_error.symbol.clone(),
                    error: data_error.error,
                });
                return PollAttempt::Succeeded;
            }
            let message = format!(
                "{} 行情轮询 {instrument} 失败：{error}",
                adapter.source.source_name()
            );
            adapter.report(AdapterState::ProtocolError(message.clone()));
            tracing::warn!(
                venue = adapter.source.venue().as_str(),
                market_type = adapter.source.market_type().as_str(),
                %instrument,
                %message,
                "单市场行情轮询失败"
            );
            return PollAttempt::Failed;
        }
    };

    let mut emitted = false;
    for frame in frames {
        let Some(frame) =
            frame.filter_values(|kind| adapter.source.include_watched_tick(group, kind))
        else {
            continue;
        };
        let send_failed = tokio::select! {
            () = shutdown.cancelled() => return PollAttempt::Closed,
            result = adapter.market_tx.send(frame) => result.is_err(),
        };
        if send_failed {
            return PollAttempt::Closed;
        }
        emitted = true;
    }
    if emitted {
        adapter.lifecycle.observed_instrument(&instrument);
    } else {
        adapter.lifecycle.connected();
    }
    PollAttempt::Succeeded
}

async fn run_reference<S>(
    adapter: Arc<PollingAdapter<S>>,
    client: Client,
    desired_rx: watch::Receiver<HashSet<Subscription>>,
    market_store: Arc<dyn MarketStoreWriter>,
    shutdown: CancellationToken,
) where
    S: PublicMarketSource,
{
    rest::run_poll_jobs(
        desired_rx,
        instrument_groups,
        adapter.source.metadata_refresh_interval(),
        WATCHED_POLL_CONCURRENCY,
        shutdown.clone(),
        |(_, subscriptions)| {
            let (adapter, client, market_store, shutdown) =
                (&adapter, &client, &market_store, &shutdown);
            async move {
                matches!(
                    publish_metadata(adapter, client, market_store, &subscriptions, shutdown).await,
                    MetadataAttempt::Succeeded
                )
            }
        },
    )
    .await;
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum MetadataAttempt {
    Succeeded,
    Failed,
    Closed,
}

async fn publish_metadata<S>(
    adapter: &PollingAdapter<S>,
    client: &Client,
    market_store: &Arc<dyn MarketStoreWriter>,
    desired: &HashSet<Subscription>,
    shutdown: &CancellationToken,
) -> MetadataAttempt
where
    S: PublicMarketSource,
{
    let Ok(received) = unix_timestamp_ns() else {
        return MetadataAttempt::Failed;
    };
    let mut subscriptions = desired.iter().collect::<Vec<_>>();
    subscriptions.sort_unstable_by(|left, right| left.instrument.cmp(&right.instrument));
    subscriptions.dedup_by(|left, right| left.instrument == right.instrument);
    let mut failed = false;
    for subscription in subscriptions {
        let result = tokio::select! {
            () = shutdown.cancelled() => return MetadataAttempt::Closed,
            result = adapter.source.fetch_instrument_metadata(client, subscription, received) => result,
        };
        match result {
            Ok(metadata) => {
                adapter.lifecycle.connected();
                adapter.halted.note(&metadata);
                market_store
                    .write(ReferenceData::Instrument(Box::new(metadata)))
                    .await;
            }
            Err(error) => {
                failed = true;
                if let Some(error) = find_data_parse_error(error.as_ref()) {
                    market_store
                        .reject_instrument_metadata(
                            subscription.venue,
                            subscription.market_type,
                            &subscription.instrument,
                            error,
                        )
                        .await;
                    continue;
                }
                let message = format!(
                    "{} 元数据 {} 获取失败：{error}",
                    adapter.source.source_name(),
                    subscription.instrument,
                );
                adapter.report(AdapterState::ProtocolError(message.clone()));
                tracing::warn!(
                    venue = adapter.source.venue().as_str(),
                    market_type = adapter.source.market_type().as_str(),
                    instrument = %subscription.instrument,
                    %message,
                    "市场元数据获取失败"
                );
            }
        }
    }
    if failed {
        MetadataAttempt::Failed
    } else {
        MetadataAttempt::Succeeded
    }
}

fn find_data_parse_error(error: &(dyn Error + 'static)) -> Option<DataParseError> {
    if let Some(error) = error.downcast_ref::<DataParseError>() {
        return Some(*error);
    }
    error.source().and_then(find_data_parse_error)
}

/// Builds one or more fixed frames while retaining the caller's semantic grouping order.
///
/// # Errors
///
/// Returns an error when a chunk violates the fixed `MarketFrame` contract.
pub fn frames(
    venue: Venue,
    market_type: MarketType,
    instrument: &str,
    source_sequence: Option<u64>,
    time_ns: i64,
    received_timestamp_ns: i64,
    values: &[(TickType, Decimal)],
) -> Result<Vec<MarketFrame>, PollingError> {
    let pair_id = market_pair_id(venue, market_type, instrument);
    let timeliness = received_timestamp_ns.saturating_sub(time_ns);
    values
        .chunks(4)
        .map(|chunk| match chunk {
            [a] => MarketFrame::new(pair_id, source_sequence, time_ns, timeliness, [*a]),
            [a, b] => MarketFrame::new(pair_id, source_sequence, time_ns, timeliness, [*a, *b]),
            [a, b, c] => {
                MarketFrame::new(pair_id, source_sequence, time_ns, timeliness, [*a, *b, *c])
            }
            [a, b, c, d] => MarketFrame::new(
                pair_id,
                source_sequence,
                time_ns,
                timeliness,
                [*a, *b, *c, *d],
            ),
            _ => unreachable!("chunks(4) never yields another length"),
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(PollingError::Frame)
}

/// Maps exchange premium-index candles to rate points: each minute's close at its open time,
/// the same bucket a live sample taken during that minute falls into.
#[must_use]
pub fn kline_close_points(points: Vec<KlinePoint>) -> Vec<HistoricalRatePoint> {
    points
        .into_iter()
        .map(|point| HistoricalRatePoint {
            time: point.open_time,
            value: point.close,
        })
        .collect()
}

/// Derives `(mark - index) / index` using checked Decimal arithmetic.
///
/// # Errors
///
/// Returns an error for a zero index or arithmetic overflow.
pub fn premium_index(mark: Decimal, index: Decimal) -> Result<Decimal, PollingError> {
    if index.is_zero() {
        return Err(PollingError::ZeroIndexPrice);
    }
    mark.checked_sub(index)
        .and_then(|basis| basis.checked_div(index))
        .ok_or(PollingError::DecimalOverflow)
}

/// Converts an integer millisecond value into nanoseconds.
///
/// # Errors
///
/// Returns an error when the result is outside `i64`.
pub fn milliseconds_to_nanoseconds(value: i64) -> Result<i64, PollingError> {
    value
        .checked_mul(1_000_000)
        .ok_or(PollingError::TimestampOutOfRange(value))
}

/// Converts an integer second value into nanoseconds.
///
/// # Errors
///
/// Returns an error when the result is outside `i64`.
pub fn seconds_to_nanoseconds(value: i64) -> Result<i64, PollingError> {
    value
        .checked_mul(1_000_000_000)
        .ok_or(PollingError::TimestampOutOfRange(value))
}

/// Returns the current Unix time in nanoseconds.
///
/// # Errors
///
/// Returns an error when the system clock is before the epoch or outside `i64`.
pub fn unix_timestamp_ns() -> Result<i64, PollingError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| PollingError::ClockBeforeEpoch)?;
    i64::try_from(duration.as_nanos()).map_err(|_| PollingError::ClockOutOfRange)
}

#[must_use]
pub fn split_symbol<'a>(instrument: &'a str, separators: &[char]) -> (&'a str, &'a str) {
    const QUOTES: [&str; 7] = ["USDT", "USDC", "FDUSD", "USD", "BTC", "ETH", "EUR"];
    if let Some((base, quote)) = instrument.rsplit_once(separators) {
        return (base, quote);
    }
    for quote in QUOTES {
        if let Some(base) = instrument.strip_suffix(quote)
            && !base.is_empty()
        {
            return (base, quote);
        }
    }
    (instrument, "UNKNOWN")
}

#[derive(Debug, Error)]
pub enum PollingError {
    #[error(transparent)]
    Frame(#[from] MarketFrameError),
    #[error("timestamp cannot be represented as nanoseconds: {0}")]
    TimestampOutOfRange(i64),
    #[error("system clock is before Unix epoch")]
    ClockBeforeEpoch,
    #[error("system clock is outside i64 nanoseconds")]
    ClockOutOfRange,
    #[error("index price is zero")]
    ZeroIndexPrice,
    #[error("decimal arithmetic overflow")]
    DecimalOverflow,
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{MarketChannel, TICK_TYPE_COUNT};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::{sync::Notify, time};

    fn subscription(instrument: &str) -> Subscription {
        Subscription {
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: instrument.into(),
            channel: MarketChannel::BestBidAsk,
        }
    }

    #[test]
    fn frames_preserve_receive_time_with_older_or_future_source_times() {
        let received = 100_000_000_000;
        for source in [
            received - 60_000_000_000,
            received,
            received + 60_000_000_000,
        ] {
            let result = frames(
                Venue::Bybit,
                MarketType::Futures,
                "BTCUSDT",
                None,
                source,
                received,
                &[
                    (TickType::BidPrice, Decimal::ONE),
                    (TickType::BidSize, Decimal::ONE),
                    (TickType::AskPrice, Decimal::TWO),
                    (TickType::AskSize, Decimal::ONE),
                    (TickType::LastPrice, Decimal::ONE),
                ],
            )
            .unwrap();
            assert_eq!(result.len(), 2);
            for frame in result {
                assert_eq!(frame.time_ns, source);
                assert_eq!(frame.time_ns + frame.timeliness_ns, received);
            }
        }
    }

    #[test]
    fn retry_backoff_uses_bounded_documented_sequence_and_resets() {
        let mut backoff = RetryBackoff::new();
        let delays = (0..7)
            .map(|_| backoff.next_nominal_delay())
            .collect::<Vec<_>>();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30].map(Duration::from_secs));

        backoff.reset();
        assert_eq!(backoff.next_nominal_delay(), Duration::from_secs(1));
    }

    #[test]
    fn retry_jitter_never_exceeds_nominal_or_thirty_second_ceiling() {
        let mut backoff = RetryBackoff::new();
        for nominal_seconds in [1_u64, 2, 4, 8, 16, 30, 30] {
            let delay = backoff.next_delay();
            assert!(delay >= Duration::from_millis(nominal_seconds * 800));
            assert!(delay <= Duration::from_secs(nominal_seconds));
            assert!(delay <= MAX_RETRY_DELAY);
        }
    }

    #[test]
    fn field_groups_are_complete_and_disjoint() {
        for index in 0..TICK_TYPE_COUNT {
            let kind = match index {
                0 => TickType::LastPrice,
                1 => TickType::AskPrice,
                2 => TickType::AskSize,
                3 => TickType::BidPrice,
                4 => TickType::BidSize,
                5 => TickType::MarkPrice,
                6 => TickType::IndexPrice,
                7 => TickType::PremiumIndex,
                8 => TickType::BaseVolume,
                9 => TickType::QuoteVolume,
                10 => TickType::BaseOpenInterest,
                11 => TickType::QuoteOpenInterest,
                12 => TickType::SettleInterval,
                13 => TickType::SettleTimeNext,
                14 => TickType::FundingRateNext,
                15 => TickType::FundingRateUpper,
                16 => TickType::FundingRateLower,
                17 => TickType::InterestBaseRateNext,
                18 => TickType::InterestQuoteRateNext,
                _ => unreachable!(),
            };
            assert_ne!(is_price_tick(kind), is_auxiliary_tick(kind));
        }
    }

    #[test]
    fn lifecycle_does_not_claim_subscription_before_market_observation() {
        let (status_tx, mut status_rx) = mpsc::channel(8);
        let lifecycle = LifecycleReporter::new(Venue::Gate, MarketType::Spot, status_tx);
        lifecycle.set_desired(HashSet::from([subscription("BTC_USDT")]));
        assert!(status_rx.try_recv().is_err());

        lifecycle.connected();
        assert!(matches!(
            status_rx.try_recv().unwrap().state,
            AdapterState::Connected { epoch: 1 }
        ));
        assert!(status_rx.try_recv().is_err());

        lifecycle.observed_instrument("BTC_USDT");
        assert!(matches!(
            status_rx.try_recv().unwrap().state,
            AdapterState::Subscribed(item) if item.instrument == "BTC_USDT"
        ));
    }

    struct IsolatedSource;

    #[tokio::test]
    async fn rest_snapshot_needs_no_subscription_and_publishes_nothing() {
        let (status_tx, mut status_rx) = mpsc::channel(8);
        let adapter = PollingAdapter::new(IsolatedSource, status_tx);
        let mut frames_rx = adapter.take_realtime_receiver().unwrap();
        let target = subscription("BTC_USDT");
        let (rules, price) = adapter.fetch_rest_snapshot(&target).await.unwrap();
        assert_eq!(price, Decimal::TWO); // LastPrice, not the different bid.
        assert_eq!(rules.instrument, target.instrument);
        assert!(status_rx.try_recv().is_err());
        assert!(frames_rx.try_recv().is_err());
        assert!(
            adapter
                .fetch_rest_snapshot(&subscription("BAD_USDT"))
                .await
                .is_err()
        );
        let wrong = Subscription {
            venue: Venue::Bybit,
            ..target.clone()
        };
        assert!(adapter.fetch_rest_snapshot(&wrong).await.is_err());
        assert!(adapter.fetch_instrument_metadata(&wrong).await.is_err());
        assert!(
            adapter
                .fetch_instrument_metadata(&subscription(""))
                .await
                .is_err()
        );
        let no_rest_price = subscription("WS_ONLY_USDT");
        assert_eq!(
            adapter
                .fetch_instrument_metadata(&no_rest_price)
                .await
                .unwrap()
                .instrument,
            no_rest_price.instrument
        );
        assert!(adapter.fetch_rest_snapshot(&no_rest_price).await.is_err());
        assert!(status_rx.try_recv().is_err());
        assert!(frames_rx.try_recv().is_err());
        let bbo_only = frames(
            Venue::Gate,
            MarketType::Spot,
            "BTC_USDT",
            None,
            1,
            1,
            &[(TickType::BidPrice, Decimal::ONE)],
        )
        .unwrap();
        assert!(rest_last_price(&bbo_only, &target).is_err());
    }

    #[derive(Default)]
    struct MetadataAnomalyStore {
        writes: AtomicUsize,
        rejections: Mutex<Vec<(Venue, MarketType, String, DataParseError)>>,
    }

    #[derive(Debug, Error)]
    #[error("wrapped metadata anomaly")]
    struct WrappedMetadataAnomaly(#[source] DataParseError);

    #[async_trait]
    impl MarketStoreWriter for MetadataAnomalyStore {
        async fn write(&self, _event: ReferenceData) {
            self.writes.fetch_add(1, Ordering::SeqCst);
        }

        async fn reject_instrument_metadata(
            &self,
            venue: Venue,
            market: MarketType,
            instrument: &str,
            error: DataParseError,
        ) {
            self.rejections
                .lock()
                .unwrap()
                .push((venue, market, instrument.to_owned(), error));
        }
    }

    #[tokio::test]
    async fn metadata_data_anomaly_is_rejected_without_publishing_a_bad_spec() {
        let (status_tx, _status_rx) = mpsc::channel(8);
        let adapter = PollingAdapter::new(IsolatedSource, status_tx);
        let store = Arc::new(MetadataAnomalyStore::default());
        let store_port: Arc<dyn MarketStoreWriter> = store.clone();
        let target = subscription("BAD_METADATA_USDT");
        let shutdown = CancellationToken::new();

        let outcome = publish_metadata(
            &adapter,
            &Client::new(),
            &store_port,
            &HashSet::from([target.clone()]),
            &shutdown,
        )
        .await;

        assert_eq!(outcome, MetadataAttempt::Failed);
        assert_eq!(store.writes.load(Ordering::SeqCst), 0);
        assert_eq!(
            store.rejections.lock().unwrap().as_slice(),
            &[(
                target.venue,
                target.market_type,
                target.instrument,
                DataParseError::missing("price_tick"),
            )]
        );
    }

    #[async_trait]
    impl PublicMarketSource for IsolatedSource {
        fn venue(&self) -> Venue {
            Venue::Gate
        }

        fn market_type(&self) -> MarketType {
            MarketType::Spot
        }

        fn source_name(&self) -> &'static str {
            "test source"
        }

        async fn poll(
            &self,
            _client: &Client,
            subscriptions: &HashSet<Subscription>,
            received: i64,
            _group: PollGroup,
        ) -> Result<Vec<MarketFrame>, SourceError> {
            let instrument = &subscriptions.iter().next().unwrap().instrument;
            if instrument == "WS_ONLY_USDT" {
                return Ok(vec![]);
            }
            if instrument == "BAD_USDT" {
                return Err(std::io::Error::other("invalid symbol").into());
            }
            Ok(frames(
                Venue::Gate,
                MarketType::Spot,
                instrument,
                None,
                received,
                received,
                &[
                    (TickType::BidPrice, Decimal::ONE),
                    (TickType::LastPrice, Decimal::TWO),
                ],
            )?)
        }

        async fn fetch_instrument_metadata(
            &self,
            _client: &Client,
            subscription: &Subscription,
            received: i64,
        ) -> Result<InstrumentMetadata, SourceError> {
            if subscription.instrument == "BAD_METADATA_USDT" {
                return Err(Box::new(WrappedMetadataAnomaly(DataParseError::missing(
                    "price_tick",
                ))));
            }
            Ok(InstrumentMetadata {
                pair: arb_domain::market_pair(
                    Venue::Gate,
                    MarketType::Spot,
                    &subscription.instrument,
                ),
                venue: Venue::Gate,
                market_type: MarketType::Spot,
                instrument: subscription.instrument.clone(),
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: None,
                instrument_kind: arb_domain::InstrumentKind::Spot,
                contract_multiplier: None,
                contract_multiplier_asset: None,
                price_tick: Some(Decimal::new(1, 1)),
                quantity_step: Some(Decimal::new(1, 6)),
                min_quantity: Some(Decimal::new(1, 6)),
                max_market_quantity: None,
                min_notional: Some(Decimal::from(3)),
                status: "tradable".into(),
                trading_status: arb_domain::InstrumentTradingStatus::Trading,
                maintenance_margin_tiers: None,
                risk_limit_source: arb_domain::RiskLimitSource::NotApplicable,
                time: received,
                timeliness: 0,
                source: self.source_name().into(),
            })
        }
    }

    #[derive(Clone)]
    struct AuxiliaryBlockedSource {
        auxiliary_started: Arc<Notify>,
        auxiliary_release: Arc<Notify>,
        price_enabled: Arc<AtomicBool>,
    }

    #[async_trait]
    impl PublicMarketSource for AuxiliaryBlockedSource {
        fn venue(&self) -> Venue {
            Venue::Gate
        }

        fn market_type(&self) -> MarketType {
            MarketType::Spot
        }

        fn source_name(&self) -> &'static str {
            "blocked auxiliary test source"
        }

        fn has_watched_poll(&self, group: PollGroup) -> bool {
            match group {
                PollGroup::Price => self.price_enabled.load(Ordering::Acquire),
                PollGroup::Auxiliary => true,
            }
        }

        async fn poll(
            &self,
            _client: &Client,
            subscriptions: &HashSet<Subscription>,
            received: i64,
            group: PollGroup,
        ) -> Result<Vec<MarketFrame>, SourceError> {
            let instrument = &subscriptions.iter().next().unwrap().instrument;
            if group == PollGroup::Auxiliary {
                self.auxiliary_started.notify_one();
                self.auxiliary_release.notified().await;
                return Ok(Vec::new());
            }
            Ok(frames(
                Venue::Gate,
                MarketType::Spot,
                instrument,
                None,
                received,
                received,
                &[(TickType::BidPrice, Decimal::ONE)],
            )?)
        }

        async fn fetch_instrument_metadata(
            &self,
            _client: &Client,
            _subscription: &Subscription,
            _received: i64,
        ) -> Result<InstrumentMetadata, SourceError> {
            Err(std::io::Error::other("metadata is not used by this test").into())
        }
    }

    #[tokio::test]
    async fn auxiliary_poll_wait_does_not_block_price_and_cancel_joins_both_groups() {
        let source = AuxiliaryBlockedSource {
            auxiliary_started: Arc::new(Notify::new()),
            auxiliary_release: Arc::new(Notify::new()),
            price_enabled: Arc::new(AtomicBool::new(false)),
        };
        let (status_tx, _status_rx) = mpsc::channel(16);
        let adapter = Arc::new(PollingAdapter::new(source.clone(), status_tx));
        let mut market_rx = adapter.take_realtime_receiver().unwrap();
        let (desired_tx, desired_rx) = watch::channel(HashSet::new());
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(run_realtime(
            Arc::clone(&adapter),
            Client::new(),
            desired_rx,
            shutdown.clone(),
        ));
        let desired = HashSet::from([subscription("BTC_USDT")]);
        let auxiliary_started = source.auxiliary_started.notified();
        desired_tx.send(desired.clone()).unwrap();
        auxiliary_started.await;

        // Re-publish the same desired set only to open the mocked price lane. The old combined
        // loop remains inside Auxiliary::poll here, while the split loops can emit this frame.
        source.price_enabled.store(true, Ordering::Release);
        desired_tx.send_replace(desired);
        let price_result = time::timeout(Duration::from_secs(1), market_rx.recv()).await;

        shutdown.cancel();
        let joined = time::timeout(Duration::from_secs(1), task).await;
        let price_frame = price_result
            .expect("price lane should not wait for auxiliary")
            .expect("price lane should emit a frame");
        assert!(
            price_frame
                .values()
                .iter()
                .any(|value| value.kind == TickType::BidPrice)
        );
        joined
            .expect("realtime groups should join after cancellation")
            .expect("realtime task should not panic");
    }

    #[tokio::test]
    async fn one_invalid_instrument_does_not_discard_other_frames() {
        let (status_tx, mut status_rx) = mpsc::channel(16);
        let adapter = PollingAdapter::new(IsolatedSource, status_tx);
        let mut market_rx = adapter.market_rx.lock().unwrap().take().unwrap();
        let desired = HashSet::from([subscription("BAD_USDT"), subscription("BTC_USDT")]);
        adapter.lifecycle.set_desired(desired.clone());

        let client = Client::new();
        let shutdown = CancellationToken::new();
        let (bad, good) = tokio::join!(
            poll_instrument(
                &adapter,
                &client,
                "BAD_USDT".into(),
                HashSet::from([subscription("BAD_USDT")]),
                PollGroup::Price,
                &shutdown,
            ),
            poll_instrument(
                &adapter,
                &client,
                "BTC_USDT".into(),
                HashSet::from([subscription("BTC_USDT")]),
                PollGroup::Price,
                &shutdown,
            )
        );

        assert_eq!(bad, PollAttempt::Failed);
        assert_eq!(good, PollAttempt::Succeeded);
        assert!(market_rx.try_recv().is_ok());
        let states = std::iter::from_fn(|| status_rx.try_recv().ok())
            .map(|status| status.state)
            .collect::<Vec<_>>();
        assert!(states.iter().any(|state| matches!(
            state,
            AdapterState::ProtocolError(message) if message.contains("BAD_USDT")
        )));
        assert!(states.iter().any(|state| matches!(
            state,
            AdapterState::Subscribed(item) if item.instrument == "BTC_USDT"
        )));
        assert!(!states.iter().any(|state| matches!(
            state,
            AdapterState::Subscribed(item) if item.instrument == "BAD_USDT"
        )));
    }
}
