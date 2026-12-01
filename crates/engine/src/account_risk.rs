//! 账户风险观测的公共合并、时效和强平距离计算，输入为已归一化的内存事实。
//! 输出展示指标和卡片风险阈值决策；不采集交易所数据，不提交订单或改变账户事实准入。

use arb_domain::{AccountPosition, OrderSide, PositionSide, RiskMetric, RiskMetricKind};
use rust_decimal::Decimal;

/// Three normal 30-second reconciliation intervals. Expired data is never shown as current.
pub const ACCOUNT_RISK_TTL_NS: i64 = 90_000_000_000;
/// Public rules refresh every five minutes; three missed refreshes invalidate a tier-derived MMR.
pub const MAINTENANCE_TIERS_TTL_NS: i64 = 900_000_000_000;

#[must_use]
pub fn risk_metric_is_fresh(metric: &RiskMetric, now_ns: i64) -> bool {
    metric.observed_at_ns > 0
        && now_ns >= metric.observed_at_ns
        && now_ns.saturating_sub(metric.observed_at_ns) <= ACCOUNT_RISK_TTL_NS
        && metric.reference_observed_at_ns.is_none_or(|time| {
            time > 0 && now_ns >= time && now_ns.saturating_sub(time) <= MAINTENANCE_TIERS_TTL_NS
        })
}

/// Use a native tier ID when supplied, otherwise an authoritative notional and explicit floors.
#[must_use]
pub fn maintenance_margin_rate(
    position: &AccountPosition,
    metadata: &arb_domain::InstrumentMetadata,
) -> Option<RiskMetric> {
    if metadata.venue != position.key.account.venue
        || metadata.market_type != position.key.market_type
        || metadata.instrument != position.key.instrument
        || position.quantity.is_zero()
    {
        return None;
    }
    let selector = position
        .risk_metrics
        .iter()
        .find(|metric| metric.kind == RiskMetricKind::MaintenanceMarginTierId)
        .or_else(|| {
            position
                .risk_metrics
                .iter()
                .find(|metric| metric.kind == RiskMetricKind::PositionNotional)
        })?;
    let tiers = metadata.maintenance_margin_tiers.as_ref()?;
    let value = selector.value?;
    let tier = if selector.kind == RiskMetricKind::MaintenanceMarginTierId {
        tiers
            .tiers
            .iter()
            .find(|tier| Decimal::from(tier.id) == value)?
    } else {
        if selector.currency.as_deref() != Some(metadata.quote_asset.as_str()) {
            return None;
        }
        tiers
            .tiers
            .iter()
            .filter(|tier| tier.notional_floor.is_some_and(|floor| floor <= value))
            .max_by_key(|tier| tier.notional_floor)?
    };
    let mut metric = RiskMetric::new(
        RiskMetricKind::MaintenanceMarginRate,
        Some(tier.maintenance_margin_rate),
        selector.observed_at_ns,
        &tiers.source,
    );
    metric.margin_mode = selector.margin_mode;
    metric.reference_observed_at_ns = Some(tiers.observed_at_ns);
    Some(metric)
}

/// Sparse updates preserve the original observation time, not the surrounding frame's time.
pub(crate) fn merge_risk_metrics(incoming: &mut Vec<RiskMetric>, previous: &[RiskMetric]) {
    let mode_changed = incoming
        .iter()
        .find_map(|metric| metric.margin_mode)
        .zip(previous.iter().find_map(|metric| metric.margin_mode))
        .is_some_and(|(new, old)| new != old);
    if mode_changed {
        return;
    }
    for old in previous {
        if let Some(new) = incoming
            .iter_mut()
            .find(|new| new.kind == old.kind && new.currency == old.currency)
        {
            if new.observed_at_ns < old.observed_at_ns {
                new.clone_from(old);
            }
        } else {
            incoming.push(old.clone());
        }
    }
}

/// Uses authoritative net direction and mark price, never last trade, entry or absolute distance.
#[must_use]
pub fn liquidation_distance(
    position: &AccountPosition,
    liquidation: &RiskMetric,
    mark: &RiskMetric,
    now_ns: i64,
) -> Option<RiskMetric> {
    if position.quantity <= Decimal::ZERO
        || liquidation.kind != RiskMetricKind::LiquidationPrice
        || mark.kind != RiskMetricKind::MarkPrice
        || !risk_metric_is_fresh(liquidation, now_ns)
        || !risk_metric_is_fresh(mark, now_ns)
    {
        return None;
    }
    let liquidation_price = liquidation.value.filter(|value| *value > Decimal::ZERO)?;
    let mark_price = mark.value.filter(|value| *value > Decimal::ZERO)?;
    let difference = match (position.key.side, position.net_side) {
        (PositionSide::Long, _) | (PositionSide::OneWay, Some(OrderSide::Buy)) => {
            mark_price.checked_sub(liquidation_price)?
        }
        (PositionSide::Short, _) | (PositionSide::OneWay, Some(OrderSide::Sell)) => {
            liquidation_price.checked_sub(mark_price)?
        }
        (PositionSide::OneWay, None) => return None,
    };
    let mut metric = RiskMetric::new(
        RiskMetricKind::LiquidationDistance,
        difference.checked_div(mark_price),
        liquidation.observed_at_ns.min(mark.observed_at_ns),
        &format!("derived: {} + {}", liquidation.source, mark.source),
    );
    metric.margin_mode = liquidation.margin_mode;
    Some(metric)
}

/// Computes account maintenance/equity ratio, inverting reciprocal native equity/maintenance metrics.
#[must_use]
pub fn card_maintenance_ratio(metrics: &[RiskMetric]) -> Option<Decimal> {
    metrics
        .iter()
        .find_map(|metric| match metric.kind {
            RiskMetricKind::AccountMaintenanceRatio => metric.value,
            RiskMetricKind::AccountEquityToMaintenance => metric
                .value
                .filter(|v| *v > Decimal::ZERO)
                .map(|v| Decimal::ONE / v),
            _ => None,
        })
        .map(|value| value.max(Decimal::new(1, 4)))
}

/// Evaluates per-card risk thresholds (which may be overridden by global risk settings).
/// Zero disables each threshold; missing observations default to benign non-triggering values.
#[must_use]
pub fn card_risk_action(
    settings: &arb_domain::HedgingExecutionSettings,
    mmr: [Option<Decimal>; 2],
    liquidation_distance: [Option<Decimal>; 2],
    spot_spot: bool,
) -> (bool, bool) {
    if spot_spot {
        return (false, false);
    }
    let exceeds = |threshold: Decimal| {
        threshold > Decimal::ZERO
            && mmr
                .iter()
                .any(|m| m.unwrap_or(Decimal::new(1, 4)) > threshold / Decimal::from(100))
    };
    let below = |threshold: Decimal| {
        threshold > Decimal::ZERO
            && liquidation_distance.iter().any(|m| {
                m.filter(|value| !value.is_zero())
                    .unwrap_or(Decimal::from(999))
                    < threshold / Decimal::from(100)
            })
    };
    (
        exceeds(settings.mmr_forbid_open) || below(settings.liq_forbid_open),
        exceeds(settings.mmr_force_reduce) || below(settings.liq_force_reduce),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        AccountScope, InstrumentKind, InstrumentMetadata, MaintenanceMarginTier,
        MaintenanceMarginTiers, MarketType, PositionKey, RiskLimitSource, Venue,
    };

    #[test]
    fn card_thresholds_are_strict_and_spot_spot_ignores_contract_risk() {
        let settings = arb_domain::HedgingExecutionSettings {
            mmr_forbid_open: Decimal::from(70),
            mmr_force_reduce: Decimal::from(80),
            liq_forbid_open: Decimal::from(10),
            liq_force_reduce: Decimal::from(5),
            ..Default::default()
        };
        assert_eq!(
            card_risk_action(
                &settings,
                [Some(Decimal::new(7, 1)), None],
                [Some(Decimal::new(1, 1)), None],
                false
            ),
            (false, false)
        );
        assert_eq!(
            card_risk_action(
                &settings,
                [Some(Decimal::new(81, 2)), None],
                [None, None],
                false
            ),
            (true, true)
        );
        assert_eq!(
            card_risk_action(
                &settings,
                [None, None],
                [Some(Decimal::new(4, 2)), None],
                false
            ),
            (true, true)
        );
        assert_eq!(
            card_risk_action(
                &settings,
                [Some(Decimal::ONE); 2],
                [Some(Decimal::ZERO); 2],
                true
            ),
            (false, false)
        );
    }

    #[test]
    fn sparse_updates_do_not_refresh_old_metrics_and_explicit_null_clears() {
        let old = RiskMetric::new(RiskMetricKind::AdlRank1To5, Some(Decimal::ONE), 1, "REST");
        let mut incoming = vec![RiskMetric::new(
            RiskMetricKind::MarkPrice,
            Some(Decimal::TEN),
            100,
            "WS",
        )];
        merge_risk_metrics(&mut incoming, std::slice::from_ref(&old));
        assert_eq!(incoming[1], old);
        assert!(!risk_metric_is_fresh(&incoming[1], ACCOUNT_RISK_TTL_NS + 2));
        let mut clear = vec![RiskMetric::new(
            RiskMetricKind::AdlRank1To5,
            None,
            101,
            "REST",
        )];
        merge_risk_metrics(&mut clear, &incoming);
        assert_eq!(clear[0].value, None);
    }

    #[test]
    fn distance_preserves_direction_sign_and_rejects_flat_stale_or_unknown_direction() {
        let mut position = AccountPosition {
            key: PositionKey {
                account: AccountScope {
                    venue: Venue::Bybit,
                    account_id: "test".into(),
                },
                market_type: MarketType::UsdmFutures,
                instrument: "TESTUSDT".into(),
                side: PositionSide::OneWay,
            },
            net_side: Some(OrderSide::Buy),
            quantity: Decimal::ONE,
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            risk_metrics: vec![],
            source_version: None,
            observed_at_ns: 1,
            source: "test".into(),
        };
        let liq = RiskMetric::new(
            RiskMetricKind::LiquidationPrice,
            Some(Decimal::from(80)),
            1,
            "REST",
        );
        let mark = RiskMetric::new(RiskMetricKind::MarkPrice, Some(Decimal::from(100)), 2, "WS");
        assert_eq!(
            liquidation_distance(&position, &liq, &mark, 3)
                .unwrap()
                .value,
            Some(Decimal::new(2, 1))
        );
        position.net_side = Some(OrderSide::Sell);
        assert_eq!(
            liquidation_distance(&position, &liq, &mark, 3)
                .unwrap()
                .value,
            Some(Decimal::new(-2, 1))
        );
        assert!(liquidation_distance(&position, &liq, &mark, ACCOUNT_RISK_TTL_NS + 2).is_none());
        position.net_side = None;
        assert!(liquidation_distance(&position, &liq, &mark, 3).is_none());
        position.quantity = Decimal::ZERO;
        assert!(liquidation_distance(&position, &liq, &mark, 3).is_none());
    }

    #[test]
    fn maintenance_rate_matches_exact_face_and_keeps_position_and_rule_ttls_independent() {
        let now = 2_000_000_000_000_i64;
        let position_time = now;
        let rule_time = now - 1;
        let position = tiered_position(1, 7, position_time);
        let metadata = tiered_metadata(MarketType::UsdmFutures, rule_time);
        let rate = maintenance_margin_rate(&position, &metadata).unwrap();
        assert_eq!(rate.kind, RiskMetricKind::MaintenanceMarginRate);
        assert_eq!(rate.value, Some(Decimal::new(125, 4)));
        assert_eq!(rate.observed_at_ns, position_time);
        assert_eq!(rate.reference_observed_at_ns, Some(rule_time));
        assert!(risk_metric_is_fresh(&rate, now));

        let old_position = tiered_position(1, 7, now.saturating_sub(ACCOUNT_RISK_TTL_NS + 1));
        let old_position_rate = maintenance_margin_rate(&old_position, &metadata).unwrap();
        assert!(!risk_metric_is_fresh(&old_position_rate, now));

        let old_rules = tiered_metadata(
            MarketType::UsdmFutures,
            now.saturating_sub(MAINTENANCE_TIERS_TTL_NS + 1),
        );
        let old_rules_rate = maintenance_margin_rate(&position, &old_rules).unwrap();
        assert!(!risk_metric_is_fresh(&old_rules_rate, now));

        let mut wrong_product = metadata.clone();
        wrong_product.market_type = MarketType::Spot;
        assert!(maintenance_margin_rate(&position, &wrong_product).is_none());

        let unknown_tier = tiered_position(1, 999, position_time);
        assert!(maintenance_margin_rate(&unknown_tier, &metadata).is_none());

        let zero_position = tiered_position(0, 7, position_time);
        assert!(maintenance_margin_rate(&zero_position, &metadata).is_none());
    }

    #[test]
    fn notional_tiers_use_inclusive_floors_matching_currency_and_native_id_precedence() {
        let mut position = tiered_position(1, 7, 123);
        let mut notional = RiskMetric::new(
            RiskMetricKind::PositionNotional,
            Some(Decimal::from(100)),
            123,
            "native notional",
        );
        notional.currency = Some("USDT".into());
        position.risk_metrics = vec![notional];
        let mut metadata = tiered_metadata(MarketType::UsdmFutures, 100);
        let tiers = &mut metadata.maintenance_margin_tiers.as_mut().unwrap().tiers;
        tiers[0].notional_floor = Some(Decimal::ZERO);
        tiers[1].notional_floor = Some(Decimal::from(100));
        assert_eq!(
            maintenance_margin_rate(&position, &metadata).unwrap().value,
            Some(Decimal::new(2, 2))
        );
        position.risk_metrics[0].value = Some(Decimal::from(99));
        assert_eq!(
            maintenance_margin_rate(&position, &metadata).unwrap().value,
            Some(Decimal::new(125, 4))
        );
        position.risk_metrics[0].currency = Some("USDH".into());
        assert!(maintenance_margin_rate(&position, &metadata).is_none());
        position.risk_metrics[0].currency = Some("USDT".into());
        position.risk_metrics.push(RiskMetric::new(
            RiskMetricKind::MaintenanceMarginTierId,
            None,
            123,
            "portfolio tier unavailable",
        ));
        assert!(maintenance_margin_rate(&position, &metadata).is_none());
    }

    fn tiered_position(quantity: i64, tier_id: u64, observed_at_ns: i64) -> AccountPosition {
        AccountPosition {
            key: PositionKey {
                account: AccountScope {
                    venue: Venue::Bybit,
                    account_id: "test".into(),
                },
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                side: PositionSide::OneWay,
            },
            net_side: None,
            quantity: Decimal::from(quantity),
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            risk_metrics: vec![RiskMetric::new(
                RiskMetricKind::MaintenanceMarginTierId,
                Some(Decimal::from(tier_id)),
                observed_at_ns,
                "Bybit REST /v5/position/list",
            )],
            source_version: None,
            observed_at_ns,
            source: "test".into(),
        }
    }

    fn tiered_metadata(market_type: MarketType, observed_at_ns: i64) -> InstrumentMetadata {
        InstrumentMetadata {
            pair: "bybit:usdm_futures:BTCUSDT".into(),
            venue: Venue::Bybit,
            market_type,
            instrument: "BTCUSDT".into(),
            base_asset: "BTC".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
            instrument_kind: InstrumentKind::Perpetual,
            contract_multiplier: None,
            contract_multiplier_asset: None,
            price_tick: None,
            quantity_step: None,
            min_quantity: None,
            max_market_quantity: None,
            min_notional: None,
            status: "Trading".into(),
            trading_status: arb_domain::InstrumentTradingStatus::Trading,
            risk_limit_source: RiskLimitSource::NotApplicable,
            maintenance_margin_tiers: Some(MaintenanceMarginTiers {
                tiers: vec![
                    MaintenanceMarginTier {
                        id: 7,
                        notional_floor: None,
                        maintenance_margin_rate: Decimal::new(125, 4),
                    },
                    MaintenanceMarginTier {
                        id: 8,
                        notional_floor: None,
                        maintenance_margin_rate: Decimal::new(2, 2),
                    },
                ],
                observed_at_ns,
                source: "Bybit GET /v5/market/risk-limit".into(),
            }),
            time: observed_at_ns,
            timeliness: 0,
            source: "test".into(),
        }
    }
}
