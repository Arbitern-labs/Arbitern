//! 公開歷史查詢服務。校驗時間窗口並經行情 Port 讀取，以進程內分段快取輸出圖表資料。
//! 呼叫端負責目錄、時鐘與 HTTP，服務不啟動行情訂閱或寫入持久儲存。

mod candles;
mod minute_candle_cache;
mod rates;

pub use candles::{CandleInterval, MinuteCandlesView};
pub use rates::{RateHistoryKindView, RateHistoryView};

use arb_domain::{MarketType, Venue};
use minute_candle_cache::{FIVE_MINUTE_MAX_CHUNKS, MinuteCandleCache};

pub struct HistoryService {
    minute_candles: MinuteCandleCache,
    five_minute_candles: MinuteCandleCache,
}

impl Default for HistoryService {
    fn default() -> Self {
        Self {
            minute_candles: MinuteCandleCache::default(),
            five_minute_candles: MinuteCandleCache::with_max_chunks(FIVE_MINUTE_MAX_CHUNKS),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HistoryError {
    pub status: u16,
    pub code: &'static str,
    pub message: &'static str,
}

impl HistoryError {
    const fn new(status: u16, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
        }
    }
}

const DAY_MS: i64 = 86_400_000;
const FIVE_MINUTE_WINDOW_MS: i64 = 7 * DAY_MS;

#[derive(Debug, Clone, Copy)]
pub struct HistoryWindow {
    from: i64,
    to: i64,
    from_ns: i64,
    to_ns: i64,
}

impl HistoryWindow {
    /// Validates a window of at most 24 hours.
    ///
    /// # Errors
    /// The range must be representable, nonnegative and nonempty.
    pub fn daily(from: i64, to: i64) -> Result<Self, HistoryError> {
        window_within(from, to, DAY_MS)
    }
}

fn window_within(from: i64, to: i64, max_ms: i64) -> Result<HistoryWindow, HistoryError> {
    let from_ns = milliseconds_to_nanoseconds(from)?;
    let to_ns = milliseconds_to_nanoseconds(to)?;
    if from >= to || to - from > max_ms {
        let message = if max_ms == DAY_MS {
            "开始时间须早于结束时间，单次最多查询 24 小时。"
        } else {
            "开始时间须早于结束时间，单次最多查询 168 小时。"
        };
        return Err(HistoryError::new(400, "invalid_minute_window", message));
    }
    Ok(HistoryWindow {
        from,
        to,
        from_ns,
        to_ns,
    })
}

/// Converts a nonnegative historical Unix timestamp.
///
/// # Errors
/// Rejects negative timestamps and overflow.
pub fn milliseconds_to_nanoseconds(value: i64) -> Result<i64, HistoryError> {
    if value < 0 {
        return Err(HistoryError::new(
            400,
            "invalid_spread_history_window",
            "历史时间不能为负数。",
        ));
    }
    value.checked_mul(1_000_000).ok_or_else(|| {
        HistoryError::new(400, "invalid_spread_history_window", "历史时间超出范围。")
    })
}

const LEGACY_MARKETS: &[(&str, Venue, MarketType)] = &[
    ("binance-futures", Venue::Binance, MarketType::UsdmFutures),
    ("binance-spot", Venue::Binance, MarketType::Spot),
    ("binance-stock", Venue::Binance, MarketType::Stock),
    ("bybit-futures", Venue::Bybit, MarketType::Futures),
    ("bybit-spot", Venue::Bybit, MarketType::Spot),
    ("bitget-futures", Venue::Bitget, MarketType::Futures),
    ("bitget-spot", Venue::Bitget, MarketType::Spot),
    ("gate-futures", Venue::Gate, MarketType::Futures),
    ("gate-spot", Venue::Gate, MarketType::Spot),
    ("gate-stock", Venue::Gate, MarketType::Stock),
    ("okx-futures", Venue::Okx, MarketType::Swap),
    ("okx-spot", Venue::Okx, MarketType::Spot),
    (
        "hyperliquid-futures",
        Venue::Hyperliquid,
        MarketType::Futures,
    ),
    ("hyperliquid-spot", Venue::Hyperliquid, MarketType::Spot),
    ("aster-futures", Venue::Aster, MarketType::Futures),
    ("aster-spot", Venue::Aster, MarketType::Spot),
    ("kraken-futures", Venue::Kraken, MarketType::Futures),
    ("kraken-spot", Venue::Kraken, MarketType::Spot),
    (
        "gate-crossex-futures",
        Venue::GateCrossEx,
        MarketType::Futures,
    ),
    ("gate-crossex-spot", Venue::GateCrossEx, MarketType::Spot),
];

#[must_use]
pub fn legacy_market_route(market: &str) -> Option<(Venue, MarketType)> {
    LEGACY_MARKETS
        .iter()
        .find(|(name, _, _)| *name == market)
        .map(|(_, venue, product)| (*venue, *product))
}

#[must_use]
pub fn legacy_market_id(venue: Venue, product: MarketType) -> Option<&'static str> {
    LEGACY_MARKETS
        .iter()
        .find(|(_, v, p)| (*v, *p) == (venue, product))
        .map(|(name, _, _)| *name)
}
