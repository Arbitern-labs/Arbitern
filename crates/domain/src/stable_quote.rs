//! 两腿计价币的准入与金额单位规则。
//!
//! 输入是两腿目录中的计价币代码，输出能否组成一张卡片以及金额展示单位。同币直接使用原币；
//! 不同的 USD 稳定币允许组合，信号价格由 Engine 的实时汇率快照换算，预算、最小下单额和
//! 账本仍按各腿原币名义值处理。汇率来源、降级与行情订阅不属于本模块。

/// 汇率统一折算到的基准计价币。
pub const FX_BASE_QUOTE: &str = "USDT";

/// 允许跨计价币组合的 USD 稳定币；除 USDT 外都需要有可用汇率来源。
pub const STABLE_QUOTES: [&str; 5] = ["USDT", "USDC", "USD", "FDUSD", "USD1"];

/// 不同稳定币组合的金额展示单位：各腿原币金额直接相加，不是换汇后的净值。
pub const STABLE_QUOTE_UNIT: &str = "USD 稳定币（名义）";

/// 汇率长期不可用时，只有这些计价币在最后已知汇差足够小时可以退回 1:1。
const PARITY_STABLE_QUOTES: [&str; 3] = ["USDT", "USDC", "USD"];

#[must_use]
pub fn is_stable_quote(quote: &str) -> bool {
    STABLE_QUOTES
        .iter()
        .any(|stable| stable.eq_ignore_ascii_case(quote))
}

#[must_use]
pub fn is_parity_stable_quote(quote: &str) -> bool {
    PARITY_STABLE_QUOTES
        .iter()
        .any(|stable| stable.eq_ignore_ascii_case(quote))
}

/// Amount denomination for a hedging pair. Different USD stablecoins are admitted; budgets and
/// profit stay nominal per leg while signal prices are converted by the live FX snapshot.
#[must_use]
pub fn position_amount_quote_unit(long: &str, short: &str) -> Option<String> {
    if long.is_empty() || short.is_empty() {
        return None;
    }
    if long.eq_ignore_ascii_case(short) {
        return Some(long.to_ascii_uppercase());
    }
    (is_stable_quote(long) && is_stable_quote(short)).then(|| STABLE_QUOTE_UNIT.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amount_quote_policy_preserves_native_units_and_admits_stable_pairs() {
        for (long, short) in [
            ("USDT", "USDC"),
            ("usdc", "usdt"),
            ("FDUSD", "USDT"),
            ("USD", "USD1"),
        ] {
            assert_eq!(
                position_amount_quote_unit(long, short).as_deref(),
                Some(STABLE_QUOTE_UNIT)
            );
        }
        assert_eq!(
            position_amount_quote_unit("usdt", "USDT").as_deref(),
            Some("USDT")
        );
        for (long, short) in [("", ""), ("USDT", ""), ("USDE", "USDC"), ("BTC", "USDT")] {
            assert_eq!(position_amount_quote_unit(long, short), None);
        }
    }

    #[test]
    fn only_fiat_backed_majors_may_fall_back_to_parity() {
        assert!(is_parity_stable_quote("usdc"));
        assert!(is_parity_stable_quote("USD"));
        assert!(!is_parity_stable_quote("FDUSD"));
        assert!(is_stable_quote("fdusd"));
    }
}
