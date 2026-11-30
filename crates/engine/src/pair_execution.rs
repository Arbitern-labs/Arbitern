//! 双腿组合锁、归一化仓位平衡判断与单腿修复目标计算。
//!
//! 输入是两条精确账户产品腿、权威仓位及已批准批次，输出进程内原子组合锁、批次残量目标，
//! 或供固定目标/Formula 使用的归一化平衡状态；逐腿 dust、行情触发、订单 I/O、调度和持久化生命周期
//! 不属于本模块。

use arb_domain::{AccountScope, HedgingStatus, MarketType, PositionKey};
use rust_decimal::Decimal;
use std::collections::HashMap;
use tokio::sync::Mutex;

/// One lockable exchange position surface. Position side is deliberately omitted: two strategies
/// using the same account product and instrument must not trade opposite hedge-mode ledgers behind
/// each other's pair lock.
#[derive(Debug, Clone, Hash, Eq, PartialEq)]
pub struct PairLegLockKey {
    pub account: AccountScope,
    pub market_type: MarketType,
    pub instrument: String,
}

impl PairLegLockKey {
    #[must_use]
    pub fn new(
        account: AccountScope,
        market_type: MarketType,
        instrument: impl Into<String>,
    ) -> Self {
        Self {
            account,
            market_type,
            instrument: instrument.into(),
        }
    }
}

impl From<&PositionKey> for PairLegLockKey {
    fn from(key: &PositionKey) -> Self {
        Self::new(key.account.clone(), key.market_type, key.instrument.clone())
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct PairLockToken {
    owner: String,
    generation: u64,
    legs: [PairLegLockKey; 2],
}

impl PairLockToken {
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }
}

#[derive(Debug, Clone)]
struct LockOwner {
    owner: String,
    generation: u64,
}

#[derive(Default)]
struct PairLockState {
    generation: u64,
    held: HashMap<PairLegLockKey, LockOwner>,
}

/// Process-local registry that atomically reserves both legs of one hedge cycle.
#[derive(Default)]
pub struct PairLockRegistry {
    state: Mutex<PairLockState>,
}

impl PairLockRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquires both legs or neither. A shared leg conflicts even when the Hedging ids differ.
    pub async fn try_acquire(
        &self,
        owner: impl Into<String>,
        first: PairLegLockKey,
        second: PairLegLockKey,
    ) -> Option<PairLockToken> {
        if first == second {
            return None;
        }
        let mut state = self.state.lock().await;
        if state.held.contains_key(&first) || state.held.contains_key(&second) {
            return None;
        }
        state.generation = state.generation.wrapping_add(1).max(1);
        let generation = state.generation;
        let owner = owner.into();
        let lock_owner = LockOwner {
            owner: owner.clone(),
            generation,
        };
        state.held.insert(first.clone(), lock_owner.clone());
        state.held.insert(second.clone(), lock_owner);
        Some(PairLockToken {
            owner,
            generation,
            legs: [first, second],
        })
    }

    /// Releases only the exact acquisition generation, so a stale completion cannot unlock a
    /// newer cycle that happens to use the same pair.
    pub async fn release(&self, token: &PairLockToken) -> bool {
        let mut state = self.state.lock().await;
        if token.legs.iter().any(|leg| {
            state.held.get(leg).is_none_or(|owner| {
                owner.owner != token.owner || owner.generation != token.generation
            })
        }) {
            return false;
        }
        for leg in &token.legs {
            state.held.remove(leg);
        }
        true
    }

    #[must_use]
    pub async fn is_held(&self, leg: &PairLegLockKey) -> bool {
        self.state.lock().await.held.contains_key(leg)
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum PairRepairMode {
    /// Increase only the smaller normalized leg until it matches the larger leg.
    FillLess,
    /// Reduce only the larger normalized leg until it matches the smaller leg.
    ReduceMore,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum PairRepairTarget {
    Long(Decimal),
    Short(Decimal),
}

/// Both quantities expressed in long-leg units.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct PairBalance {
    pub long_quantity: Decimal,
    pub short_in_long_units: Decimal,
    pub difference: Decimal,
}

impl PairBalance {
    #[must_use]
    pub fn is_balanced(self) -> bool {
        self.difference.is_zero()
    }

    /// Selects whether convergence should fill the smaller leg or reduce the larger leg without
    /// moving either leg farther away from the configured strategy target than necessary.
    #[must_use]
    pub fn repair_mode(self, status: HedgingStatus, strategy_target: Decimal) -> PairRepairMode {
        if status != HedgingStatus::Running
            || strategy_target < self.long_quantity.max(self.short_in_long_units)
        {
            PairRepairMode::ReduceMore
        } else {
            PairRepairMode::FillLess
        }
    }

    /// Returns exactly one leg target. The target never advances both legs or creates a second
    /// strategy tranche; it only removes the currently observable mismatch.
    #[must_use]
    pub fn repair_target(self, scale: Decimal, mode: PairRepairMode) -> Option<PairRepairTarget> {
        if self.is_balanced() || scale <= Decimal::ZERO {
            return None;
        }
        let repair_long = matches!(
            (self.difference.is_sign_positive(), mode),
            (true, PairRepairMode::ReduceMore) | (false, PairRepairMode::FillLess)
        );
        if repair_long {
            Some(PairRepairTarget::Long(self.short_in_long_units))
        } else {
            Some(PairRepairTarget::Short(self.long_quantity * scale))
        }
    }
}

/// Converts both non-negative position magnitudes through scale and compares them exactly.
///
/// This function deliberately does not apply a common-lot tolerance. Whether a non-zero residual
/// is executable dust can only be decided after selecting one repair leg and applying that leg's
/// own quantity/min-notional rules. Negative quantities are rejected instead of being silently
/// converted with `abs()`.
#[must_use]
pub fn assess_pair_balance(
    long_quantity: Decimal,
    short_quantity: Decimal,
    scale: Decimal,
) -> Option<PairBalance> {
    if long_quantity < Decimal::ZERO || short_quantity < Decimal::ZERO || scale <= Decimal::ZERO {
        return None;
    }
    let short_in_long_units = short_quantity.checked_div(scale)?;
    Some(PairBalance {
        long_quantity,
        short_in_long_units,
        difference: long_quantity.checked_sub(short_in_long_units)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::Venue;

    fn leg(account: &str, instrument: &str) -> PairLegLockKey {
        PairLegLockKey::new(
            AccountScope {
                venue: Venue::Binance,
                account_id: account.into(),
            },
            MarketType::UsdmFutures,
            instrument,
        )
    }

    #[tokio::test]
    async fn pair_lock_conflicts_on_either_shared_leg() {
        let locks = PairLockRegistry::new();
        let first = locks
            .try_acquire("first", leg("a", "BTCUSDT"), leg("b", "BTCUSDT"))
            .await
            .unwrap();
        assert!(
            locks
                .try_acquire("second", leg("a", "BTCUSDT"), leg("c", "BTCUSDT"))
                .await
                .is_none()
        );
        assert!(locks.release(&first).await);
        assert!(
            locks
                .try_acquire("second", leg("a", "BTCUSDT"), leg("c", "BTCUSDT"))
                .await
                .is_some()
        );
    }

    #[test]
    fn repair_targets_only_the_missing_leg() {
        let balance =
            assess_pair_balance(Decimal::new(10, 0), Decimal::new(4, 0), Decimal::ONE).unwrap();
        assert_eq!(
            balance.repair_target(Decimal::ONE, PairRepairMode::FillLess),
            Some(PairRepairTarget::Short(Decimal::new(10, 0)))
        );
        assert_eq!(
            balance.repair_target(Decimal::ONE, PairRepairMode::ReduceMore),
            Some(PairRepairTarget::Long(Decimal::new(4, 0)))
        );
    }

    #[test]
    fn balance_is_exact_after_scale_and_does_not_use_a_joint_lot_tolerance() {
        let balance = assess_pair_balance(
            Decimal::new(1004, 3),
            Decimal::new(2000, 3),
            Decimal::from(2_u32),
        )
        .unwrap();
        assert_eq!(balance.short_in_long_units, Decimal::ONE);
        assert!(!balance.is_balanced());

        let exact =
            assess_pair_balance(Decimal::ONE, Decimal::from(2_u32), Decimal::from(2_u32)).unwrap();
        assert!(exact.is_balanced());
    }

    #[test]
    fn repair_mode_moves_the_pair_toward_the_strategy_target() {
        let balance =
            assess_pair_balance(Decimal::from(10_u32), Decimal::from(8_u32), Decimal::ONE).unwrap();
        assert_eq!(
            balance.repair_mode(HedgingStatus::Running, Decimal::from(12_u32)),
            PairRepairMode::FillLess
        );
        assert_eq!(
            balance.repair_mode(HedgingStatus::Running, Decimal::from(6_u32)),
            PairRepairMode::ReduceMore
        );
        assert_eq!(
            balance.repair_mode(HedgingStatus::ReduceOnly, Decimal::from(12_u32)),
            PairRepairMode::ReduceMore
        );
    }
}
