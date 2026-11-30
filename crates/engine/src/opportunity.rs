//! Opportunity/Hedging 公式所需排序值、指标值与错误映射的确定性求值助手。
//!
//! 输入是已装配的公式运行上下文和 Strategy/Metric 公式，输出十进制指标、布尔结果或兼容错误文本；
//! 行情读取、候选发现、资源持久化、阈值通知和目标执行不属于本模块。

use crate::{FormulaLegInput, FormulaRuntimeInput, MarketSnapshot, build_formula_context};
use arb_domain::{BooleanFormula, FormulaEvaluationError, FormulaVariable, NumericFormula};
use rust_decimal::Decimal;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct OpportunityFormulaValues {
    pub sort: Option<Decimal>,
    pub metrics: Vec<Option<Decimal>>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum FormulaMetricValue {
    Number(Decimal),
    Null,
    Error(String),
}

/// Parsed `arbitern` metric expressions for Hedging list/get projections.
#[derive(Debug, Clone)]
pub struct FormulaMetrics {
    metrics: Vec<NumericFormula>,
    variables: Vec<FormulaVariable>,
}

impl FormulaMetrics {
    /// Parses every requested metric before any Hedging row is projected.
    ///
    /// # Errors
    ///
    /// Returns the first invalid numeric expression.
    pub fn parse(expressions: &[String]) -> Result<Self, arb_domain::FormulaParseError> {
        let metrics = expressions
            .iter()
            .map(|expression| NumericFormula::parse(expression))
            .collect::<Result<Vec<_>, _>>()?;
        let mut variables = metrics
            .iter()
            .flat_map(NumericFormula::variables)
            .collect::<Vec<_>>();
        variables.sort_by_key(ToString::to_string);
        variables.dedup();
        Ok(Self { metrics, variables })
    }

    #[must_use]
    pub fn evaluate(&self, input: FormulaRuntimeInput<'_>) -> Vec<FormulaMetricValue> {
        let context = build_formula_context(&self.variables, input);
        self.metrics
            .iter()
            .map(|metric| match metric.evaluate(&context) {
                Ok(Some(value)) => FormulaMetricValue::Number(value),
                Ok(None) => FormulaMetricValue::Null,
                Err(FormulaEvaluationError::MissingVariable(variable)) => {
                    FormulaMetricValue::Error(format!("缺数据：{variable}"))
                }
                Err(error) => FormulaMetricValue::Error(arbitern_evaluation_error(&error)),
            })
            .collect()
    }
}

#[must_use]
pub fn arbitern_evaluation_error(error: &FormulaEvaluationError) -> String {
    match error {
        FormulaEvaluationError::MissingVariable(variable) => format!("缺数据：{variable}"),
        FormulaEvaluationError::DivisionByZero => "除数为零".into(),
        FormulaEvaluationError::InvalidSnapGrid => "snap 网格必须为正".into(),
        FormulaEvaluationError::NonRepresentable(function) => {
            format!("{function} 结果非有限")
        }
        FormulaEvaluationError::Overflow => "数值运算溢出".into(),
    }
}

/// Parsed `arbitern` opportunity query formulas reused across every candidate combination.
#[derive(Debug, Clone)]
pub struct OpportunityFormulas {
    metrics: Vec<NumericFormula>,
    sort: NumericFormula,
    filter: Option<BooleanFormula>,
    variables: Vec<FormulaVariable>,
}

impl OpportunityFormulas {
    /// Parses all formulas before catalog enumeration so invalid queries fail as one request.
    ///
    /// # Errors
    ///
    /// Returns the first formula parse error from metrics, sort, or filter.
    pub fn parse(
        metrics: &[String],
        sort: &str,
        filter: Option<&str>,
    ) -> Result<Self, arb_domain::FormulaParseError> {
        let metrics = metrics
            .iter()
            .map(|expression| NumericFormula::parse(expression))
            .collect::<Result<Vec<_>, _>>()?;
        let sort = NumericFormula::parse(sort)?;
        let filter = filter
            .filter(|expression| !expression.trim().is_empty())
            .map(BooleanFormula::parse)
            .transpose()?;
        let mut variables = metrics
            .iter()
            .flat_map(NumericFormula::variables)
            .chain(sort.variables())
            .chain(filter.iter().flat_map(BooleanFormula::variables))
            .collect::<Vec<_>>();
        variables.sort_by_key(ToString::to_string);
        variables.dedup();
        Ok(Self {
            metrics,
            sort,
            filter,
            variables,
        })
    }

    /// Evaluates one fixed long/short combination. Filter errors and unavailable inputs reject
    /// the row; metric/sort errors become null, matching `arbitern`'s tail-sorting query behavior.
    #[must_use]
    pub fn evaluate(
        &self,
        long: Option<&MarketSnapshot>,
        short: Option<&MarketSnapshot>,
        scale: Decimal,
        now_ns: i64,
        timestamp_ms: Decimal,
    ) -> Option<OpportunityFormulaValues> {
        let context = build_formula_context(
            &self.variables,
            FormulaRuntimeInput {
                now_ns,
                now_ms: timestamp_ms,
                scale,
                price_fx: Decimal::ONE,
                params: &[],
                long: FormulaLegInput {
                    market: long,
                    position_quantity: None,
                    liquidation_price: None,
                    account_liquidation_probability: None,
                },
                short: FormulaLegInput {
                    market: short,
                    position_quantity: None,
                    liquidation_price: None,
                    account_liquidation_probability: None,
                },
            },
        );
        if self
            .filter
            .as_ref()
            .is_some_and(|filter| filter.evaluate(&context) != Ok(true))
        {
            return None;
        }
        Some(OpportunityFormulaValues {
            sort: self.sort.evaluate(&context).ok().flatten(),
            metrics: self
                .metrics
                .iter()
                .map(|metric| metric.evaluate(&context).ok().flatten())
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TickStore;
    use arb_domain::{MarketFrame, PairId, TickType};
    use std::collections::HashSet;

    async fn snapshot(pair_id: PairId, bid: i64, ask: i64) -> (TickStore, MarketSnapshot) {
        let store = TickStore::new();
        store.reset(HashSet::from([pair_id])).await;
        store
            .apply(
                MarketFrame::new(
                    pair_id,
                    None,
                    100,
                    0,
                    [
                        (TickType::BidPrice, Decimal::from(bid)),
                        (TickType::AskPrice, Decimal::from(ask)),
                    ],
                )
                .unwrap(),
            )
            .await;
        let snapshot = store.market_snapshot(pair_id).await.unwrap();
        (store, snapshot)
    }

    #[tokio::test]
    async fn evaluates_metrics_sort_filter_and_short_scaling() {
        let (_long_store, long) = snapshot(PairId(1), 99, 100).await;
        let (_short_store, short) = snapshot(PairId(2), 51, 52).await;
        let formulas = OpportunityFormulas::parse(
            &["short.bid_price - long.ask_price".into()],
            "short.bid_price - long.ask_price",
            Some("short.bid_price > long.ask_price"),
        )
        .unwrap();
        let values = formulas
            .evaluate(
                Some(&long),
                Some(&short),
                Decimal::from(2_u32),
                100,
                Decimal::ZERO,
            )
            .unwrap();
        assert_eq!(values.sort, Some(Decimal::from(2_u32)));
        assert_eq!(values.metrics, vec![Some(Decimal::from(2_u32))]);
    }

    #[tokio::test]
    async fn missing_filter_data_rejects_but_missing_metric_data_is_null() {
        let (_long_store, long) = snapshot(PairId(1), 99, 100).await;
        let formulas =
            OpportunityFormulas::parse(&["long.mark_price".into()], "long.mark_price", None)
                .unwrap();
        let values = formulas
            .evaluate(Some(&long), None, Decimal::ONE, 100, Decimal::ZERO)
            .unwrap();
        assert_eq!(values.sort, None);
        assert_eq!(values.metrics, vec![None]);

        let filtered = OpportunityFormulas::parse(
            &[],
            "long.bid_price",
            Some("short.bid_price > long.bid_price"),
        )
        .unwrap();
        assert!(
            filtered
                .evaluate(Some(&long), None, Decimal::ONE, 100, Decimal::ZERO)
                .is_none()
        );
    }

    #[tokio::test]
    async fn hedging_metrics_preserve_arbitern_number_null_and_error_strings() {
        let (_store, long) = snapshot(PairId(1), 99, 100).await;
        let metrics = FormulaMetrics::parse(&[
            "long.bid_price".into(),
            "long.ask_price / 0".into(),
            "short.bid_price".into(),
            "null".into(),
        ])
        .unwrap();
        assert_eq!(
            metrics.evaluate(FormulaRuntimeInput {
                now_ns: 3_600_000_000_000,
                now_ms: Decimal::ZERO,
                scale: Decimal::ONE,
                price_fx: Decimal::ONE,
                params: &[],
                long: FormulaLegInput {
                    market: Some(&long),
                    position_quantity: Some(Decimal::ZERO),
                    liquidation_price: None,
                    account_liquidation_probability: None,
                },
                short: FormulaLegInput {
                    market: None,
                    position_quantity: None,
                    liquidation_price: None,
                    account_liquidation_probability: None,
                },
            }),
            vec![
                FormulaMetricValue::Number(Decimal::from(99)),
                FormulaMetricValue::Error("除数为零".into()),
                FormulaMetricValue::Error("缺数据：short.bid_price".into()),
                FormulaMetricValue::Null,
            ]
        );
    }
}
