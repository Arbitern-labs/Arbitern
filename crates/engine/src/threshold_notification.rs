//! `arbitern` Threshold 命中判定與既有四行通知的格式化。
//!
//! 输入是 Threshold 定义、公式上下文、Hedging 名称及两腿标识，輸出類型化命中，由調用方另行格式化通知；周期
//! 调度、冷却、渠道选择、外部投递、状态持久化和策略目标计算不属于本模块。

use crate::{FormulaRuntimeInput, build_formula_context};
use arb_domain::{BooleanFormula, FormulaDimension, ThresholdDefinition};
use rust_decimal::Decimal;

/// Evaluates `arbitern` notification thresholds against one Hedging snapshot.
///
/// The caller owns scheduling and delivery. This pure function preserves the `arbitern` rule that only
/// thresholds with both a notification value and a parameter can emit, and uses that notification
/// value as formula parameter `#0`.
pub(crate) fn threshold_judgements<'a>(
    thresholds: &'a [ThresholdDefinition],
    input: FormulaRuntimeInput<'a>,
) -> impl Iterator<Item = ThresholdJudgement<'a>> {
    thresholds.iter().filter_map(move |threshold| {
        let notify = threshold.notify?;
        let dimension = threshold.param.as_ref()?.dimension;
        let formula = BooleanFormula::parse(&threshold.expression).ok()?;
        let params = [Some(notify)];
        let context = build_formula_context(
            &formula.variables(),
            FormulaRuntimeInput {
                params: &params,
                ..input
            },
        );
        formula
            .evaluate(&context)
            .ok()?
            .then_some(ThresholdJudgement {
                threshold,
                limit: notify,
                dimension,
            })
    })
}

/// Formats matching judgements for the existing notification consumer.
#[must_use]
pub fn threshold_notification_messages(
    thresholds: &[ThresholdDefinition],
    input: FormulaRuntimeInput<'_>,
    long_label: &str,
    short_label: &str,
) -> Vec<Vec<String>> {
    threshold_judgements(thresholds, input)
        .map(|judgement| judgement.message(long_label, short_label))
        .collect()
}

pub(crate) struct ThresholdJudgement<'a> {
    threshold: &'a ThresholdDefinition,
    limit: Decimal,
    dimension: FormulaDimension,
}

impl ThresholdJudgement<'_> {
    pub(crate) fn event(&self) -> crate::core_events::Judgement {
        crate::core_events::Judgement::Threshold {
            threshold_id: self.threshold.id.clone(),
            limit: self.limit,
            unit: self.dimension,
        }
    }

    pub(crate) fn message(&self, long_label: &str, short_label: &str) -> Vec<String> {
        vec![
            self.threshold.name.clone(),
            format!("多 {long_label}"),
            format!("空 {short_label}"),
            format!(
                "{} {}",
                self.threshold.param.as_ref().unwrap().label,
                format_dimension(self.limit, self.dimension)
            ),
        ]
    }
}

fn format_dimension(value: Decimal, dimension: FormulaDimension) -> String {
    match dimension {
        FormulaDimension::Bps => format!("{} bps", value.normalize()),
        FormulaDimension::Percent => value.checked_mul(Decimal::ONE_HUNDRED).map_or_else(
            || value.normalize().to_string(),
            |percent| format!("{}%", percent.normalize()),
        ),
        FormulaDimension::Usd => format!("${}", value.normalize()),
        FormulaDimension::Decimal | FormulaDimension::Timestamp => value.normalize().to_string(),
        FormulaDimension::Duration => format_duration(value),
    }
}

fn format_duration(value: Decimal) -> String {
    let milliseconds = value.trunc().to_string().parse::<i128>().unwrap_or(0);
    let negative = milliseconds < 0;
    let mut seconds = milliseconds.unsigned_abs() / 1_000;
    let hours = seconds / 3_600;
    seconds %= 3_600;
    let minutes = seconds / 60;
    seconds %= 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format!("{seconds}s"));
    }
    parts.truncate(2);
    format!("{}{}", if negative { "-" } else { "" }, parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{FormulaParameter, MarketFrame, PairId, TickType};
    use std::{collections::HashSet, sync::Arc};

    fn threshold(expression: &str, notify: Option<Decimal>) -> ThresholdDefinition {
        ThresholdDefinition {
            id: "spread-alert".into(),
            name: "价差提醒".into(),
            note: "测试通知阈值".into(),
            expression: expression.into(),
            param: Some(FormulaParameter {
                label: "目标价差".into(),
                dimension: FormulaDimension::Percent,
                min: None,
                max: None,
                step: None,
                default: None,
            }),
            notify,
        }
    }

    #[tokio::test]
    async fn emits_arbitern_four_line_message_only_when_threshold_matches() {
        let pair_id = PairId(17);
        let store = Arc::new(crate::TickStore::new());
        store.reset(HashSet::from([pair_id])).await;
        store
            .apply(
                MarketFrame::new(
                    pair_id,
                    None,
                    1_000,
                    0,
                    [(TickType::AskPrice, Decimal::from(100))],
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let market = store.market_snapshot(pair_id).await.unwrap();
        let thresholds = [
            threshold("long.ask_price >= #0", Some(Decimal::new(1, 2))),
            threshold("long.ask_price < #0", Some(Decimal::new(1, 2))),
            threshold("long.ask_price >= #0", None),
        ];
        let judgements: Vec<_> = threshold_judgements(
            &thresholds,
            FormulaRuntimeInput {
                now_ns: 1_000,
                now_ms: Decimal::new(1, 3),
                scale: Decimal::ONE,
                price_fx: Decimal::ONE,
                params: &[],
                long: crate::FormulaLegInput {
                    market: Some(&market),
                    position_quantity: Some(Decimal::ZERO),
                    liquidation_price: None,
                    account_liquidation_probability: None,
                },
                short: crate::FormulaLegInput {
                    market: None,
                    position_quantity: None,
                    liquidation_price: None,
                    account_liquidation_probability: None,
                },
            },
        )
        .collect();
        assert!(matches!(
            judgements[0].event(),
            crate::core_events::Judgement::Threshold { threshold_id, limit, unit: FormulaDimension::Percent }
                if threshold_id == "spread-alert" && limit == Decimal::new(1, 2)
        ));
        let messages: Vec<_> = judgements
            .iter()
            .map(|judgement| judgement.message("OKX BTC", "Binance BTC"))
            .collect();
        assert_eq!(
            messages,
            vec![vec![
                "价差提醒",
                "多 OKX BTC",
                "空 Binance BTC",
                "目标价差 1%",
            ]]
        );
    }
}
