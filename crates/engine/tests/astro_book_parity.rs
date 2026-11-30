//! 对照固定 Astro v1.9.16 原模块生成的盘口准入样本。
//!
//! 输入是离线 sandbox 导出的时间序列，输出 Rust 与原模块结果是否一致；
//! 不连接交易所，不验证时钟采样服务、网络时序或真实下单。

use arb_domain::TradingMode;
use arb_engine_core::AstroBooks;
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    source_sha256: String,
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
fn matches_original_astro_book_decisions() {
    let fixture: Fixture = serde_json::from_str(include_str!("fixtures/astro-books.json")).unwrap();
    assert_eq!(
        fixture.source_sha256,
        "de1b8576382676cc6c24746580f6f401c4b85b0b7e643dcc9d98fed0d7083d1d"
    );
    assert!(!fixture.cases.is_empty());
    for case in fixture.cases {
        let mut books = AstroBooks::default();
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
