//! Pure card price and ratio alert evaluation.
//!
//! The caller supplies the current ratio/spread points, price changes from each open-price
//! baseline, and the last warning timestamp; this module returns display values, alert events,
//! and the next in-memory timestamp. Ratio points and regression use raw A/B units; legacy
//! display multipliers are ignored. It does not read configuration, schedule work, send
//! notifications, or persist state.

use arb_domain::CardOptions;
use rust_decimal::Decimal;

/// Shared strict interval between price/spread/ratio warnings, in milliseconds.
pub const CARD_PRICE_ALERT_COOLDOWN_MS: i64 = 10_000;

/// State retained by one card between pure alert evaluations.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct CardPriceAlertState {
    /// Timestamp of the most recent price or ratio warning, in Unix milliseconds.
    pub last_warning_at_ms: Option<i64>,
}

/// Current values consumed by the card's two alert families.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct CardPriceAlertInput {
    /// Whether `open_point` and `close_point` are ratio points and should use ratio alerts.
    pub is_ratio: bool,
    /// Raw current opening ratio, or no point when the quote is unavailable.
    pub open_point: Option<Decimal>,
    /// Raw current closing ratio, or no point when the quote is unavailable.
    pub close_point: Option<Decimal>,
    /// The opening-leg percentage change from its average opening price.
    pub open_change_percent: Option<Decimal>,
    /// The closing-leg percentage change from its average opening price.
    pub close_change_percent: Option<Decimal>,
    /// Optional regression zero in raw A/B units.
    pub regression: Option<Decimal>,
    /// Current Unix time in milliseconds.
    pub now_ms: i64,
}

/// Values displayed by the ratio alert utility and used for strict threshold comparisons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardRatioAlertDisplay {
    /// Raw current opening point, or its regression percentage when a zero is configured.
    pub open: Option<Decimal>,
    /// Raw current closing point, or its regression percentage when a zero is configured.
    pub close: Option<Decimal>,
    /// Greater threshold after the same display conversion.
    pub greater: Option<Decimal>,
    /// Less threshold after the same display conversion.
    pub less: Option<Decimal>,
    /// Display label for the greater threshold (`--` when invalid or absent).
    pub greater_label: String,
    /// Display label for the less threshold (`--` when invalid or absent).
    pub less_label: String,
    /// Whether the greater condition is active for either current point.
    pub greater_triggered: bool,
    /// Whether the less condition is active for either current point.
    pub less_triggered: bool,
}

impl Default for CardRatioAlertDisplay {
    fn default() -> Self {
        Self {
            open: None,
            close: None,
            greater: None,
            less: None,
            greater_label: "--".to_owned(),
            less_label: "--".to_owned(),
            greater_triggered: false,
            less_triggered: false,
        }
    }
}

/// A warning produced by one evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardPriceAlertEvent {
    /// At least one leg exceeded `price_alert` according to `price_alert_only_rise`.
    PriceChange {
        open_change_percent: Option<Decimal>,
        close_change_percent: Option<Decimal>,
        limit: Decimal,
        unit: &'static str,
    },
    /// A ratio point is strictly above the configured greater threshold.
    Greater {
        label: String,
        value: Decimal,
        limit: Decimal,
        unit: &'static str,
    },
    /// A ratio point is strictly below the configured less threshold.
    Less {
        label: String,
        value: Decimal,
        limit: Decimal,
        unit: &'static str,
    },
}

/// Result of evaluating both card alert families.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardPriceAlertEvaluation {
    pub display: CardRatioAlertDisplay,
    pub events: Vec<CardPriceAlertEvent>,
    pub next_state: CardPriceAlertState,
}

/// Evaluate one card's price and ratio alerts without side effects.
///
/// Initializes the warning timestamp on the first calculation. A price-change event then
/// requires a timestamp delta strictly greater than 10 seconds, including greater/less alerts.
/// Display comparisons remain available during cooldown.
#[must_use]
pub fn evaluate_card_price_alerts(
    options: &CardOptions,
    state: CardPriceAlertState,
    input: CardPriceAlertInput,
) -> CardPriceAlertEvaluation {
    let mut next_state = state;
    if next_state.last_warning_at_ms.is_none() {
        next_state.last_warning_at_ms = Some(input.now_ms);
    }

    let display = if input.is_ratio {
        ratio_alert_display(
            options,
            input.open_point,
            input.close_point,
            input.regression,
        )
    } else {
        spread_alert_display(options, input.open_point, input.close_point)
    };

    let mut events = Vec::new();
    let price_change_due = next_state.last_warning_at_ms.is_some_and(|timestamp| {
        input.now_ms.saturating_sub(timestamp) > CARD_PRICE_ALERT_COOLDOWN_MS
    });
    if price_change_due
        && let Some(limit) = options.price_alert
        && should_trigger_price_change_alert(
            Some(limit),
            input.open_change_percent,
            input.close_change_percent,
            options.price_alert_only_rise,
        )
    {
        events.push(CardPriceAlertEvent::PriceChange {
            open_change_percent: input.open_change_percent,
            close_change_percent: input.close_change_percent,
            limit,
            unit: "percent",
        });
        next_state.last_warning_at_ms = Some(input.now_ms);
    }

    let unit = if input.is_ratio {
        if input.regression.is_some_and(|value| value > Decimal::ZERO) {
            "percent"
        } else {
            "decimal"
        }
    } else {
        "bps"
    };
    if price_change_due
        && display.less_triggered
        && let Some((value, limit)) = [display.open, display.close]
            .into_iter()
            .flatten()
            .min()
            .zip(display.less)
    {
        events.push(CardPriceAlertEvent::Less {
            label: display.less_label.clone(),
            value,
            limit,
            unit,
        });
        next_state.last_warning_at_ms = Some(input.now_ms);
    }
    if price_change_due
        && display.greater_triggered
        && let Some((value, limit)) = [display.open, display.close]
            .into_iter()
            .flatten()
            .max()
            .zip(display.greater)
    {
        events.push(CardPriceAlertEvent::Greater {
            label: display.greater_label.clone(),
            value,
            limit,
            unit,
        });
        next_state.last_warning_at_ms = Some(input.now_ms);
    }

    CardPriceAlertEvaluation {
        display,
        events,
        next_state,
    }
}

/// Compute a leg's price-change percentage from its average opening price.
///
/// Uses `(current_mid - average_open) / average_open * 100`; positive means rising.
#[must_use]
pub fn card_price_change_percent(
    average_open_price: Decimal,
    current_price: Decimal,
) -> Option<Decimal> {
    if average_open_price <= Decimal::ZERO {
        return None;
    }
    current_price
        .checked_sub(average_open_price)?
        .checked_div(average_open_price)?
        .checked_mul(Decimal::from(100_u32))
}

fn spread_alert_display(
    options: &CardOptions,
    open: Option<Decimal>,
    close: Option<Decimal>,
) -> CardRatioAlertDisplay {
    let greater = options.greater_price_alert;
    let less = options.less_price_alert;
    let label = |value: Option<Decimal>| {
        value.map_or_else(
            || "--".to_owned(),
            |value| format!("{}%", value / Decimal::from(100)),
        )
    };
    CardRatioAlertDisplay {
        open,
        close,
        greater,
        less,
        greater_label: label(greater),
        less_label: label(less),
        greater_triggered: greater.is_some_and(|threshold| {
            [open, close]
                .into_iter()
                .flatten()
                .any(|value| value > threshold)
        }),
        less_triggered: less.is_some_and(|threshold| {
            [open, close]
                .into_iter()
                .flatten()
                .any(|value| value < threshold)
        }),
    }
}

fn ratio_alert_display(
    options: &CardOptions,
    open_point: Option<Decimal>,
    close_point: Option<Decimal>,
    regression: Option<Decimal>,
) -> CardRatioAlertDisplay {
    let regression = positive(regression);
    let open = ratio_display_value(open_point, regression);
    let close = ratio_display_value(close_point, regression);
    let greater = ratio_display_value(options.greater_price_alert, regression);
    let less = ratio_display_value(options.less_price_alert, regression);

    CardRatioAlertDisplay {
        open,
        close,
        greater,
        less,
        greater_label: format_ratio_alert_value(greater, regression.is_some()),
        less_label: format_ratio_alert_value(less, regression.is_some()),
        greater_triggered: greater.is_some_and(|threshold| {
            open.is_some_and(|value| value > threshold)
                || close.is_some_and(|value| value > threshold)
        }),
        less_triggered: less.is_some_and(|threshold| {
            open.is_some_and(|value| value < threshold)
                || close.is_some_and(|value| value < threshold)
        }),
    }
}

fn ratio_display_value(raw: Option<Decimal>, regression: Option<Decimal>) -> Option<Decimal> {
    let raw = positive(raw)?;
    regression.map_or(Some(raw), |base| {
        base.checked_sub(raw)?
            .checked_mul(Decimal::from(200_u32))?
            .checked_div(base.checked_add(raw)?)
    })
}

fn should_trigger_price_change_alert(
    threshold: Option<Decimal>,
    open_change_percent: Option<Decimal>,
    close_change_percent: Option<Decimal>,
    only_rise: bool,
) -> bool {
    let Some(threshold) = positive(threshold) else {
        return false;
    };
    [open_change_percent, close_change_percent]
        .into_iter()
        .flatten()
        .any(|change| {
            if only_rise {
                change > threshold
            } else {
                change.abs() > threshold
            }
        })
}

fn positive(value: Option<Decimal>) -> Option<Decimal> {
    value.filter(|value| *value > Decimal::ZERO)
}

fn format_ratio_alert_value(value: Option<Decimal>, regression: bool) -> String {
    let Some(value) = value else {
        return "--".to_owned();
    };
    if regression {
        return format_fixed(value, 2) + "%";
    }
    trim_decimal_zeros(&format_fixed(value, 12))
}

fn format_fixed(value: Decimal, places: u32) -> String {
    if value.is_zero() {
        return if places == 0 {
            "0".to_owned()
        } else {
            format!("0.{}", "0".repeat(places as usize))
        };
    }
    let rounded = value.round_dp(places);
    let text = rounded.to_string();
    let (negative, unsigned) = text
        .strip_prefix('-')
        .map_or((false, text.as_str()), |value| (true, value));
    let mut parts = unsigned.split('.');
    let integer = parts.next().unwrap_or("0");
    let fraction = parts.next().unwrap_or("");
    let padded = format!("{fraction:0<width$}", width = places as usize);
    let result = if places == 0 {
        integer.to_owned()
    } else {
        format!("{integer}.{padded}")
    };
    if negative {
        format!("-{result}")
    } else {
        result
    }
}

fn trim_decimal_zeros(value: &str) -> String {
    let Some((integer, fraction)) = value.split_once('.') else {
        return value.to_owned();
    };
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        integer.to_owned()
    } else {
        format!("{integer}.{fraction}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn options() -> CardOptions {
        CardOptions {
            price_alert: Some(Decimal::from(5)),
            ..CardOptions::default()
        }
    }

    #[test]
    fn price_change_uses_average_open_baseline() {
        assert_eq!(
            card_price_change_percent(Decimal::from(100), Decimal::from(95)),
            Some(Decimal::from(-5))
        );
        assert_eq!(
            card_price_change_percent(Decimal::ZERO, Decimal::from(95)),
            None
        );
    }

    #[test]
    fn price_alert_initializes_then_requires_strict_ten_second_interval() {
        let input = CardPriceAlertInput {
            open_change_percent: Some(Decimal::from(6)),
            now_ms: 1_000,
            ..CardPriceAlertInput::default()
        };
        let first = evaluate_card_price_alerts(&options(), CardPriceAlertState::default(), input);
        assert!(first.events.is_empty());
        assert_eq!(first.next_state.last_warning_at_ms, Some(1_000));

        let equal = evaluate_card_price_alerts(
            &options(),
            first.next_state,
            CardPriceAlertInput {
                now_ms: 11_000,
                ..input
            },
        );
        assert!(equal.events.is_empty());

        let due = evaluate_card_price_alerts(
            &options(),
            equal.next_state,
            CardPriceAlertInput {
                now_ms: 11_001,
                ..input
            },
        );
        assert_eq!(due.events.len(), 1);
        assert!(matches!(
            due.events[0],
            CardPriceAlertEvent::PriceChange { .. }
        ));
        assert_eq!(due.next_state.last_warning_at_ms, Some(11_001));
    }

    #[test]
    fn only_rise_uses_positive_changes_and_equality_does_not_trigger() {
        let mut config = options();
        config.price_alert_only_rise = true;
        let state = CardPriceAlertState {
            last_warning_at_ms: Some(1),
        };
        let falling = evaluate_card_price_alerts(
            &config,
            state,
            CardPriceAlertInput {
                open_change_percent: Some(Decimal::from(-6)),
                now_ms: 20_002,
                ..CardPriceAlertInput::default()
            },
        );
        assert!(falling.events.is_empty());

        let equal = evaluate_card_price_alerts(
            &config,
            state,
            CardPriceAlertInput {
                open_change_percent: Some(Decimal::from(5)),
                now_ms: 10_001,
                ..CardPriceAlertInput::default()
            },
        );
        assert!(equal.events.is_empty());
    }

    #[test]
    fn raw_ratio_display_ignores_legacy_multiplier() {
        let mut config = CardOptions {
            greater_price_alert: Some(Decimal::from(10)),
            less_price_alert: Some(Decimal::from(5)),
            rate_multiply: Decimal::from(2),
            ..CardOptions::default()
        };
        let result = evaluate_card_price_alerts(
            &config,
            CardPriceAlertState::default(),
            CardPriceAlertInput {
                is_ratio: true,
                open_point: Some(Decimal::from(6)),
                close_point: Some(Decimal::from(5)),
                now_ms: 1,
                ..CardPriceAlertInput::default()
            },
        );
        assert_eq!(result.display.open, Some(Decimal::from(6)));
        assert_eq!(result.display.close, Some(Decimal::from(5)));
        assert_eq!(result.display.greater, Some(Decimal::from(10)));
        assert_eq!(result.display.less, Some(Decimal::from(5)));
        assert!(!result.display.greater_triggered);
        assert!(!result.display.less_triggered);
        assert_eq!(result.display.greater_label, "10");
        assert_eq!(result.display.less_label, "5");

        config.rate_multiply = Decimal::ZERO;
        let fallback = evaluate_card_price_alerts(
            &config,
            CardPriceAlertState::default(),
            CardPriceAlertInput {
                is_ratio: true,
                open_point: Some(Decimal::from(6)),
                now_ms: 1,
                ..CardPriceAlertInput::default()
            },
        );
        assert_eq!(fallback.display.open, Some(Decimal::from(6)));
    }

    #[test]
    fn regression_display_and_strict_greater_less_match_card() {
        let config = CardOptions {
            greater_price_alert: Some(Decimal::from(100)),
            less_price_alert: Some(Decimal::from(-10)),
            ..CardOptions::default()
        };
        let equal = evaluate_card_price_alerts(
            &config,
            CardPriceAlertState::default(),
            CardPriceAlertInput {
                is_ratio: true,
                regression: Some(Decimal::from(100)),
                open_point: Some(Decimal::from(100)),
                now_ms: 1,
                ..CardPriceAlertInput::default()
            },
        );
        assert_eq!(equal.display.open, Some(Decimal::ZERO));
        assert_eq!(equal.display.greater, Some(Decimal::from(0)));
        assert_eq!(equal.display.less, None);
        assert!(!equal.display.greater_triggered);
        assert_eq!(equal.display.greater_label, "0.00%");
        assert_eq!(equal.events.len(), 0);
    }

    #[test]
    fn invalid_ratio_points_do_not_trigger_or_display() {
        let config = CardOptions {
            greater_price_alert: Some(Decimal::from(1)),
            less_price_alert: Some(Decimal::from(1)),
            ..CardOptions::default()
        };
        let result = evaluate_card_price_alerts(
            &config,
            CardPriceAlertState::default(),
            CardPriceAlertInput {
                is_ratio: true,
                open_point: Some(Decimal::ZERO),
                close_point: Some(Decimal::from(-1)),
                now_ms: 1,
                ..CardPriceAlertInput::default()
            },
        );
        assert_eq!(result.display.open, None);
        assert_eq!(result.display.close, None);
        assert!(!result.display.greater_triggered);
        assert!(!result.display.less_triggered);
    }
    #[test]
    fn ordinary_and_ratio_alerts_share_strict_cooldown() {
        for is_ratio in [false, true] {
            let config = CardOptions {
                greater_price_alert: Some(Decimal::ONE),
                ..CardOptions::default()
            };
            let state = CardPriceAlertState {
                last_warning_at_ms: Some(0),
            };
            let input = CardPriceAlertInput {
                is_ratio,
                open_point: Some(Decimal::from(2)),
                now_ms: 10_000,
                ..CardPriceAlertInput::default()
            };
            assert!(
                evaluate_card_price_alerts(&config, state, input)
                    .events
                    .is_empty()
            );
            let due = evaluate_card_price_alerts(
                &config,
                state,
                CardPriceAlertInput {
                    now_ms: 10_001,
                    ..input
                },
            );
            assert!(matches!(
                due.events.as_slice(),
                [CardPriceAlertEvent::Greater { .. }]
            ));
            assert!(
                evaluate_card_price_alerts(
                    &config,
                    due.next_state,
                    CardPriceAlertInput {
                        now_ms: 10_002,
                        ..input
                    }
                )
                .events
                .is_empty()
            );
        }
        let config = CardOptions {
            less_price_alert: Some(Decimal::ZERO),
            ..CardOptions::default()
        };
        assert!(spread_alert_display(&config, Some(Decimal::NEGATIVE_ONE), None).less_triggered);
    }
}
