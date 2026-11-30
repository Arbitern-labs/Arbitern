//! 稳定币计价汇率的进程内快照与降级规则。
//!
//! 输入是后台汇率任务按计价币提交的各来源盘口中间价，输出两腿计价币之间的价格换算系数，
//! 以及该系数是否足以支撑新开仓。Tick 热路径只读本快照；行情订阅、目录查询、来源选择和
//! 预算/账本换算都不属于本模块，预算与账本继续按各腿原币名义值处理。

use arb_domain::{FX_BASE_QUOTE, is_parity_stable_quote};
use rust_decimal::Decimal;
use std::{collections::HashMap, sync::RwLock};

/// 单个来源超过这个时间没有新报价就不参与本次汇率计算。
pub const FX_SOURCE_TTL_NS: i64 = 60_000_000_000;
/// 所有来源都失效后，最后一个有效汇率还能继续用于开仓的时间。
pub const FX_CACHE_TTL_NS: i64 = 600_000_000_000;
/// 一个汇率至少需要这么多个新鲜来源。
pub const FX_MIN_SOURCES: usize = 2;
/// 任一来源偏离中位数超过该比例时，本次汇率视为行情异常。
pub const FX_MAX_SOURCE_DEVIATION: Decimal = Decimal::from_parts(3, 0, 0, false, 3);
/// 汇率长期不可用时，最后已知汇差小于该比例才允许按 1:1 继续开仓。
pub const FX_PARITY_TOLERANCE: Decimal = Decimal::from_parts(1, 0, 0, false, 3);

/// 汇率取值来源，按可信程度从高到低排列。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FxSource {
    /// 两腿同币，无需换算。
    Same,
    /// 多个新鲜来源的中位数。
    Live,
    /// 来源暂时失效，沿用 10 分钟内的最后有效值。
    Cached,
    /// 长期不可用但最后已知汇差极小的主流稳定币，按 1:1。
    Parity,
    /// 无可用汇率；只能用于平仓方向的最佳估计，不能开仓。
    Unavailable,
}

/// 把 B 腿价格换算成 A 腿计价币的系数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuoteFx {
    pub rate: Decimal,
    pub source: FxSource,
}

impl QuoteFx {
    pub const SAME: Self = Self {
        rate: Decimal::ONE,
        source: FxSource::Same,
    };

    #[must_use]
    pub fn allows_opening(&self) -> bool {
        self.source != FxSource::Unavailable
    }

    /// 卡片诊断文案；同币和实时汇率不需要提示。
    #[must_use]
    pub const fn notice(&self) -> Option<&'static str> {
        match self.source {
            FxSource::Same | FxSource::Live => None,
            FxSource::Cached => Some("汇率来源暂时不可用，沿用最近的有效汇率"),
            FxSource::Parity => Some("汇率长时间不可用，暂按 1:1 计算"),
            FxSource::Unavailable => Some("缺少可用的稳定币汇率，暂停开仓；平仓不受影响"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LastGood {
    rate: Decimal,
    at_ns: i64,
}

/// 每个稳定币兑 [`FX_BASE_QUOTE`] 的最后有效汇率。
#[derive(Debug, Default)]
pub struct StableFxStore {
    last_good: RwLock<HashMap<String, LastGood>>,
}

impl StableFxStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 提交一次计价币兑 USDT 的来源中间价；满足来源数与一致性要求时更新汇率并返回它。
    pub fn observe(&self, quote: &str, mids: &[Decimal], now_ns: i64) -> Option<Decimal> {
        let rate = consensus(mids)?;
        self.last_good
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                quote.to_ascii_uppercase(),
                LastGood {
                    rate,
                    at_ns: now_ns,
                },
            );
        Some(rate)
    }

    /// 把 `from` 计价的价格换算到 `to` 计价的系数；两腿同币时恒为 1。
    #[must_use]
    pub fn conversion(&self, from: &str, to: &str, now_ns: i64) -> QuoteFx {
        if from.eq_ignore_ascii_case(to) {
            return QuoteFx::SAME;
        }
        let (from, to) = (self.to_base(from, now_ns), self.to_base(to, now_ns));
        QuoteFx {
            rate: from.rate.checked_div(to.rate).unwrap_or(Decimal::ONE),
            source: from.source.max(to.source),
        }
    }

    fn to_base(&self, quote: &str, now_ns: i64) -> QuoteFx {
        if quote.eq_ignore_ascii_case(FX_BASE_QUOTE) {
            return QuoteFx::SAME;
        }
        let last = self
            .last_good
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&quote.to_ascii_uppercase())
            .copied();
        let age = last.map(|last| now_ns.saturating_sub(last.at_ns));
        match (last, age) {
            (Some(last), Some(age)) if age <= FX_SOURCE_TTL_NS => QuoteFx {
                rate: last.rate,
                source: FxSource::Live,
            },
            (Some(last), Some(age)) if age <= FX_CACHE_TTL_NS => QuoteFx {
                rate: last.rate,
                source: FxSource::Cached,
            },
            (Some(last), _)
                if is_parity_stable_quote(quote)
                    && (last.rate - Decimal::ONE).abs() <= FX_PARITY_TOLERANCE =>
            {
                QuoteFx {
                    rate: Decimal::ONE,
                    source: FxSource::Parity,
                }
            }
            (last, _) => QuoteFx {
                rate: last.map_or(Decimal::ONE, |last| last.rate),
                source: FxSource::Unavailable,
            },
        }
    }
}

/// 至少两个正价来源，且每个来源与中位数偏差不超过阈值时返回中位数。
fn consensus(mids: &[Decimal]) -> Option<Decimal> {
    let mut mids = mids
        .iter()
        .copied()
        .filter(|mid| *mid > Decimal::ZERO)
        .collect::<Vec<_>>();
    if mids.len() < FX_MIN_SOURCES {
        return None;
    }
    mids.sort_unstable();
    let middle = mids.len() / 2;
    let median = if mids.len() % 2 == 0 {
        (mids[middle - 1] + mids[middle]) / Decimal::TWO
    } else {
        mids[middle]
    };
    mids.iter()
        .all(|mid| ((*mid - median) / median).abs() <= FX_MAX_SOURCE_DEVIATION)
        .then_some(median)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: i64 = 1_000_000_000;

    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    #[test]
    fn same_quote_never_reads_the_snapshot() {
        let store = StableFxStore::new();
        assert_eq!(store.conversion("usdc", "USDC", 0), QuoteFx::SAME);
    }

    #[test]
    fn rate_requires_two_consistent_sources() {
        let store = StableFxStore::new();
        assert_eq!(store.observe("USDC", &[d("0.9998")], 0), None);
        assert_eq!(store.observe("USDC", &[d("0.9998"), d("1.0100")], 0), None);
        assert_eq!(
            store.observe("USDC", &[d("0.9998"), d("1.0000"), d("0.9999")], 0),
            Some(d("0.9999"))
        );
    }

    #[test]
    fn converts_between_two_stablecoins_through_usdt() {
        let store = StableFxStore::new();
        store.observe("USDC", &[d("0.9990"), d("0.9990")], 0);
        store.observe("FDUSD", &[d("0.9980"), d("0.9980")], 0);
        let usdc_to_usdt = store.conversion("USDC", "USDT", SECOND);
        assert_eq!(usdc_to_usdt.rate, d("0.9990"));
        assert_eq!(usdc_to_usdt.source, FxSource::Live);
        let usdt_to_usdc = store.conversion("USDT", "USDC", SECOND);
        assert_eq!(usdt_to_usdc.rate, Decimal::ONE / d("0.9990"));
        let fdusd_to_usdc = store.conversion("FDUSD", "USDC", SECOND);
        assert_eq!(fdusd_to_usdc.rate, d("0.9980") / d("0.9990"));
    }

    #[test]
    fn degrades_from_live_to_cached_to_parity_or_unavailable() {
        let store = StableFxStore::new();
        store.observe("USDC", &[d("0.9995"), d("0.9995")], 0);
        store.observe("FDUSD", &[d("0.9995"), d("0.9995")], 0);
        let at = |quote: &str, ns| store.conversion(quote, "USDT", ns);

        assert_eq!(at("USDC", FX_SOURCE_TTL_NS).source, FxSource::Live);
        assert_eq!(at("USDC", FX_SOURCE_TTL_NS + 1).source, FxSource::Cached);
        assert_eq!(at("USDC", FX_CACHE_TTL_NS).rate, d("0.9995"));

        let parity = at("USDC", FX_CACHE_TTL_NS + 1);
        assert_eq!(
            (parity.rate, parity.source),
            (Decimal::ONE, FxSource::Parity)
        );
        assert!(parity.allows_opening());

        let other = at("FDUSD", FX_CACHE_TTL_NS + 1);
        assert_eq!(
            (other.rate, other.source),
            (d("0.9995"), FxSource::Unavailable)
        );
        assert!(!other.allows_opening());
    }

    #[test]
    fn large_last_deviation_or_no_history_blocks_opening() {
        let store = StableFxStore::new();
        store.observe("USDC", &[d("0.9950"), d("0.9950")], 0);
        let stale = store.conversion("USDC", "USDT", FX_CACHE_TTL_NS + 1);
        assert_eq!(stale.source, FxSource::Unavailable);
        assert_eq!(stale.rate, d("0.9950"));
        let never = store.conversion("USD1", "USDT", 0);
        assert_eq!(
            (never.rate, never.source),
            (Decimal::ONE, FxSource::Unavailable)
        );
        assert!(never.notice().is_some());
    }
}
