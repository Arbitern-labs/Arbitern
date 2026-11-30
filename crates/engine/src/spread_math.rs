//! 双腿可执行价格的统一对称价差换算。
//!
//! 输入是同一交易方向的卖出价与买入价，输出无量纲比例或 bps；监控、价差历史与内置
//! 价差循环策略共用这里的精确十进制计算。行情选择、TTL、方向判断与阈值状态机不属于本模块。

use rust_decimal::Decimal;

/// Returns the symmetric executable spread `(sell - buy) / midpoint` as a ratio.
#[must_use]
pub(crate) fn symmetric_spread_ratio(sell_price: Decimal, buy_price: Decimal) -> Option<Decimal> {
    if sell_price <= Decimal::ZERO || buy_price <= Decimal::ZERO {
        return None;
    }
    sell_price
        .checked_sub(buy_price)?
        .checked_mul(Decimal::TWO)?
        .checked_div(sell_price.checked_add(buy_price)?)
}

/// Returns the symmetric executable spread in basis points (`100 bps = 1%`).
#[must_use]
pub fn symmetric_spread_bps(sell_price: Decimal, buy_price: Decimal) -> Option<Decimal> {
    symmetric_spread_ratio(sell_price, buy_price)?.checked_mul(Decimal::from(10_000_u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_one_direction_to_ratio_and_bps() {
        let ratio = symmetric_spread_ratio(Decimal::from(101), Decimal::from(100)).unwrap();
        let bps = symmetric_spread_bps(Decimal::from(101), Decimal::from(100)).unwrap();

        assert_eq!(ratio, Decimal::TWO / Decimal::from(201));
        assert_eq!(bps, ratio * Decimal::from(10_000));
        assert_eq!(symmetric_spread_bps(Decimal::ZERO, Decimal::ONE), None);
    }
}
