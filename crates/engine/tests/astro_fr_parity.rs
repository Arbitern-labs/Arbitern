//! Astro v1.9.16 自定义 FR 开仓定量的窄回归：覆盖成对计划和严格改善的单腿回退。

use arb_engine_core::{
    FuturesRatioBatchInput, PairNotionalBbo, RatioQuantityRange, StrategistMarketInput,
    futures_ratio_open_batch,
};
use rust_decimal::Decimal;
use std::str::FromStr;

fn d(value: &str) -> Decimal {
    Decimal::from_str(value).expect("valid test decimal")
}

fn quantity_range(reference_price: &str) -> RatioQuantityRange {
    RatioQuantityRange::refresh(
        None,
        d(reference_price),
        StrategistMarketInput {
            max_quantity: None,
            last_price: d(reference_price),
            lot_size: d("0.01"),
            min_quantity: d("0.01"),
            min_notional: d("0.01"),
        },
        d("0.01"),
        d("1000"),
    )
    .expect("valid ratio quantity range")
}

fn custom_fr_input() -> FuturesRatioBatchInput {
    FuturesRatioBatchInput {
        bbo: PairNotionalBbo {
            long_price: d("100"),
            long_size: d("0.4"),
            short_price: d("100"),
            short_size: d("0.4"),
        },
        long_quantity: d("1"),
        short_quantity: d("0.2"),
        long_cost_price: d("100"),
        short_cost_price: d("100"),
        long_range: quantity_range("100"),
        short_range: quantity_range("100"),
        position_limit: d("130.618"),
        reduce_notional: None,
        position_rate: None,
        value_ratio: d("2"),
        cold: false,
    }
}

#[test]
fn custom_fr_keeps_b_only_when_it_strictly_improves_ratio_error() {
    let mut input = custom_fr_input();
    input.position_limit = d("90.618");

    // Astro's plan is A=0, B=0.25. The zero A leg is not a pair gate: B alone
    // moves |100 - 2 * 20| from 60 to 10 and is therefore retained.
    assert_eq!(futures_ratio_open_batch(input), Some((d("0"), d("0.25"))));
}

#[test]
fn custom_fr_keeps_both_positive_planned_legs() {
    assert_eq!(
        futures_ratio_open_batch(custom_fr_input()),
        Some((d("0.3"), d("0.45")))
    );
}
