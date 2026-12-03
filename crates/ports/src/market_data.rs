//! 公共行情 Adapter 的命令、状态上报、运行生命周期和 Store 写入契约。
//! 输入是原子订阅计划、取消信号或一次性公开查询（含分钟 K 线、溢价指数与已结算资金费率历史），
//! 输出统一行情/规则、状态和有界队列；运行任务由调用方回收。
//! 外部 wire 协议解析、订阅所有权决策、行情存储实现和策略/账户处理不属于本模块。

use arb_domain::{
    HistoricalRatePoint, InstrumentMetadata, KlinePoint, MarketFrame, MarketType, ReferenceData,
    Subscription, Venue,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub enum AdapterCommand {
    /// 原子替换明确币对的行情订阅；空集合表示该 Adapter 不再拥有行情工作。
    SetDesiredSubscriptions {
        subscriptions: HashSet<Subscription>,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum AdapterState {
    Connecting,
    Connected {
        epoch: u64,
    },
    Subscribed(Subscription),
    Unsubscribed(Subscription),
    Reconnecting {
        delay_ns: u64,
        reason: String,
    },
    ProtocolError(String),
    DataAnomaly {
        symbol: Option<String>,
        error: arb_domain::data_anomaly::DataParseError,
    },
    Stopped,
}

/// One-shot public rate history used only for chart backfill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateHistoryKind {
    /// Exchange-published premium index samples: 1m close, or the venue's native sampling.
    PremiumIndex,
    /// Settled funding rates, one point per settlement; never a predicted rate.
    SettledFunding,
}

/// The market has no public history of the requested kind; callers must not derive one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("public {0:?} history is unsupported for this market")]
pub struct RateHistoryUnsupported(pub RateHistoryKind);

/// This product has no public native one-minute candle source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("public minute candles are unavailable for this market")]
pub struct MinuteCandlesUnsupported;

#[derive(Debug, Clone)]
pub struct AdapterStatus {
    pub venue: Venue,
    pub market_type: MarketType,
    pub state: AdapterState,
}

/// Adapter-facing write port for variable-size market snapshots.
///
/// Implementations own storage semantics. Adapters only normalize external
/// payloads and write the resulting domain event through this port.
#[async_trait]
pub trait MarketStoreWriter: Send + Sync {
    async fn write(&self, event: ReferenceData);

    /// Rejects malformed trading rules while preserving the last usable spec for reductions.
    async fn reject_instrument_metadata(
        &self,
        _venue: Venue,
        _market: MarketType,
        _instrument: &str,
        _error: arb_domain::data_anomaly::DataParseError,
    ) {
    }
}

#[async_trait]
pub trait MarketDataAdapter: Send + Sync {
    fn venue(&self) -> Venue;
    fn market_type(&self) -> MarketType;

    /// Takes the sole receiver for this Adapter's bounded realtime frame queue.
    ///
    /// Returning `None` means the one allowed consumer has already taken it.
    fn take_realtime_receiver(&self) -> Option<mpsc::Receiver<MarketFrame>>;

    /// Returns a historical settlement rate and reference mark price near the target hour.
    /// Missing settlement history is unknown, never a zero rate. This does not publish ticks.
    async fn fetch_funding_quote(
        &self,
        _subscription: &Subscription,
        _target_ns: i64,
    ) -> Result<Option<arb_domain::FundingRateQuote>, Box<dyn std::error::Error + Send + Sync>>
    {
        Ok(None)
    }

    /// Fetches public trading rules without requiring a trade price or starting producers.
    async fn fetch_instrument_metadata(
        &self,
        subscription: &Subscription,
    ) -> Result<InstrumentMetadata, Box<dyn std::error::Error + Send + Sync>>;

    /// Fetches public trading rules and a positive REST last price for a form snapshot.
    /// Does not start a subscription, read/write stores, or publish realtime frames.
    async fn fetch_rest_snapshot(
        &self,
        subscription: &Subscription,
    ) -> Result<(InstrumentMetadata, Decimal), Box<dyn std::error::Error + Send + Sync>>;

    /// Reads closed one-minute trade candles without starting a subscription or writing stores.
    /// The requested open-time window is `[from_ns, to_ns)`; timestamps are nanoseconds.
    async fn fetch_minute_candles(
        &self,
        _subscription: &Subscription,
        _from_ns: i64,
        _to_ns: i64,
    ) -> Result<Vec<KlinePoint>, Box<dyn std::error::Error + Send + Sync>> {
        Err(Box::new(MinuteCandlesUnsupported))
    }

    /// Reads public premium-index or settled-funding history without subscriptions or Store writes.
    /// Points carry nanosecond times in or near `[from_ns, to_ns)`; callers filter and order them.
    /// Markets without a native public source return [`RateHistoryUnsupported`].
    async fn fetch_rate_history(
        &self,
        _subscription: &Subscription,
        kind: RateHistoryKind,
        _from_ns: i64,
        _to_ns: i64,
    ) -> Result<Vec<HistoricalRatePoint>, Box<dyn std::error::Error + Send + Sync>> {
        Err(Box::new(RateHistoryUnsupported(kind)))
    }

    async fn run(
        self: Arc<Self>,
        commands: mpsc::Receiver<AdapterCommand>,
        market_store: Arc<dyn MarketStoreWriter>,
        shutdown: CancellationToken,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;
}
