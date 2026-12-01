//! 对照固定 Card v1.9.16 原模块生成的盘口准入样本。
//!
//! 输入是离线 sandbox 导出的时间序列，输出 Rust 与原模块结果是否一致；
//! 不连接交易所，不验证时钟采样服务、网络时序或真实下单。

use arb_domain::TradingMode;
use arb_engine_core::CardBooks;
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    observations: Vec<[i64; 2]>,
    timestamps_ms: [i64; 2],
    corrected_now_ms: i64,
    mode: TradingMode,
    slow_venue: bool,
    expected: bool,
}

#[test]
fn matches_golden_card_book_decisions() {
    let fixture: Fixture = serde_json::from_str(include_str!("fixtures/card-books.json")).unwrap();
    assert!(!fixture.cases.is_empty());
    for case in fixture.cases {
        let mut books = CardBooks::default();
        for timestamp in case.observations {
            books.observe(timestamp);
        }
        assert_eq!(
            books.accepts(
                case.timestamps_ms,
                case.corrected_now_ms,
                case.mode,
                case.slow_venue
            ),
            case.expected,
            "{}",
            case.name,
        );
    }
}
