//! 公开批次定量 API 的 Astro 合同回归，固定已审阅伪代码的可观察边界。
//!
//! 输入为内存中的信号、持仓和产品规则，断言选档与本批数量；
//! 缓存复用必须满足当前交易所最低量，合法缓存与平仓定量保持各自合同。
//! 不复制生产算法，不验证交易所协议，也不连接账户或提交真实订单。

use arb_domain::{
    PairMarketKind::{Contract, Spot},
    PositionLadder, PositionLadderStep,
};
use arb_engine_core::{
    CloseLadderSelection, FuturesRatioBatchInput, PairNotionalBbo, PositionBatchSignal,
    PositionBatchSignalInput, RatioQuantityRange, SpreadBatchInput, StrategistMarketInput,
    futures_ratio_close_batch, futures_ratio_open_batch, position_batch_signal,
    position_batch_signal_with_close_tier, spread_close_amounts, spread_order_batch,
    spread_quantity_range,
};
use rust_decimal::Decimal;
use std::str::FromStr;

fn d(value: &str) -> Decimal {
    Decimal::from_str(value).expect("valid test decimal")
}

fn market(price: &str, lot: &str, minimum: &str) -> StrategistMarketInput {
    StrategistMarketInput {
        max_quantity: None,
        last_price: d(price),
        lot_size: d(lot),
        min_quantity: d(minimum),
        min_notional: d("0.01"),
    }
}

fn quantity_range(reference_price: &str) -> RatioQuantityRange {
    RatioQuantityRange::refresh(
        None,
        d(reference_price),
        market(reference_price, "0.01", "0.01"),
        d("0.01"),
        d("1000"),
    )
    .expect("valid ratio quantity range")
}

fn fr_input() -> FuturesRatioBatchInput {
    FuturesRatioBatchInput {
        bbo: PairNotionalBbo {
            long_price: d("100"),
            long_size: d("1"),
            short_price: d("100"),
            short_size: d("1"),
        },
        long_quantity: d("3"),
        short_quantity: d("3"),
        long_cost_price: d("110"),
        short_cost_price: d("100"),
        long_range: quantity_range("100"),
        short_range: quantity_range("100"),
        position_limit: d("1000"),
        reduce_notional: None,
        position_rate: None,
        value_ratio: Decimal::ONE,
        cold: false,
    }
}

#[test]
fn refresh_side_quantity_uses_reference_price_and_strict_ten_percent_refresh() {
    let market = StrategistMarketInput {
        max_quantity: None,
        // The supplied reference is the average-price input; last_price is deliberately different.
        last_price: d("200"),
        lot_size: d("0.1"),
        min_quantity: d("0.25"),
        min_notional: d("12"),
    };
    let first = RatioQuantityRange::refresh(None, d("100"), market, d("12"), d("1000"))
        .expect("initial range");
    // floor(12 / 100 / 0.1) + 1, then the market minimum, both on the 0.1 grid.
    assert_eq!(first.minimum, d("0.3"));
    assert_eq!(first.maximum, d("9.9"));
    assert_eq!(first.reference_price, d("100"));

    let within_ten_percent =
        RatioQuantityRange::refresh(Some(first), d("109"), market, d("12"), d("1000"))
            .expect("unchanged range");
    assert_eq!(within_ten_percent, first);

    for (min_quantity, min_notional) in [(d("0.35"), d("12")), (d("0.25"), d("40"))] {
        let changed_filters = StrategistMarketInput {
            min_quantity,
            min_notional,
            ..market
        };
        let refreshed =
            RatioQuantityRange::refresh(Some(first), d("109"), changed_filters, d("12"), d("1000"))
                .expect("cached quantity no longer satisfies exchange filters");
        assert_eq!(refreshed.minimum, d("0.4"));
        assert_eq!(refreshed.reference_price, d("109"));
    }

    let beyond_ten_percent =
        RatioQuantityRange::refresh(Some(first), d("111"), market, d("12"), d("1000"))
            .expect("refreshed range");
    assert_eq!(beyond_ten_percent.reference_price, d("111"));
    assert_eq!(beyond_ten_percent.minimum, d("0.3"));
    assert_eq!(beyond_ten_percent.maximum, d("9.0"));
}

#[test]
fn ordinary_quantity_cache_refreshes_when_native_minimum_increases() {
    let long = StrategistMarketInput {
        min_notional: d("5"),
        ..market("0.4", "0.1", "0.1")
    };
    let mut short = StrategistMarketInput {
        min_notional: d("5"),
        ..market("0.391", "0.1", "1")
    };
    let first = spread_quantity_range(None, long, short, d("1"), Contract, d("5"), d("100"))
        .expect("initial common quantity");
    assert_eq!(first.minimum, d("12.8"));

    short.last_price = d("0.392");
    assert_eq!(
        spread_quantity_range(Some(first), long, short, d("1"), Contract, d("5"), d("100")),
        Some(first),
        "small price changes keep a still-executable cached block"
    );
    short.last_price = d("0.38474");
    let refreshed =
        spread_quantity_range(Some(first), long, short, d("1"), Contract, d("5"), d("100"))
            .expect("current native minimum invalidates the cached block");
    assert_eq!(refreshed.minimum, d("13.0"));
    assert_eq!(refreshed.reference_price, short.last_price);
}

#[test]
fn fr_open_adds_cost_difference_to_the_lagging_leg_batch() {
    let batch = futures_ratio_open_batch(fr_input()).expect("opening batch");
    // Existing long cost is 30 higher; after the same base value, short receives the extra 30.
    assert_eq!(batch, (d("1.00"), d("1.30")));
}

#[test]
fn reduced_open_capacity_is_idle_and_never_becomes_a_close() {
    let mut input = fr_input();
    input.position_limit = d("100");
    input.long_quantity = d("1");
    input.short_quantity = d("1");
    // The higher current cost consumes the remaining opening budget. There is no negative or
    // reverse-direction result from the opening calculator.
    input.long_cost_price = d("120");
    assert_eq!(futures_ratio_open_batch(input), None);
}

#[test]
fn close_tail_is_explicit_and_never_exceeds_authoritative_positions() {
    let mut input = fr_input();
    input.bbo.long_size = d("10");
    input.bbo.short_size = d("10");
    input.long_quantity = d("1.5");
    input.short_quantity = d("2.5");

    let closing = futures_ratio_close_batch(input).expect("close tail");
    assert_eq!(closing, (d("1.5"), d("2.5")));
    assert!(closing.0 <= input.long_quantity);
    assert!(closing.1 <= input.short_quantity);
}

fn step(threshold: &str, target: &str) -> PositionLadderStep {
    PositionLadderStep {
        threshold: d(threshold),
        target_notional: d(target),
    }
}

#[test]
fn position_batch_signal_uses_strict_thresholds_tiers_and_conflict() {
    for ratio in [true, false] {
        assert_eq!(
            position_batch_signal(
                PositionBatchSignalInput {
                    ratio,
                    open_metric: d("2"),
                    close_metric: d("3"),
                    entry: d("2"),
                    exit: d("3"),
                    position_limit: d("100"),
                    held_notional: Decimal::ZERO,
                    reserve_notional: Decimal::ZERO,
                    close_held_notional: Decimal::ZERO,
                    ladder: None,
                },
                |_| false
            ),
            PositionBatchSignal::Idle
        );
    }

    let ladder = PositionLadder {
        open: vec![step("2", "100")],
        close: vec![step("2", "100"), step("3", "50"), step("4", "0")],
    };
    // 105 held + 10 reserve cannot retain the 100 tier, so the 50 tier is selected.
    assert_eq!(
        position_batch_signal(
            PositionBatchSignalInput {
                ratio: true,
                open_metric: d("10"),
                close_metric: d("3.5"),
                entry: d("2"),
                exit: d("4"),
                position_limit: d("100"),
                held_notional: d("105"),
                reserve_notional: d("10"),
                close_held_notional: d("105"),
                ladder: Some(&ladder),
            },
            |amount| amount >= d("10")
        ),
        PositionBatchSignal::Close {
            reduce_notional: Some(d("55")),
        }
    );

    let conflict_ladder = PositionLadder {
        open: vec![step("2", "100")],
        close: vec![step("1", "0")],
    };
    assert_eq!(
        position_batch_signal(
            PositionBatchSignalInput {
                ratio: true,
                open_metric: d("1"),
                close_metric: d("2"),
                entry: d("2"),
                exit: d("3"),
                position_limit: d("100"),
                held_notional: Decimal::ZERO,
                reserve_notional: Decimal::ZERO,
                close_held_notional: Decimal::ZERO,
                ladder: Some(&conflict_ladder),
            },
            |_| false
        ),
        PositionBatchSignal::Conflict
    );
}

#[test]
fn close_selector_uses_actual_batch_executability_for_finite_retention() {
    let ladder = PositionLadder {
        open: vec![step("100", "100")],
        close: vec![step("10", "10"), step("5", "0")],
    };
    let signal = position_batch_signal(
        PositionBatchSignalInput {
            ratio: false,
            open_metric: Decimal::ZERO,
            close_metric: d("9"),
            entry: Decimal::ZERO,
            exit: Decimal::ZERO,
            position_limit: d("100"),
            held_notional: Decimal::ZERO,
            reserve_notional: Decimal::ZERO,
            close_held_notional: d("10.9"),
            ladder: Some(&ladder),
        },
        |amount| amount == d("0.9"),
    );
    assert_eq!(
        signal,
        PositionBatchSignal::Close {
            reduce_notional: Some(d("0.9")),
        }
    );
}

#[test]
fn custom_fr_ratio_uses_larger_leg_budget_and_accepts_single_leg_candidates() {
    let mut input = fr_input();
    input.value_ratio = d("2");
    input.long_cost_price = d("100");
    input.long_quantity = d("1");
    input.short_quantity = d("0.2");
    input.bbo.long_size = d("0.4");
    input.bbo.short_size = d("0.4");
    // Published planOpenValues sample: current values 100/20, increment 40, net ceiling 130.
    input.position_limit = d("130.618");
    assert_eq!(futures_ratio_open_batch(input), Some((d("0.3"), d("0.45"))));
    input.position_limit = d("90.618");
    // Astro buys only B when that improves the configured value ratio.
    assert_eq!(
        futures_ratio_open_batch(input),
        Some((Decimal::ZERO, d("0.25")))
    );
    for ratio in [d("0.1"), d("10")] {
        input.value_ratio = ratio;
        input.long_quantity = Decimal::ZERO;
        input.short_quantity = Decimal::ZERO;
        input.position_limit = d("1000");
        let (a, b) = futures_ratio_open_batch(input).unwrap();
        assert_eq!(a / b, ratio);
    }
}

#[test]
fn custom_fr_minimum_candidate_must_fit_final_leg_capacity() {
    let mut input = fr_input();
    let range = RatioQuantityRange::refresh(None, d("1"), market("1", "1", "1"), d("12"), d("100"))
        .unwrap();
    input.bbo = PairNotionalBbo {
        long_price: d("1"),
        short_price: d("1"),
        long_size: d("100"),
        short_size: d("100"),
    };
    input.long_range = range;
    input.short_range = range;
    input.long_cost_price = d("1");
    input.short_cost_price = d("1");
    input.long_quantity = d("1000");
    input.short_quantity = d("490");
    input.value_ratio = d("2");
    assert_eq!(futures_ratio_open_batch(input), None);
    input.position_limit = d("1100");
    assert!(futures_ratio_open_batch(input).is_some());
}

#[test]
fn custom_fr_close_preserves_current_quantity_ratio_and_finite_limit() {
    let mut input = fr_input();
    input.value_ratio = d("2");
    input.long_quantity = d("4");
    input.short_quantity = d("2");
    assert_eq!(futures_ratio_close_batch(input), Some((d("1"), d("0.5"))));
    input.reduce_notional = Some(d("20"));
    assert_eq!(futures_ratio_close_batch(input), Some((d("0.2"), d("0.1"))));
    input.reduce_notional = Some(d("0.1"));
    assert_eq!(futures_ratio_close_batch(input), None);
    assert_eq!(
        input.closing_rate(),
        None,
        "custom close never uses default ratio cache"
    );
    input.value_ratio = Decimal::ONE;
    input.bbo.long_size = d("10");
    assert_eq!(
        input.closing_rate(),
        None,
        "early small-position branch never caches a ratio"
    );
}

fn ordinary_input() -> arb_engine_core::SpreadBatchInput {
    let m = market("1", "1", "1");
    let range = arb_engine_core::spread_quantity_range(
        None,
        m,
        m,
        d("1"),
        arb_domain::PairMarketKind::Contract,
        d("0.01"),
        d("10"),
    )
    .unwrap();
    arb_engine_core::SpreadBatchInput {
        transfer: None,
        bbo: PairNotionalBbo {
            long_price: d("1"),
            short_price: d("1"),
            long_size: d("2"),
            short_size: d("2"),
        },
        long_quantity: d("1"),
        short_quantity: d("4"),
        scale: d("1"),
        long_market: m,
        short_market: m,
        range,
        position_limit: d("300"),
        position_reference_price: d("1"),
        opening: false,
        reduce_notional: None,
        cold: false,
        long_kind: arb_domain::PairMarketKind::Contract,
        short_kind: arb_domain::PairMarketKind::Spot,
    }
}

#[test]
fn ordinary_small_tail_capacity_and_shared_minimum_match_audit_counterexamples() {
    use arb_engine_core::{position_batch_amounts, spread_order_batch, spread_quantity_range};
    let mut input = ordinary_input();
    // FS insufficient holding is not the sufficient-position 1.44/3.3 tail branch.
    assert_eq!(spread_order_batch(&input), Some((d("1"), d("2"))));
    input.long_kind = arb_domain::PairMarketKind::Spot;
    assert_eq!(
        spread_order_batch(&input),
        Some((d("1"), d("2"))),
        "SS small branch"
    );
    input.long_kind = arb_domain::PairMarketKind::Contract;
    input.short_kind = arb_domain::PairMarketKind::Contract;
    assert_eq!(
        spread_order_batch(&input),
        Some((d("1"), d("1"))),
        "FF retains equal quantities"
    );

    input.opening = true;
    input.long_quantity = Decimal::ZERO;
    input.short_quantity = Decimal::ZERO;
    input.bbo.long_price = d("100");
    input.bbo.short_price = d("99");
    input.bbo.long_size = d("10");
    input.bbo.short_size = d("10");
    input.long_market = market("100", "1", "1");
    input.short_market = market("99", "1", "1");
    input.range = spread_quantity_range(
        None,
        input.long_market,
        input.short_market,
        input.scale,
        input.long_kind,
        d("1"),
        d("1000"),
    )
    .unwrap();
    input.position_limit = d("398");
    input.position_reference_price = d("99");
    assert_eq!(spread_order_batch(&input), Some((d("1"), d("1"))));

    input.bbo.short_price = d("100");
    input.long_market = market("100", "0.01", "0.01");
    input.short_market = input.long_market;
    input.range = spread_quantity_range(
        None,
        input.long_market,
        input.short_market,
        input.scale,
        input.long_kind,
        d("12"),
        d("30"),
    )
    .unwrap();
    input.cold = true;
    assert_eq!(input.range.minimum, d("0.13"));
    assert_eq!(
        spread_order_batch(&input),
        Some((input.range.minimum, input.range.minimum))
    );
    assert_eq!(
        position_batch_amounts(
            false,
            (d("1"), d("2")),
            (d("100"), d("100")),
            (input.range, input.range)
        ),
        (d("150"), d("13"))
    );
    input.opening = false;
    input.cold = false;
    input.long_quantity = d("3");
    input.short_quantity = d("3");
    input.range = spread_quantity_range(
        None,
        input.long_market,
        input.short_market,
        input.scale,
        input.long_kind,
        d("0.01"),
        d("1000"),
    )
    .unwrap();
    input.reduce_notional = Some(d("200"));
    input.bbo.long_price = d("200");
    input.bbo.short_price = d("200");
    assert_eq!(
        spread_order_batch(&input),
        Some((d("1"), d("1"))),
        "finite ladder reduction converts by the live higher-leg price"
    );
}

#[test]
fn venue_maximum_caps_both_ratio_and_ordinary_blocks_and_refreshes_cache() {
    let mut a = market("100", "0.01", "0.01");
    a.max_quantity = Some(d("0.05"));
    let range = RatioQuantityRange::refresh(None, d("100"), a, d("12"), d("100"))
        .expect("source permits lowering minimum block to maximum");
    assert_eq!((range.minimum, range.maximum), (d("0.05"), d("0.05")));
    a.max_quantity = Some(d("0.03"));
    let next = RatioQuantityRange::refresh(Some(range), d("100"), a, d("12"), d("100")).unwrap();
    assert_eq!(next.maximum, d("0.03"));
    let mut b = a;
    b.max_quantity = Some(d("0.04"));
    let pair = arb_engine_core::spread_quantity_range(
        None,
        a,
        b,
        d("2"),
        arb_domain::PairMarketKind::Spot,
        d("12"),
        d("100"),
    )
    .unwrap();
    assert_eq!(pair.maximum, d("0.02"));
}

fn ordinary_ladder_batch(
    long_kind: arb_domain::PairMarketKind,
    short_kind: arb_domain::PairMarketKind,
    opening: bool,
    position_limit: Decimal,
    reduce_notional: Option<Decimal>,
    held_quantity: Decimal,
) -> SpreadBatchInput {
    let long_market = market("100", "1", "1");
    let short_market = long_market;
    let range = spread_quantity_range(
        None,
        long_market,
        short_market,
        Decimal::ONE,
        long_kind,
        d("1"),
        d("1500"),
    )
    .expect("ordinary ladder quantity range");
    SpreadBatchInput {
        transfer: None,
        bbo: PairNotionalBbo {
            long_price: d("100"),
            long_size: d("15"),
            short_price: d("100"),
            short_size: d("15"),
        },
        long_quantity: held_quantity,
        short_quantity: held_quantity,
        scale: Decimal::ONE,
        long_market,
        short_market,
        position_limit,
        position_reference_price: d("100"),
        range,
        opening,
        reduce_notional,
        cold: false,
        long_kind,
        short_kind,
    }
}

#[test]
fn ordinary_ladder_selects_cumulative_caps_and_waits_between_close_tiers() {
    let ladder = PositionLadder {
        open: vec![step("100", "1000"), step("200", "2000")],
        close: vec![step("200", "1000"), step("100", "0")],
    };
    assert!(ladder.is_valid(false, d("2000")));

    let signal = |open_metric: &str, close_metric: &str, held_notional: &str| {
        position_batch_signal(
            PositionBatchSignalInput {
                ratio: false,
                open_metric: d(open_metric),
                close_metric: d(close_metric),
                entry: d("0"),
                exit: d("0"),
                position_limit: d("2000"),
                held_notional: d(held_notional),
                reserve_notional: d("103"),
                close_held_notional: d(held_notional),
                ladder: Some(&ladder),
            },
            |amount| amount >= d("103"),
        )
    };

    assert_eq!(signal("100", "300", "0"), PositionBatchSignal::Idle);
    let first_limit = match signal("150", "300", "0") {
        PositionBatchSignal::Open { position_limit } => position_limit,
        other => panic!("expected first ladder open, got {other:?}"),
    };
    assert_eq!(first_limit, d("1000"));
    // At the exact second threshold, the higher tier is still strict; with tier one full,
    // there is no order until the metric moves beyond 200.
    assert_eq!(signal("200", "300", "1000"), PositionBatchSignal::Idle);
    let second_limit = match signal("250", "300", "0") {
        PositionBatchSignal::Open { position_limit } => position_limit,
        other => panic!("expected second ladder open, got {other:?}"),
    };
    assert_eq!(second_limit, d("2000"));

    // A full tier and a signal that has fallen below it are both idle; neither is a close.
    assert_eq!(signal("150", "300", "1000"), PositionBatchSignal::Idle);
    assert_eq!(signal("150", "300", "1500"), PositionBatchSignal::Idle);

    let first_reduce = match signal("0", "150", "2000") {
        PositionBatchSignal::Close { reduce_notional } => reduce_notional.unwrap(),
        other => panic!("expected first ladder close, got {other:?}"),
    };
    assert_eq!(first_reduce, d("1000"));
    // After the first ten-unit batch, 1000 remains: retain-zero is selected but waits for <100.
    assert_eq!(signal("0", "150", "1000"), PositionBatchSignal::Idle);
    let second_reduce = match signal("0", "90", "1000") {
        PositionBatchSignal::Close {
            reduce_notional: Some(reduce),
        } => reduce,
        other => panic!("expected second ladder close, got {other:?}"),
    };
    assert_eq!(second_reduce, d("1000"));

    let markets = [
        ("SS", Spot, Spot),
        ("SF", Spot, Contract),
        ("FS", Contract, Spot),
        ("FF", Contract, Contract),
    ];
    for (name, a, b) in markets {
        let open_step_one = ordinary_ladder_batch(a, b, true, first_limit, None, Decimal::ZERO);
        let open_step_two = ordinary_ladder_batch(a, b, true, second_limit, None, Decimal::ZERO);
        let first = spread_order_batch(&open_step_one).expect("step one opening batch");
        let second = spread_order_batch(&open_step_two).expect("step two opening batch");
        assert_eq!(first, (d("1"), d("1")), "{name} step one cap");
        assert_eq!(second, (d("15"), d("15")), "{name} step two cap");

        let close_step_one =
            ordinary_ladder_batch(a, b, false, d("2000"), Some(first_reduce), d("20"));
        let close_step_two =
            ordinary_ladder_batch(a, b, false, d("2000"), Some(second_reduce), d("10"));
        assert_eq!(
            spread_order_batch(&close_step_one),
            Some((d("10"), d("10"))),
            "{name} retain-1000 close quantity"
        );
        assert_eq!(
            (d("20") - spread_order_batch(&close_step_one).unwrap().0) * d("100"),
            d("1000"),
            "{name} leaves 1000 after first close batch"
        );
        assert_eq!(
            spread_order_batch(&close_step_two),
            Some((d("10"), d("10"))),
            "{name} retain-zero close quantity"
        );
    }
}

fn ordinary_retention_batch(
    long_kind: arb_domain::PairMarketKind,
    short_kind: arb_domain::PairMarketKind,
    scale: Decimal,
) -> SpreadBatchInput {
    let (long_market, short_market, long_quantity, short_quantity) = if scale == Decimal::ONE {
        let market = market("1", "1", "5");
        (market, market, d("15"), d("15"))
    } else {
        let long_market = market("1", "1", "5");
        let short_market = market("0.5", "0.5", "10");
        (long_market, short_market, d("15"), d("30"))
    };
    let range = spread_quantity_range(
        None,
        long_market,
        short_market,
        scale,
        long_kind,
        d("1"),
        d("1500"),
    )
    .unwrap();
    SpreadBatchInput {
        transfer: None,
        bbo: PairNotionalBbo {
            long_price: d("2"),
            long_size: d("15"),
            short_price: d("2"),
            short_size: d("15") * scale,
        },
        long_quantity,
        short_quantity,
        scale,
        long_market,
        short_market,
        position_limit: d("100"),
        position_reference_price: d("1"),
        range,
        opening: false,
        reduce_notional: Some(d("10")),
        cold: false,
        long_kind,
        short_kind,
    }
}

fn lsk_markets_and_range() -> (
    StrategistMarketInput,
    StrategistMarketInput,
    RatioQuantityRange,
) {
    let long_market = StrategistMarketInput {
        max_quantity: None,
        last_price: d("0.37067"),
        lot_size: d("0.0000001"),
        min_quantity: d("0.1"),
        min_notional: Decimal::ZERO,
    };
    let short_market = StrategistMarketInput {
        max_quantity: None,
        last_price: d("0.405"),
        lot_size: d("0.1"),
        min_quantity: d("0.1"),
        min_notional: d("5"),
    };
    let range = spread_quantity_range(
        None,
        long_market,
        short_market,
        Decimal::ONE,
        Spot,
        d("5"),
        d("30"),
    )
    .expect("LSK native opening range");
    (long_market, short_market, range)
}

fn lsk_batch(
    long_market: StrategistMarketInput,
    short_market: StrategistMarketInput,
    range: RatioQuantityRange,
    quantities: (Decimal, Decimal),
    position_reference_price: Decimal,
    opening: bool,
    reduce_notional: Option<Decimal>,
) -> SpreadBatchInput {
    SpreadBatchInput {
        transfer: None,
        bbo: if opening {
            PairNotionalBbo {
                long_price: d("0.37134"),
                long_size: d("100"),
                short_price: d("0.405"),
                short_size: d("100"),
            }
        } else {
            PairNotionalBbo {
                long_price: d("0.37"),
                long_size: d("100"),
                short_price: d("0.38963"),
                short_size: d("100"),
            }
        },
        long_quantity: quantities.0,
        short_quantity: quantities.1,
        scale: Decimal::ONE,
        long_market,
        short_market,
        position_limit: d("25"),
        position_reference_price,
        range,
        opening,
        reduce_notional,
        cold: false,
        long_kind: Spot,
        short_kind: Contract,
    }
}

#[test]
#[allow(clippy::too_many_lines)] // Replay two complete cycles with real cumulative opening-cost semantics.
fn lsk_ladder_repeats_market_close_reopen_cycles_with_cumulative_open_costs() {
    let (long_market, short_market, range) = lsk_markets_and_range();
    assert_eq!(range.minimum, d("13.5"));
    let ladder = PositionLadder {
        open: vec![
            step("260", "5"),
            step("290", "10"),
            step("420", "15"),
            step("680", "20"),
            step("850", "25"),
        ],
        close: vec![
            step("580", "20"),
            step("320", "10"),
            step("260", "5"),
            step("220", "0"),
        ],
    };
    let close_bbo = PairNotionalBbo {
        long_price: d("0.37"),
        long_size: d("100"),
        short_price: d("0.38963"),
        short_size: d("100"),
    };
    let open_bbo = PairNotionalBbo {
        long_price: d("0.37134"),
        long_size: d("100"),
        short_price: d("0.405"),
        short_size: d("100"),
    };
    let mut quantities = (d("62.7372"), d("62.8"));
    let mut cumulative_open_quantity = quantities;
    let mut cumulative_open_value = (
        quantities.0 * d("0.3197271974522293"),
        quantities.1 * d("0.3451353025477707"),
    );

    for cycle in 0..2 {
        let cumulative_average = (
            cumulative_open_value.0 / cumulative_open_quantity.0,
            cumulative_open_value.1 / cumulative_open_quantity.1,
        );
        let close_value = spread_close_amounts(close_bbo, quantities, Decimal::ONE).0;
        if cycle == 0 {
            assert_eq!(close_value, d("24.468764"));
        }
        let (held, reserve) = arb_engine_core::position_batch_amounts(
            false,
            quantities,
            cumulative_average,
            (range, range),
        );
        let close_signal = position_batch_signal(
            PositionBatchSignalInput {
                ratio: false,
                open_metric: Decimal::ZERO,
                close_metric: d("500"),
                entry: Decimal::ZERO,
                exit: Decimal::ZERO,
                position_limit: d("25"),
                held_notional: held,
                reserve_notional: reserve,
                close_held_notional: close_value,
                ladder: Some(&ladder),
            },
            |amount| {
                spread_order_batch(&lsk_batch(
                    long_market,
                    short_market,
                    range,
                    quantities,
                    (cumulative_average.0 + cumulative_average.1) / Decimal::TWO,
                    false,
                    Some(amount),
                ))
                .is_some_and(|(long, short)| long >= d("0.1") && short >= d("0.1"))
            },
        );
        let reduce = match close_signal {
            PositionBatchSignal::Close {
                reduce_notional: Some(amount),
            } => amount,
            other => panic!("cycle {cycle}: expected finite close signal, got {other:?}"),
        };
        let before_close_totals = (cumulative_open_quantity, cumulative_open_value);
        let close_batch = spread_order_batch(&lsk_batch(
            long_market,
            short_market,
            range,
            quantities,
            (cumulative_average.0 + cumulative_average.1) / Decimal::TWO,
            false,
            Some(reduce),
        ))
        .expect("native-rounded retained close");
        if cycle == 0 {
            assert_eq!(reduce, d("4.468764"));
            assert_eq!(close_batch, (d("11.5"), d("11.5")));
        } else {
            assert_eq!(close_batch, (d("13.5"), d("13.5")));
        }
        quantities.0 -= close_batch.0;
        quantities.1 -= close_batch.1;
        assert_eq!(
            spread_close_amounts(close_bbo, quantities, Decimal::ONE).0,
            d("19.988019")
        );
        assert_eq!(
            (cumulative_open_quantity, cumulative_open_value),
            before_close_totals,
            "closing must not reduce cumulative open quantity/value"
        );

        let after_close_value = spread_close_amounts(close_bbo, quantities, Decimal::ONE).0;
        let (after_close_held, after_close_reserve) = arb_engine_core::position_batch_amounts(
            false,
            quantities,
            cumulative_average,
            (range, range),
        );
        let same_quote = position_batch_signal(
            PositionBatchSignalInput {
                ratio: false,
                open_metric: Decimal::ZERO,
                close_metric: d("500"),
                entry: Decimal::ZERO,
                exit: Decimal::ZERO,
                position_limit: d("25"),
                held_notional: after_close_held,
                reserve_notional: after_close_reserve,
                close_held_notional: after_close_value,
                ladder: Some(&ladder),
            },
            |amount| {
                spread_order_batch(&lsk_batch(
                    long_market,
                    short_market,
                    range,
                    quantities,
                    (cumulative_average.0 + cumulative_average.1) / Decimal::TWO,
                    false,
                    Some(amount),
                ))
                .is_some_and(|(long, short)| long >= d("0.1") && short >= d("0.1"))
            },
        );
        assert_eq!(same_quote, PositionBatchSignal::Idle);

        let reopen_signal = position_batch_signal(
            PositionBatchSignalInput {
                ratio: false,
                open_metric: d("900"),
                close_metric: d("900"),
                entry: Decimal::ZERO,
                exit: Decimal::ZERO,
                position_limit: d("25"),
                held_notional: after_close_held,
                reserve_notional: after_close_reserve,
                close_held_notional: after_close_value,
                ladder: Some(&ladder),
            },
            |_| true,
        );
        assert_eq!(
            reopen_signal,
            PositionBatchSignal::Open {
                position_limit: d("25"),
            },
            "cycle {cycle} must reopen from the fresh quote after the close"
        );
        let open_batch = spread_order_batch(&lsk_batch(
            long_market,
            short_market,
            range,
            quantities,
            (cumulative_average.0 + cumulative_average.1) / Decimal::TWO,
            true,
            None,
        ))
        .expect("minimum native opening batch fits retained position");
        assert_eq!(open_batch, (d("13.5"), d("13.5")));
        quantities.0 += open_batch.0;
        quantities.1 += open_batch.1;
        cumulative_open_quantity.0 += open_batch.0;
        cumulative_open_quantity.1 += open_batch.1;
        cumulative_open_value.0 += open_batch.0 * open_bbo.long_price;
        cumulative_open_value.1 += open_batch.1 * open_bbo.short_price;

        let updated_average = (
            cumulative_open_value.0 / cumulative_open_quantity.0,
            cumulative_open_value.1 / cumulative_open_quantity.1,
        );
        let (updated_mean, _) = arb_engine_core::position_batch_amounts(
            false,
            quantities,
            updated_average,
            (range, range),
        );
        assert!(updated_mean > d("20"));
        assert!(
            updated_mean <= d("25"),
            "updated mean cost was {updated_mean}"
        );
    }
}

#[test]
fn ordinary_positive_retention_uses_the_higher_live_leg_value_and_ceil_common_lot() {
    let markets = [
        ("SF", Spot, Contract),
        ("FS", Contract, Spot),
        ("SS", Spot, Spot),
        ("FF", Contract, Contract),
    ];
    for (name, long_kind, short_kind) in markets {
        let input = ordinary_retention_batch(long_kind, short_kind, Decimal::ONE);
        assert_eq!(
            spread_close_amounts(
                input.bbo,
                (input.long_quantity, input.short_quantity),
                input.scale
            ),
            (d("30"), d("2")),
            "{name} close amount source"
        );
        let closing = spread_order_batch(&input).expect("retained close batch");
        assert_eq!(closing, (d("5"), d("5")), "{name} quantities");
        let retained_market_value = spread_close_amounts(
            input.bbo,
            (
                input.long_quantity - closing.0,
                input.short_quantity - closing.1,
            ),
            input.scale,
        )
        .0;
        assert_eq!(
            retained_market_value,
            d("20"),
            "{name} retained market value"
        );
    }

    let scaled = ordinary_retention_batch(Spot, Contract, d("2"));
    let closing = spread_order_batch(&scaled).expect("scaled retained close batch");
    assert_eq!(closing, (d("3"), d("6")));
    assert_eq!(
        spread_close_amounts(
            scaled.bbo,
            (
                scaled.long_quantity - closing.0,
                scaled.short_quantity - closing.1,
            ),
            scaled.scale,
        )
        .0,
        d("48"),
        "scaled close rounds up one common lot on the higher normalized leg"
    );

    let mut depth_limited = ordinary_retention_batch(Spot, Contract, Decimal::ONE);
    depth_limited.bbo.long_size = d("12");
    depth_limited.bbo.short_size = d("12");
    depth_limited.reduce_notional = Some(d("25"));
    assert_eq!(spread_order_batch(&depth_limited), Some((d("10"), d("10"))));

    let mut position_limited = ordinary_retention_batch(Spot, Contract, Decimal::ONE);
    position_limited.long_quantity = d("3");
    position_limited.short_quantity = d("20");
    position_limited.bbo.long_price = d("2");
    position_limited.bbo.short_price = d("1.5");
    position_limited.reduce_notional = Some(d("20"));
    assert_eq!(
        spread_order_batch(&position_limited),
        Some((d("3"), d("3")))
    );

    let mut full_close = ordinary_retention_batch(Spot, Contract, Decimal::ONE);
    full_close.bbo.long_size = d("10");
    full_close.bbo.short_size = d("10");
    full_close.reduce_notional = None;
    assert_eq!(spread_order_batch(&full_close), Some((d("15"), d("15"))));
    full_close.reduce_notional = Some(d("30"));
    assert_eq!(spread_order_batch(&full_close), Some((d("15"), d("15"))));

    full_close.opening = true;
    full_close.long_quantity = Decimal::ZERO;
    full_close.short_quantity = Decimal::ZERO;
    let with_close_limit = spread_order_batch(&full_close);
    full_close.reduce_notional = None;
    assert_eq!(with_close_limit, Some((d("10"), d("10"))));
    assert_eq!(spread_order_batch(&full_close), with_close_limit);
}

#[test]
fn ordinary_zero_target_preserves_the_legacy_cost_ceiling_and_unequal_tail() {
    let long_market = StrategistMarketInput {
        max_quantity: None,
        last_price: Decimal::ONE,
        lot_size: Decimal::ONE,
        min_quantity: d("2"),
        min_notional: d("0.01"),
    };
    let short_market = long_market;
    let range = spread_quantity_range(
        None,
        long_market,
        short_market,
        Decimal::ONE,
        Spot,
        d("0.1"),
        d("100"),
    )
    .unwrap();
    assert_eq!(range.minimum, d("2"));
    let batch = SpreadBatchInput {
        transfer: None,
        bbo: PairNotionalBbo {
            long_price: Decimal::ONE,
            long_size: d("20"),
            short_price: Decimal::ONE,
            short_size: d("20"),
        },
        long_quantity: d("10"),
        short_quantity: d("8"),
        scale: Decimal::ONE,
        long_market,
        short_market,
        position_limit: d("100"),
        position_reference_price: Decimal::ONE,
        range,
        opening: false,
        // The zero tier is expressed as the full live-market value. Its legacy cost-based
        // capacity is still applied before the asymmetric SF tail branch.
        reduce_notional: Some(d("10")),
        cold: false,
        long_kind: Spot,
        short_kind: Contract,
    };
    assert_eq!(spread_order_batch(&batch), Some((d("9"), d("8"))));
}

#[test]
fn non_ladder_opening_keeps_the_original_point_six_one_eight_reserve() {
    let mut input = ordinary_ladder_batch(Spot, Contract, true, d("0.618"), None, Decimal::ZERO);
    input.long_market = market("1", "1", "1");
    input.short_market = input.long_market;
    input.position_reference_price = Decimal::ONE;
    input.range = spread_quantity_range(
        None,
        input.long_market,
        input.short_market,
        Decimal::ONE,
        Spot,
        d("0.01"),
        d("10"),
    )
    .unwrap();
    input.bbo.long_price = Decimal::ONE;
    input.bbo.short_price = Decimal::ONE;
    input.bbo.long_size = Decimal::ONE;
    input.bbo.short_size = Decimal::ONE;
    assert_eq!(spread_order_batch(&input), None);
    input.position_limit = d("1.618");
    assert_eq!(
        spread_order_batch(&input),
        Some((Decimal::ONE, Decimal::ONE))
    );
}

fn fr_retention_batch() -> FuturesRatioBatchInput {
    let range = RatioQuantityRange::refresh(None, d("1"), market("1", "1", "5"), d("4"), d("100"))
        .expect("FR retention range");
    FuturesRatioBatchInput {
        bbo: PairNotionalBbo {
            long_price: d("1"),
            long_size: d("15"),
            short_price: d("1"),
            short_size: d("15"),
        },
        long_quantity: d("15"),
        short_quantity: d("15"),
        long_cost_price: d("1"),
        short_cost_price: d("1"),
        long_range: range,
        short_range: range,
        position_limit: d("1000"),
        reduce_notional: Some(d("10")),
        position_rate: None,
        value_ratio: Decimal::ONE,
        cold: false,
    }
}

#[test]
fn default_fr_retention_caps_regular_early_and_cost_adjusted_closes() {
    for (name, depth) in [("regular", "15"), ("early insufficient-position", "20")] {
        let mut input = fr_retention_batch();
        input.bbo.long_size = d(depth);
        input.bbo.short_size = d(depth);
        let closing = futures_ratio_close_batch(input).expect("default FR retained batch");
        assert_eq!(closing, (d("10"), d("10")), "{name} quantities");
        let retained = ((input.long_quantity - closing.0) * input.long_cost_price
            + (input.short_quantity - closing.1) * input.short_cost_price)
            / Decimal::TWO;
        assert_eq!(retained, d("5"), "{name} mean retained cost");
    }

    let mut input = fr_retention_batch();
    input.bbo.long_price = d("0.5");
    input.bbo.short_price = d("0.5");
    input.long_cost_price = d("1");
    input.short_cost_price = d("1.2");

    let closing = futures_ratio_close_batch(input).expect("bounded default FR batch");
    assert_eq!(closing, (d("9"), d("9")));
    let held_mean = (input.long_quantity * input.long_cost_price
        + input.short_quantity * input.short_cost_price)
        / Decimal::TWO;
    let retained = ((input.long_quantity - closing.0) * input.long_cost_price
        + (input.short_quantity - closing.1) * input.short_cost_price)
        / Decimal::TWO;
    assert_eq!(held_mean, d("16.5"));
    assert_eq!(retained, d("6.6"));
    assert!(held_mean - retained <= input.reduce_notional.unwrap());

    for ratio in [Decimal::ONE, d("2")] {
        for reduce in [None, Some(d("15"))] {
            let mut input = fr_retention_batch();
            input.value_ratio = ratio;
            input.bbo.long_size = d("10");
            input.bbo.short_size = d("10");
            input.reduce_notional = reduce;
            assert_eq!(
                futures_ratio_close_batch(input),
                Some((d("15"), d("15"))),
                "full-close tail for ratio {ratio} and limit {reduce:?}"
            );
        }
    }
}

#[test]
fn custom_fr_retention_caps_bbo_sized_close_to_mean_cost_budget() {
    for price in [d("0.5"), d("1")] {
        let mut input = fr_retention_batch();
        input.value_ratio = d("2");
        input.bbo.long_price = price;
        input.bbo.short_price = price;

        let closing = futures_ratio_close_batch(input).expect("bounded custom FR batch");
        assert_eq!(closing, (d("10"), d("10")));
        let retained = ((input.long_quantity - closing.0) * input.long_cost_price
            + (input.short_quantity - closing.1) * input.short_cost_price)
            / Decimal::TWO;
        assert_eq!(retained, d("5"));
    }
}

#[test]
fn default_fr_selector_skips_unexecutable_minimum_tier_for_the_next_native_batch() {
    let native = StrategistMarketInput {
        max_quantity: None,
        last_price: Decimal::ONE,
        lot_size: d("0.1"),
        min_quantity: d("0.1"),
        min_notional: d("0.01"),
    };
    let range = RatioQuantityRange::refresh(None, d("1"), native, d("1"), d("100"))
        .expect("default FR range");
    assert_eq!(range.minimum, d("1.1"));
    let input = FuturesRatioBatchInput {
        bbo: PairNotionalBbo {
            long_price: d("1"),
            long_size: d("10"),
            short_price: d("2"),
            short_size: d("10"),
        },
        long_quantity: d("10"),
        short_quantity: d("10"),
        long_cost_price: d("1"),
        short_cost_price: d("1"),
        long_range: range,
        short_range: range,
        position_limit: d("100"),
        reduce_notional: None,
        position_rate: Some(Decimal::ONE),
        value_ratio: Decimal::ONE,
        cold: false,
    };
    let ladder = PositionLadder {
        open: vec![step("1", "0")],
        close: vec![step("580", "9.9"), step("500", "9.7"), step("100", "0")],
    };
    let selected = position_batch_signal(
        PositionBatchSignalInput {
            ratio: true,
            open_metric: d("2"),
            close_metric: d("550"),
            entry: Decimal::ZERO,
            exit: Decimal::ZERO,
            position_limit: d("100"),
            held_notional: d("10"),
            reserve_notional: d("4"),
            close_held_notional: d("10"),
            ladder: Some(&ladder),
        },
        |amount| {
            let mut candidate = input;
            candidate.reduce_notional = Some(amount);
            futures_ratio_close_batch(candidate)
                .is_some_and(|(long, short)| long >= d("0.1") && short >= d("0.1"))
        },
    );
    assert_eq!(
        selected,
        PositionBatchSignal::Close {
            reduce_notional: Some(d("0.3")),
        }
    );
    let mut candidate = input;
    candidate.reduce_notional = Some(d("0.3"));
    assert_eq!(
        futures_ratio_close_batch(candidate),
        Some((d("0.4"), d("0.2")))
    );
}

#[test]
fn custom_fr_finite_close_can_fall_below_the_opening_block_minimum() {
    let native = StrategistMarketInput {
        max_quantity: None,
        last_price: Decimal::ONE,
        lot_size: d("0.1"),
        min_quantity: d("0.1"),
        min_notional: d("5"),
    };
    let range = RatioQuantityRange::refresh(None, d("1"), native, d("5"), d("100"))
        .expect("custom FR opening range");
    assert_eq!(range.minimum, d("5.1"));
    let input = FuturesRatioBatchInput {
        bbo: PairNotionalBbo {
            long_price: Decimal::ONE,
            long_size: d("100"),
            short_price: Decimal::ONE,
            short_size: d("100"),
        },
        long_quantity: d("28"),
        short_quantity: d("14"),
        long_cost_price: Decimal::ONE,
        short_cost_price: Decimal::ONE,
        long_range: range,
        short_range: range,
        position_limit: d("100"),
        reduce_notional: Some(d("1")),
        position_rate: None,
        value_ratio: d("2"),
        cold: false,
    };
    let closing = futures_ratio_close_batch(input).expect("finite custom-ratio close");
    assert_eq!(closing, (d("0.9"), d("0.4")));
    let remaining_mean = ((input.long_quantity - closing.0) * input.long_cost_price
        + (input.short_quantity - closing.1) * input.short_cost_price)
        / Decimal::TWO;
    assert!(remaining_mean >= d("20"));
    assert!(remaining_mean <= d("21"));
}

#[test]
fn close_tier_selection_reports_the_compared_tier_and_unexecutable_retentions() {
    // SKHYNIX/SKHY: 9.38 held cannot retain 10; reducing to 5 is below one leg's minimum unit,
    // so the zero tier's threshold is the one actually compared.
    let ladder = PositionLadder {
        open: vec![step("6.72", "5")],
        close: vec![step("6.70", "10"), step("6.72", "5"), step("6.78", "0")],
    };
    let (signal, tier) = position_batch_signal_with_close_tier(
        PositionBatchSignalInput {
            ratio: true,
            open_metric: d("6.735"),
            close_metric: d("6.734"),
            entry: d("6.72"),
            exit: d("6.7201"),
            position_limit: d("30"),
            held_notional: d("9.38"),
            reserve_notional: d("12"),
            close_held_notional: d("9.38"),
            ladder: Some(&ladder),
        },
        |_| false,
    );
    assert_eq!(signal, PositionBatchSignal::Idle);
    assert_eq!(
        tier,
        Some(CloseLadderSelection {
            index: Some(2),
            threshold: Some(d("6.78")),
            unexecutable: vec![1],
        })
    );
}
