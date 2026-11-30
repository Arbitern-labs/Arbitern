//! `arbitern` 数值/布尔公式的 AST、解析、维度检查与确定性求值。
//!
//! 本模块接收公式文本或结构化公式及显式 `FormulaContext`，输出十进制数值、布尔结果或诊断错误；
//! 行情与账户数据采集、变量上下文装配、调度、通知和下单不属于本模块。

use crate::TickType;
use rust_decimal::{Decimal, MathematicalOps, RoundingStrategy};
use std::{collections::HashMap, fmt, str::FromStr};
use thiserror::Error;

pub const MAX_FORMULA_PARAMS: usize = 10;

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub enum FormulaSide {
    Long,
    Short,
}

impl FormulaSide {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Long => "long",
            Self::Short => "short",
        }
    }
}

#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub enum PositionField {
    Quantity,
    Notional,
    LiquidationRisk,
}

impl PositionField {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Quantity => "quantity",
            Self::Notional => "notional",
            Self::LiquidationRisk => "liq_risk",
        }
    }
}

/// One `arbitern`-compatible expression input.
///
/// Market inputs intentionally contain only the 15 ticker categories exposed by `arbitern` 0.0.80's
/// expression schema. `AskSize`, `BidSize`, and margin interest rates remain valid domain ticks,
/// but are not formula variables.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub enum FormulaVariable {
    Ticker {
        side: FormulaSide,
        tick: TickType,
    },
    Position {
        side: FormulaSide,
        field: PositionField,
    },
    TimeNow,
    Param(usize),
}

impl fmt::Display for FormulaVariable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ticker { side, tick } => {
                write!(formatter, "{}.{}", side.as_str(), formula_tick_name(*tick))
            }
            Self::Position { side, field } => {
                write!(formatter, "{}.{}", side.as_str(), field.as_str())
            }
            Self::TimeNow => formatter.write_str("time.now"),
            Self::Param(index) => write!(formatter, "#{index}"),
        }
    }
}

impl FormulaVariable {
    /// Parses one standalone `arbitern` variable reference used as an evaluation override key.
    ///
    /// # Errors
    ///
    /// Returns a positioned formula error when the source is not exactly one variable.
    pub fn parse_reference(source: &str) -> Result<Self, FormulaParseError> {
        match Parser::parse(source)? {
            Expression::Variable(variable) => Ok(variable),
            _ => Err(FormulaParseError::new(
                0,
                "override key must be one formula variable",
            )),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FormulaContext {
    values: HashMap<FormulaVariable, Option<Decimal>>,
}

impl FormulaContext {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, variable: FormulaVariable, value: Option<Decimal>) {
        self.values.insert(variable, value);
    }

    #[must_use]
    pub fn with(mut self, variable: FormulaVariable, value: Option<Decimal>) -> Self {
        self.insert(variable, value);
        self
    }

    /// Returns one hydrated variable while preserving missing versus explicit null.
    ///
    /// # Errors
    ///
    /// Returns [`FormulaEvaluationError::MissingVariable`] when the variable has no slot.
    pub fn value(
        &self,
        variable: FormulaVariable,
    ) -> Result<Option<Decimal>, FormulaEvaluationError> {
        self.values
            .get(&variable)
            .copied()
            .ok_or(FormulaEvaluationError::MissingVariable(variable))
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct NumericFormula {
    expression: Expression,
}

impl NumericFormula {
    /// Parses a `arbitern` 0.0.80 numeric expression and validates all operand types and arities.
    ///
    /// # Errors
    ///
    /// Returns a positioned syntax error for malformed input or when the root is boolean.
    pub fn parse(source: &str) -> Result<Self, FormulaParseError> {
        let expression = Parser::parse(source)?;
        require_type(&expression, FormulaType::Numeric)?;
        Ok(Self { expression })
    }

    /// Evaluates the expression with nullable numeric inputs.
    ///
    /// # Errors
    ///
    /// Returns a controlled error for unavailable variables, decimal overflow, division by zero,
    /// invalid snap grids, or non-representable mathematical results.
    pub fn evaluate(
        &self,
        context: &FormulaContext,
    ) -> Result<Option<Decimal>, FormulaEvaluationError> {
        match evaluate(&self.expression, context)? {
            FormulaValue::Numeric(value) => Ok(value),
            FormulaValue::Boolean(_) => unreachable!("numeric root is checked during parsing"),
        }
    }

    #[must_use]
    pub fn variables(&self) -> Vec<FormulaVariable> {
        let mut variables = Vec::new();
        collect_variables(&self.expression, &mut variables);
        deduplicate_variables(&mut variables);
        variables
    }

    /// Renders the canonical expression with every variable replaced by its current value.
    ///
    /// `arbitern` stores this substituted expression on each Adjustment so the audit trail preserves the
    /// exact inputs which produced a target, rather than only the mutable strategy source.
    ///
    /// # Errors
    ///
    /// Returns [`FormulaEvaluationError::MissingVariable`] when the context has no slot for a
    /// referenced variable. Explicitly unavailable concepts are rendered as `null`.
    pub fn substituted_expression(
        &self,
        context: &FormulaContext,
    ) -> Result<String, FormulaEvaluationError> {
        let expression = substitute_variables(&self.expression, context)?;
        Ok(format_expression(&expression, 0, false))
    }
}

impl fmt::Display for NumericFormula {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&format_expression(&self.expression, 0, false))
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct BooleanFormula {
    expression: Expression,
}

impl BooleanFormula {
    /// Parses a `arbitern` 0.0.80 boolean expression and validates all operand types and arities.
    ///
    /// # Errors
    ///
    /// Returns a positioned syntax error for malformed input or when the root is numeric.
    pub fn parse(source: &str) -> Result<Self, FormulaParseError> {
        let expression = Parser::parse(source)?;
        require_type(&expression, FormulaType::Boolean)?;
        Ok(Self { expression })
    }

    /// Evaluates the boolean formula.
    ///
    /// # Errors
    ///
    /// Propagates controlled numeric evaluation failures from either operand. As in `arbitern` 0.0.80,
    /// `&&` and `||` evaluate both sides rather than short-circuiting.
    pub fn evaluate(&self, context: &FormulaContext) -> Result<bool, FormulaEvaluationError> {
        match evaluate(&self.expression, context)? {
            FormulaValue::Boolean(value) => Ok(value),
            FormulaValue::Numeric(_) => unreachable!("boolean root is checked during parsing"),
        }
    }

    #[must_use]
    pub fn variables(&self) -> Vec<FormulaVariable> {
        let mut variables = Vec::new();
        collect_variables(&self.expression, &mut variables);
        deduplicate_variables(&mut variables);
        variables
    }
}

impl fmt::Display for BooleanFormula {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&format_expression(&self.expression, 0, false))
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Error)]
#[error("formula parse error at byte {position}: {message}")]
pub struct FormulaParseError {
    pub position: usize,
    pub message: String,
}

impl FormulaParseError {
    fn new(position: usize, message: impl Into<String>) -> Self {
        Self {
            position,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Error)]
pub enum FormulaEvaluationError {
    #[error("formula input {0} is unavailable")]
    MissingVariable(FormulaVariable),
    #[error("formula divisor is zero")]
    DivisionByZero,
    #[error("snap grid must be positive")]
    InvalidSnapGrid,
    #[error("{0} result is not representable as a decimal")]
    NonRepresentable(&'static str),
    #[error("decimal arithmetic overflow")]
    Overflow,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum FormulaType {
    Numeric,
    Boolean,
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum Expression {
    Number(Decimal),
    Null,
    Variable(FormulaVariable),
    Unary {
        operator: UnaryOperator,
        operand: Box<Self>,
    },
    Binary {
        left: Box<Self>,
        operator: BinaryOperator,
        right: Box<Self>,
    },
    Conditional {
        condition: Box<Self>,
        when_true: Box<Self>,
        when_false: Box<Self>,
    },
    Function {
        function: FormulaFunction,
        arguments: Vec<Self>,
    },
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum UnaryOperator {
    Negate,
    Not,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum BinaryOperator {
    Add,
    Subtract,
    Multiply,
    Divide,
    Coalesce,
    Greater,
    GreaterOrEqual,
    Equal,
    NotEqual,
    LessOrEqual,
    Less,
    And,
    Or,
}

impl BinaryOperator {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Subtract => "-",
            Self::Multiply => "*",
            Self::Divide => "/",
            Self::Coalesce => "??",
            Self::Greater => ">",
            Self::GreaterOrEqual => ">=",
            Self::Equal => "==",
            Self::NotEqual => "!=",
            Self::LessOrEqual => "<=",
            Self::Less => "<",
            Self::And => "&&",
            Self::Or => "||",
        }
    }

    const fn precedence(self) -> u8 {
        match self {
            Self::Coalesce => 2,
            Self::Or => 3,
            Self::And => 4,
            Self::Greater
            | Self::GreaterOrEqual
            | Self::Equal
            | Self::NotEqual
            | Self::LessOrEqual
            | Self::Less => 5,
            Self::Add | Self::Subtract => 6,
            Self::Multiply | Self::Divide => 7,
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum FormulaFunction {
    Abs,
    Min,
    Max,
    Snap,
    Sign,
    Sqrt,
    Pow,
    Exp,
    Log,
}

impl FormulaFunction {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "abs" => Some(Self::Abs),
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            "snap" => Some(Self::Snap),
            "sign" => Some(Self::Sign),
            "sqrt" => Some(Self::Sqrt),
            "pow" => Some(Self::Pow),
            "exp" => Some(Self::Exp),
            "log" => Some(Self::Log),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Abs => "abs",
            Self::Min => "min",
            Self::Max => "max",
            Self::Snap => "snap",
            Self::Sign => "sign",
            Self::Sqrt => "sqrt",
            Self::Pow => "pow",
            Self::Exp => "exp",
            Self::Log => "log",
        }
    }

    const fn arity(self) -> usize {
        match self {
            Self::Abs | Self::Sign | Self::Sqrt | Self::Exp | Self::Log => 1,
            Self::Min | Self::Max | Self::Snap | Self::Pow => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum FormulaValue {
    Numeric(Option<Decimal>),
    Boolean(bool),
}

fn substitute_variables(
    expression: &Expression,
    context: &FormulaContext,
) -> Result<Expression, FormulaEvaluationError> {
    match expression {
        Expression::Number(value) => Ok(Expression::Number(*value)),
        Expression::Null => Ok(Expression::Null),
        Expression::Variable(variable) => Ok(match context.value(*variable)? {
            Some(value) => Expression::Number(value),
            None => Expression::Null,
        }),
        Expression::Unary { operator, operand } => Ok(Expression::Unary {
            operator: *operator,
            operand: Box::new(substitute_variables(operand, context)?),
        }),
        Expression::Binary {
            left,
            operator,
            right,
        } => Ok(Expression::Binary {
            left: Box::new(substitute_variables(left, context)?),
            operator: *operator,
            right: Box::new(substitute_variables(right, context)?),
        }),
        Expression::Conditional {
            condition,
            when_true,
            when_false,
        } => Ok(Expression::Conditional {
            condition: Box::new(substitute_variables(condition, context)?),
            when_true: Box::new(substitute_variables(when_true, context)?),
            when_false: Box::new(substitute_variables(when_false, context)?),
        }),
        Expression::Function {
            function,
            arguments,
        } => Ok(Expression::Function {
            function: *function,
            arguments: arguments
                .iter()
                .map(|argument| substitute_variables(argument, context))
                .collect::<Result<_, _>>()?,
        }),
    }
}

fn require_type(expression: &Expression, expected: FormulaType) -> Result<(), FormulaParseError> {
    let actual = expression_type(expression)?;
    if actual != expected {
        return Err(FormulaParseError::new(
            0,
            match expected {
                FormulaType::Numeric => "entire expression must be numeric",
                FormulaType::Boolean => "entire expression must be boolean",
            },
        ));
    }
    Ok(())
}

fn expression_type(expression: &Expression) -> Result<FormulaType, FormulaParseError> {
    match expression {
        Expression::Number(_) | Expression::Null | Expression::Variable(_) => {
            Ok(FormulaType::Numeric)
        }
        Expression::Unary { operator, operand } => {
            let expected = match operator {
                UnaryOperator::Negate => FormulaType::Numeric,
                UnaryOperator::Not => FormulaType::Boolean,
            };
            ensure_operand_type(operand, expected)?;
            Ok(expected)
        }
        Expression::Binary {
            left,
            operator,
            right,
        } => {
            let (operand_type, result_type) = match operator {
                BinaryOperator::Add
                | BinaryOperator::Subtract
                | BinaryOperator::Multiply
                | BinaryOperator::Divide
                | BinaryOperator::Coalesce => (FormulaType::Numeric, FormulaType::Numeric),
                BinaryOperator::Greater
                | BinaryOperator::GreaterOrEqual
                | BinaryOperator::Equal
                | BinaryOperator::NotEqual
                | BinaryOperator::LessOrEqual
                | BinaryOperator::Less => (FormulaType::Numeric, FormulaType::Boolean),
                BinaryOperator::And | BinaryOperator::Or => {
                    (FormulaType::Boolean, FormulaType::Boolean)
                }
            };
            ensure_operand_type(left, operand_type)?;
            ensure_operand_type(right, operand_type)?;
            Ok(result_type)
        }
        Expression::Conditional {
            condition,
            when_true,
            when_false,
        } => {
            ensure_operand_type(condition, FormulaType::Boolean)?;
            ensure_operand_type(when_true, FormulaType::Numeric)?;
            ensure_operand_type(when_false, FormulaType::Numeric)?;
            Ok(FormulaType::Numeric)
        }
        Expression::Function { arguments, .. } => {
            for argument in arguments {
                ensure_operand_type(argument, FormulaType::Numeric)?;
            }
            Ok(FormulaType::Numeric)
        }
    }
}

fn ensure_operand_type(
    expression: &Expression,
    expected: FormulaType,
) -> Result<(), FormulaParseError> {
    if expression_type(expression)? != expected {
        return Err(FormulaParseError::new(
            0,
            match expected {
                FormulaType::Numeric => "operator operand must be numeric",
                FormulaType::Boolean => "operator operand must be boolean",
            },
        ));
    }
    Ok(())
}

fn evaluate(
    expression: &Expression,
    context: &FormulaContext,
) -> Result<FormulaValue, FormulaEvaluationError> {
    match expression {
        Expression::Number(value) => Ok(FormulaValue::Numeric(Some(*value))),
        Expression::Null => Ok(FormulaValue::Numeric(None)),
        Expression::Variable(variable) => Ok(FormulaValue::Numeric(context.value(*variable)?)),
        Expression::Unary { operator, operand } => match operator {
            UnaryOperator::Negate => Ok(FormulaValue::Numeric(
                numeric(evaluate(operand, context)?)
                    .map(|value| {
                        Decimal::ZERO
                            .checked_sub(value)
                            .ok_or(FormulaEvaluationError::Overflow)
                    })
                    .transpose()?,
            )),
            UnaryOperator::Not => Ok(FormulaValue::Boolean(!boolean(evaluate(operand, context)?))),
        },
        Expression::Binary {
            left,
            operator,
            right,
        } => evaluate_binary(left, *operator, right, context),
        Expression::Conditional {
            condition,
            when_true,
            when_false,
        } => {
            if boolean(evaluate(condition, context)?) {
                evaluate(when_true, context)
            } else {
                evaluate(when_false, context)
            }
        }
        Expression::Function {
            function,
            arguments,
        } => evaluate_function(*function, arguments, context),
    }
}

fn evaluate_binary(
    left: &Expression,
    operator: BinaryOperator,
    right: &Expression,
    context: &FormulaContext,
) -> Result<FormulaValue, FormulaEvaluationError> {
    if operator == BinaryOperator::Coalesce {
        let left = numeric(evaluate(left, context)?);
        return match left {
            Some(value) => Ok(FormulaValue::Numeric(Some(value))),
            None => evaluate(right, context),
        };
    }

    if matches!(operator, BinaryOperator::And | BinaryOperator::Or) {
        // arbitern deliberately evaluates both logical operands before combining them.
        let left = boolean(evaluate(left, context)?);
        let right = boolean(evaluate(right, context)?);
        return Ok(FormulaValue::Boolean(match operator {
            BinaryOperator::And => left && right,
            BinaryOperator::Or => left || right,
            _ => unreachable!(),
        }));
    }

    let left = numeric(evaluate(left, context)?);
    let right = numeric(evaluate(right, context)?);
    match operator {
        BinaryOperator::Add
        | BinaryOperator::Subtract
        | BinaryOperator::Multiply
        | BinaryOperator::Divide => evaluate_arithmetic(left, operator, right),
        BinaryOperator::Greater
        | BinaryOperator::GreaterOrEqual
        | BinaryOperator::Equal
        | BinaryOperator::NotEqual
        | BinaryOperator::LessOrEqual
        | BinaryOperator::Less => Ok(FormulaValue::Boolean(compare(left, operator, right))),
        BinaryOperator::Coalesce | BinaryOperator::And | BinaryOperator::Or => unreachable!(),
    }
}

fn evaluate_arithmetic(
    left: Option<Decimal>,
    operator: BinaryOperator,
    right: Option<Decimal>,
) -> Result<FormulaValue, FormulaEvaluationError> {
    let (Some(left), Some(right)) = (left, right) else {
        return Ok(FormulaValue::Numeric(None));
    };
    let value = match operator {
        BinaryOperator::Add => left.checked_add(right),
        BinaryOperator::Subtract => left.checked_sub(right),
        BinaryOperator::Multiply => left.checked_mul(right),
        BinaryOperator::Divide => {
            if right.is_zero() {
                return Err(FormulaEvaluationError::DivisionByZero);
            }
            left.checked_div(right)
        }
        _ => unreachable!(),
    }
    .ok_or(FormulaEvaluationError::Overflow)?;
    Ok(FormulaValue::Numeric(Some(value)))
}

fn compare(left: Option<Decimal>, operator: BinaryOperator, right: Option<Decimal>) -> bool {
    match operator {
        BinaryOperator::Equal => left == right,
        BinaryOperator::NotEqual => left != right,
        BinaryOperator::Greater => left.zip(right).is_some_and(|(left, right)| left > right),
        BinaryOperator::GreaterOrEqual => {
            left.zip(right).is_some_and(|(left, right)| left >= right)
        }
        BinaryOperator::LessOrEqual => left.zip(right).is_some_and(|(left, right)| left <= right),
        BinaryOperator::Less => left.zip(right).is_some_and(|(left, right)| left < right),
        _ => unreachable!(),
    }
}

fn evaluate_function(
    function: FormulaFunction,
    arguments: &[Expression],
    context: &FormulaContext,
) -> Result<FormulaValue, FormulaEvaluationError> {
    let first = numeric(evaluate(&arguments[0], context)?);
    match function {
        FormulaFunction::Abs => unary_math(first, |value| {
            if value.is_sign_negative() {
                Decimal::ZERO.checked_sub(value)
            } else {
                Some(value)
            }
        }),
        FormulaFunction::Sign => Ok(FormulaValue::Numeric(first.map(|value| {
            if value.is_zero() {
                Decimal::ZERO
            } else if value.is_sign_negative() {
                Decimal::NEGATIVE_ONE
            } else {
                Decimal::ONE
            }
        }))),
        FormulaFunction::Sqrt => unary_optional_math(first, "sqrt", Decimal::sqrt),
        FormulaFunction::Exp => unary_optional_math(first, "exp", Decimal::checked_exp),
        FormulaFunction::Log => unary_optional_math(first, "log", Decimal::checked_ln),
        FormulaFunction::Min
        | FormulaFunction::Max
        | FormulaFunction::Snap
        | FormulaFunction::Pow => {
            let second = numeric(evaluate(&arguments[1], context)?);
            let (Some(first), Some(second)) = (first, second) else {
                return Ok(FormulaValue::Numeric(None));
            };
            let value = match function {
                FormulaFunction::Min => first.min(second),
                FormulaFunction::Max => first.max(second),
                FormulaFunction::Snap => {
                    if second <= Decimal::ZERO {
                        return Err(FormulaEvaluationError::InvalidSnapGrid);
                    }
                    first
                        .checked_div(second)
                        .ok_or(FormulaEvaluationError::Overflow)?
                        .round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)
                        .checked_mul(second)
                        .ok_or(FormulaEvaluationError::Overflow)?
                }
                FormulaFunction::Pow => first
                    .checked_powd(second)
                    .ok_or(FormulaEvaluationError::NonRepresentable("pow"))?,
                _ => unreachable!(),
            };
            Ok(FormulaValue::Numeric(Some(value)))
        }
    }
}

fn unary_math(
    value: Option<Decimal>,
    operation: impl FnOnce(Decimal) -> Option<Decimal>,
) -> Result<FormulaValue, FormulaEvaluationError> {
    Ok(FormulaValue::Numeric(
        value
            .map(|value| operation(value).ok_or(FormulaEvaluationError::Overflow))
            .transpose()?,
    ))
}

fn unary_optional_math(
    value: Option<Decimal>,
    name: &'static str,
    operation: impl FnOnce(&Decimal) -> Option<Decimal>,
) -> Result<FormulaValue, FormulaEvaluationError> {
    Ok(FormulaValue::Numeric(
        value
            .map(|value| operation(&value).ok_or(FormulaEvaluationError::NonRepresentable(name)))
            .transpose()?,
    ))
}

fn numeric(value: FormulaValue) -> Option<Decimal> {
    match value {
        FormulaValue::Numeric(value) => value,
        FormulaValue::Boolean(_) => unreachable!("operand types are checked during parsing"),
    }
}

fn boolean(value: FormulaValue) -> bool {
    match value {
        FormulaValue::Boolean(value) => value,
        FormulaValue::Numeric(_) => unreachable!("operand types are checked during parsing"),
    }
}

fn collect_variables(expression: &Expression, variables: &mut Vec<FormulaVariable>) {
    match expression {
        Expression::Variable(variable) => variables.push(*variable),
        Expression::Unary { operand, .. } => collect_variables(operand, variables),
        Expression::Binary { left, right, .. } => {
            collect_variables(left, variables);
            collect_variables(right, variables);
        }
        Expression::Conditional {
            condition,
            when_true,
            when_false,
        } => {
            collect_variables(condition, variables);
            collect_variables(when_true, variables);
            collect_variables(when_false, variables);
        }
        Expression::Function { arguments, .. } => {
            for argument in arguments {
                collect_variables(argument, variables);
            }
        }
        Expression::Number(_) | Expression::Null => {}
    }
}

fn deduplicate_variables(variables: &mut Vec<FormulaVariable>) {
    let mut seen = Vec::with_capacity(variables.len());
    variables.retain(|variable| {
        if seen.contains(variable) {
            false
        } else {
            seen.push(*variable);
            true
        }
    });
}

fn format_expression(expression: &Expression, parent_precedence: u8, right_child: bool) -> String {
    let (text, precedence) = match expression {
        Expression::Number(value) => (value.normalize().to_string(), 9),
        Expression::Null => ("null".into(), 9),
        Expression::Variable(variable) => (variable.to_string(), 9),
        Expression::Unary { operator, operand } => {
            let marker = match operator {
                UnaryOperator::Negate => "-",
                UnaryOperator::Not => "!",
            };
            let operand_text = format_expression(operand, 8, true);
            (format!("{marker}{operand_text}"), 8)
        }
        Expression::Binary {
            left,
            operator,
            right,
        } => {
            let precedence = operator.precedence();
            let left = format_expression(left, precedence, false);
            let right = format_expression(right, precedence, true);
            (format!("{left} {} {right}", operator.as_str()), precedence)
        }
        Expression::Conditional {
            condition,
            when_true,
            when_false,
        } => (
            format!(
                "{} ? {} : {}",
                format_expression(condition, 1, false),
                format_expression(when_true, 1, false),
                format_expression(when_false, 1, true)
            ),
            1,
        ),
        Expression::Function {
            function,
            arguments,
        } => (
            format!(
                "{}({})",
                function.as_str(),
                arguments
                    .iter()
                    .map(|argument| format_expression(argument, 0, false))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            9,
        ),
    };
    if precedence < parent_precedence || (right_child && precedence == parent_precedence) {
        format!("({text})")
    } else {
        text
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum TokenKind {
    Number(Decimal),
    Ident(String),
    Param(usize),
    Operator(&'static str),
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct Token {
    kind: TokenKind,
    position: usize,
}

struct Lexer<'a> {
    source: &'a str,
    position: usize,
}

impl<'a> Lexer<'a> {
    fn tokenize(source: &'a str) -> Result<Vec<Token>, FormulaParseError> {
        let mut lexer = Self {
            source,
            position: 0,
        };
        let mut tokens = Vec::new();
        while lexer.position < source.len() {
            let byte = source.as_bytes()[lexer.position];
            if byte.is_ascii_whitespace() {
                lexer.position += 1;
            } else if byte.is_ascii_digit() {
                tokens.push(lexer.number()?);
            } else if byte.is_ascii_lowercase() || byte == b'_' {
                tokens.push(lexer.ident());
            } else if byte == b'#' {
                tokens.push(lexer.param()?);
            } else {
                tokens.push(lexer.operator()?);
            }
        }
        Ok(tokens)
    }

    fn number(&mut self) -> Result<Token, FormulaParseError> {
        let start = self.position;
        self.consume_digits();
        if self.peek() == Some(b'.') {
            self.position += 1;
            if !self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                return Err(FormulaParseError::new(
                    self.position,
                    "fractional part requires a digit",
                ));
            }
            self.consume_digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.position += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.position += 1;
            }
            if !self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                return Err(FormulaParseError::new(
                    self.position,
                    "scientific exponent requires a digit",
                ));
            }
            self.consume_digits();
        }
        let literal = &self.source[start..self.position];
        let value = Decimal::from_scientific(literal)
            .or_else(|_| Decimal::from_str(literal))
            .map_err(|_| FormulaParseError::new(start, "number is outside decimal range"))?;
        Ok(Token {
            kind: TokenKind::Number(value),
            position: start,
        })
    }

    fn ident(&mut self) -> Token {
        let start = self.position;
        self.position += 1;
        while self
            .peek()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            self.position += 1;
        }
        Token {
            kind: TokenKind::Ident(self.source[start..self.position].to_owned()),
            position: start,
        }
    }

    fn param(&mut self) -> Result<Token, FormulaParseError> {
        let start = self.position;
        self.position += 1;
        let digits = self.position;
        self.consume_digits();
        if digits == self.position
            || (self.position - digits > 1 && self.source.as_bytes()[digits] == b'0')
        {
            return Err(FormulaParseError::new(
                start,
                "parameter index must be #0 or a positive integer without leading zeros",
            ));
        }
        let index = self.source[digits..self.position]
            .parse::<usize>()
            .map_err(|_| FormulaParseError::new(start, "parameter index is too large"))?;
        if index >= MAX_FORMULA_PARAMS {
            return Err(FormulaParseError::new(
                start,
                format!("at most {MAX_FORMULA_PARAMS} parameters are supported"),
            ));
        }
        Ok(Token {
            kind: TokenKind::Param(index),
            position: start,
        })
    }

    fn operator(&mut self) -> Result<Token, FormulaParseError> {
        let start = self.position;
        let rest = &self.source[start..];
        let operator = ["&&", "||", ">=", "<=", "==", "!=", "??"]
            .into_iter()
            .find(|operator| rest.starts_with(operator))
            .or_else(|| {
                [
                    ">", "<", "+", "-", "*", "/", "!", "?", ":", "(", ")", ".", ",",
                ]
                .into_iter()
                .find(|operator| rest.starts_with(operator))
            })
            .ok_or_else(|| {
                FormulaParseError::new(
                    start,
                    format!("unrecognized character: {:?}", rest.chars().next()),
                )
            })?;
        self.position += operator.len();
        Ok(Token {
            kind: TokenKind::Operator(operator),
            position: start,
        })
    }

    fn consume_digits(&mut self) {
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.position += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.source.as_bytes().get(self.position).copied()
    }
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
    end: usize,
}

impl Parser {
    fn parse(source: &str) -> Result<Expression, FormulaParseError> {
        let tokens = Lexer::tokenize(source)?;
        if tokens.is_empty() {
            return Err(FormulaParseError::new(0, "expression is empty"));
        }
        let mut parser = Self {
            tokens,
            position: 0,
            end: source.len(),
        };
        let expression = parser.conditional()?;
        if let Some(token) = parser.peek() {
            return Err(FormulaParseError::new(
                token.position,
                "unexpected trailing input",
            ));
        }
        expression_type(&expression)?;
        Ok(expression)
    }

    fn conditional(&mut self) -> Result<Expression, FormulaParseError> {
        let condition = self.coalesce()?;
        if !self.consume_operator("?") {
            return Ok(condition);
        }
        let when_true = self.conditional()?;
        self.expect_operator(":", "conditional expression requires ':'")?;
        let when_false = self.conditional()?;
        Ok(Expression::Conditional {
            condition: Box::new(condition),
            when_true: Box::new(when_true),
            when_false: Box::new(when_false),
        })
    }

    fn coalesce(&mut self) -> Result<Expression, FormulaParseError> {
        let mut expression = self.logical_or()?;
        while self.consume_operator("??") {
            expression = Expression::Binary {
                left: Box::new(expression),
                operator: BinaryOperator::Coalesce,
                right: Box::new(self.logical_or()?),
            };
        }
        Ok(expression)
    }

    fn logical_or(&mut self) -> Result<Expression, FormulaParseError> {
        let mut expression = self.logical_and()?;
        while self.consume_operator("||") {
            expression = Expression::Binary {
                left: Box::new(expression),
                operator: BinaryOperator::Or,
                right: Box::new(self.logical_and()?),
            };
        }
        Ok(expression)
    }

    fn logical_and(&mut self) -> Result<Expression, FormulaParseError> {
        let mut expression = self.comparison()?;
        while self.consume_operator("&&") {
            expression = Expression::Binary {
                left: Box::new(expression),
                operator: BinaryOperator::And,
                right: Box::new(self.comparison()?),
            };
        }
        Ok(expression)
    }

    fn comparison(&mut self) -> Result<Expression, FormulaParseError> {
        let left = self.additive()?;
        let Some(operator) = self.consume_comparison() else {
            return Ok(left);
        };
        Ok(Expression::Binary {
            left: Box::new(left),
            operator,
            right: Box::new(self.additive()?),
        })
    }

    fn additive(&mut self) -> Result<Expression, FormulaParseError> {
        let mut expression = self.multiplicative()?;
        loop {
            let operator = if self.consume_operator("+") {
                BinaryOperator::Add
            } else if self.consume_operator("-") {
                BinaryOperator::Subtract
            } else {
                break;
            };
            expression = Expression::Binary {
                left: Box::new(expression),
                operator,
                right: Box::new(self.multiplicative()?),
            };
        }
        Ok(expression)
    }

    fn multiplicative(&mut self) -> Result<Expression, FormulaParseError> {
        let mut expression = self.unary()?;
        loop {
            let operator = if self.consume_operator("*") {
                BinaryOperator::Multiply
            } else if self.consume_operator("/") {
                BinaryOperator::Divide
            } else {
                break;
            };
            expression = Expression::Binary {
                left: Box::new(expression),
                operator,
                right: Box::new(self.unary()?),
            };
        }
        Ok(expression)
    }

    fn unary(&mut self) -> Result<Expression, FormulaParseError> {
        if self.consume_operator("-") {
            return Ok(Expression::Unary {
                operator: UnaryOperator::Negate,
                operand: Box::new(self.unary()?),
            });
        }
        if self.consume_operator("!") {
            return Ok(Expression::Unary {
                operator: UnaryOperator::Not,
                operand: Box::new(self.unary()?),
            });
        }
        self.atom()
    }

    fn atom(&mut self) -> Result<Expression, FormulaParseError> {
        let token = self
            .next()
            .ok_or_else(|| FormulaParseError::new(self.end, "expression is incomplete"))?;
        match token.kind {
            TokenKind::Number(value) => Ok(Expression::Number(value)),
            TokenKind::Param(index) => Ok(Expression::Variable(FormulaVariable::Param(index))),
            TokenKind::Ident(name) => self.ident_atom(&name, token.position),
            TokenKind::Operator("(") => {
                let expression = self.conditional()?;
                self.expect_operator(")", "parenthesis is not closed")?;
                Ok(expression)
            }
            TokenKind::Operator(operator) => Err(FormulaParseError::new(
                token.position,
                format!("unexpected operator '{operator}'"),
            )),
        }
    }

    fn ident_atom(&mut self, name: &str, position: usize) -> Result<Expression, FormulaParseError> {
        if name == "null" {
            return Ok(Expression::Null);
        }
        if name == "long" || name == "short" {
            self.expect_operator(".", "leg variable requires '.'")?;
            let field = self.expect_ident("leg variable name is missing")?;
            let side = if name == "long" {
                FormulaSide::Long
            } else {
                FormulaSide::Short
            };
            return parse_leg_variable(side, &field)
                .map(Expression::Variable)
                .ok_or_else(|| {
                    FormulaParseError::new(position, format!("unknown variable {name}.{field}"))
                });
        }
        if name == "time" {
            self.expect_operator(".", "time variable requires '.'")?;
            let field = self.expect_ident("time variable name is missing")?;
            return if field == "now" {
                Ok(Expression::Variable(FormulaVariable::TimeNow))
            } else {
                Err(FormulaParseError::new(
                    position,
                    format!("unknown variable time.{field}"),
                ))
            };
        }
        let Some(function) = FormulaFunction::from_name(name) else {
            return Err(FormulaParseError::new(
                position,
                format!("unknown identifier '{name}'"),
            ));
        };
        self.expect_operator("(", "function call requires '('")?;
        let mut arguments = Vec::new();
        if !self.at_operator(")") {
            arguments.push(self.conditional()?);
            while self.consume_operator(",") {
                arguments.push(self.conditional()?);
            }
        }
        self.expect_operator(")", "function call is not closed")?;
        if arguments.len() != function.arity() {
            return Err(FormulaParseError::new(
                position,
                format!(
                    "{} expects {} argument(s), got {}",
                    function.as_str(),
                    function.arity(),
                    arguments.len()
                ),
            ));
        }
        Ok(Expression::Function {
            function,
            arguments,
        })
    }

    fn consume_comparison(&mut self) -> Option<BinaryOperator> {
        [
            (">=", BinaryOperator::GreaterOrEqual),
            ("<=", BinaryOperator::LessOrEqual),
            ("==", BinaryOperator::Equal),
            ("!=", BinaryOperator::NotEqual),
            (">", BinaryOperator::Greater),
            ("<", BinaryOperator::Less),
        ]
        .into_iter()
        .find_map(|(text, operator)| self.consume_operator(text).then_some(operator))
    }

    fn expect_ident(&mut self, message: &str) -> Result<String, FormulaParseError> {
        let token = self
            .next()
            .ok_or_else(|| FormulaParseError::new(self.end, message))?;
        match token.kind {
            TokenKind::Ident(value) => Ok(value),
            _ => Err(FormulaParseError::new(token.position, message)),
        }
    }

    fn expect_operator(
        &mut self,
        operator: &'static str,
        message: &str,
    ) -> Result<(), FormulaParseError> {
        if self.consume_operator(operator) {
            Ok(())
        } else {
            Err(FormulaParseError::new(
                self.peek().map_or(self.end, |token| token.position),
                message,
            ))
        }
    }

    fn at_operator(&self, operator: &str) -> bool {
        matches!(self.peek(), Some(Token { kind: TokenKind::Operator(value), .. }) if *value == operator)
    }

    fn consume_operator(&mut self, operator: &str) -> bool {
        if self.at_operator(operator) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.peek()?.clone();
        self.position += 1;
        Some(token)
    }
}

fn parse_leg_variable(side: FormulaSide, field: &str) -> Option<FormulaVariable> {
    let position = match field {
        "quantity" => Some(PositionField::Quantity),
        "notional" => Some(PositionField::Notional),
        "liq_risk" => Some(PositionField::LiquidationRisk),
        _ => None,
    };
    if let Some(field) = position {
        return Some(FormulaVariable::Position { side, field });
    }
    formula_tick(field).map(|tick| FormulaVariable::Ticker { side, tick })
}

fn formula_tick(name: &str) -> Option<TickType> {
    match name {
        "last_price" => Some(TickType::LastPrice),
        "ask_price" => Some(TickType::AskPrice),
        "bid_price" => Some(TickType::BidPrice),
        "mark_price" => Some(TickType::MarkPrice),
        "index_price" => Some(TickType::IndexPrice),
        "premium_index" => Some(TickType::PremiumIndex),
        "base_volume" => Some(TickType::BaseVolume),
        "quote_volume" => Some(TickType::QuoteVolume),
        "base_open_interest" => Some(TickType::BaseOpenInterest),
        "quote_open_interest" => Some(TickType::QuoteOpenInterest),
        "settle_interval" => Some(TickType::SettleInterval),
        "settle_time_next" => Some(TickType::SettleTimeNext),
        "funding_rate_next" => Some(TickType::FundingRateNext),
        "funding_rate_upper" => Some(TickType::FundingRateUpper),
        "funding_rate_lower" => Some(TickType::FundingRateLower),
        _ => None,
    }
}

fn formula_tick_name(tick: TickType) -> &'static str {
    match tick {
        TickType::LastPrice => "last_price",
        TickType::AskPrice => "ask_price",
        TickType::BidPrice => "bid_price",
        TickType::MarkPrice => "mark_price",
        TickType::IndexPrice => "index_price",
        TickType::PremiumIndex => "premium_index",
        TickType::BaseVolume => "base_volume",
        TickType::QuoteVolume => "quote_volume",
        TickType::BaseOpenInterest => "base_open_interest",
        TickType::QuoteOpenInterest => "quote_open_interest",
        TickType::SettleInterval => "settle_interval",
        TickType::SettleTimeNext => "settle_time_next",
        TickType::FundingRateNext => "funding_rate_next",
        TickType::FundingRateUpper => "funding_rate_upper",
        TickType::FundingRateLower => "funding_rate_lower",
        TickType::AskSize
        | TickType::BidSize
        | TickType::InterestBaseRateNext
        | TickType::InterestQuoteRateNext => "unsupported",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal(value: i64, scale: u32) -> Decimal {
        Decimal::new(value, scale)
    }

    #[test]
    fn parses_and_normalizes_the_spread_grid_shape() {
        let formula = NumericFormula::parse(
            "min(max(long.notional - short.notional, min(max(snap((2 * (short.bid_price - long.ask_price) / (long.ask_price + short.bid_price) - #0) / #2 * #1 + #1 / 2, #1), 0), #3)), min(max(snap((2 * (short.ask_price - long.bid_price) / (long.bid_price + short.ask_price) - #0) / #2 * #1 + 3 * #1 / 2, #1), 0), #3))",
        )
        .unwrap();

        assert!(
            formula
                .to_string()
                .contains("long.notional - short.notional")
        );
        assert_eq!(
            formula.variables(),
            vec![
                FormulaVariable::Position {
                    side: FormulaSide::Long,
                    field: PositionField::Notional,
                },
                FormulaVariable::Position {
                    side: FormulaSide::Short,
                    field: PositionField::Notional,
                },
                FormulaVariable::Ticker {
                    side: FormulaSide::Short,
                    tick: TickType::BidPrice,
                },
                FormulaVariable::Ticker {
                    side: FormulaSide::Long,
                    tick: TickType::AskPrice,
                },
                FormulaVariable::Param(0),
                FormulaVariable::Param(2),
                FormulaVariable::Param(1),
                FormulaVariable::Param(3),
                FormulaVariable::Ticker {
                    side: FormulaSide::Short,
                    tick: TickType::AskPrice,
                },
                FormulaVariable::Ticker {
                    side: FormulaSide::Long,
                    tick: TickType::BidPrice,
                },
            ]
        );
    }

    #[test]
    fn parses_only_standalone_override_references() {
        assert_eq!(
            FormulaVariable::parse_reference("short.bid_price").unwrap(),
            FormulaVariable::Ticker {
                side: FormulaSide::Short,
                tick: TickType::BidPrice,
            }
        );
        assert!(FormulaVariable::parse_reference("short.bid_price + 1").is_err());
    }

    #[test]
    fn matches_null_arithmetic_comparison_and_coalesce_semantics() {
        let context = FormulaContext::new()
            .with(FormulaVariable::Param(0), None)
            .with(FormulaVariable::Param(1), Some(decimal(25, 0)));

        assert_eq!(
            NumericFormula::parse("#0 + 1").unwrap().evaluate(&context),
            Ok(None)
        );
        assert_eq!(
            NumericFormula::parse("#0 ?? #1")
                .unwrap()
                .evaluate(&context),
            Ok(Some(decimal(25, 0)))
        );
        assert!(
            BooleanFormula::parse("#0 == null")
                .unwrap()
                .evaluate(&context)
                .unwrap()
        );
        assert!(
            !BooleanFormula::parse("#0 >= 0")
                .unwrap()
                .evaluate(&context)
                .unwrap()
        );
    }

    #[test]
    fn ternary_and_coalesce_short_circuit_but_logical_operators_do_not() {
        let context = FormulaContext::new().with(FormulaVariable::Param(0), Some(Decimal::ONE));
        let missing = FormulaVariable::Param(1);

        assert_eq!(
            NumericFormula::parse("#0 ?? #1")
                .unwrap()
                .evaluate(&context),
            Ok(Some(Decimal::ONE))
        );
        assert_eq!(
            NumericFormula::parse("#0 > 0 ? 7 : #1")
                .unwrap()
                .evaluate(&context),
            Ok(Some(decimal(7, 0)))
        );
        assert_eq!(
            BooleanFormula::parse("#0 > 0 || #1 > 0")
                .unwrap()
                .evaluate(&context),
            Err(FormulaEvaluationError::MissingVariable(missing))
        );
    }

    #[test]
    fn snap_uses_half_away_from_zero() {
        let context = FormulaContext::new();
        assert_eq!(
            NumericFormula::parse("snap(2.5, 1)")
                .unwrap()
                .evaluate(&context),
            Ok(Some(decimal(3, 0)))
        );
        assert_eq!(
            NumericFormula::parse("snap(-2.5, 1)")
                .unwrap()
                .evaluate(&context),
            Ok(Some(decimal(-3, 0)))
        );
    }

    #[test]
    fn reports_controlled_numeric_failures() {
        let context = FormulaContext::new();
        assert_eq!(
            NumericFormula::parse("1 / 0").unwrap().evaluate(&context),
            Err(FormulaEvaluationError::DivisionByZero)
        );
        assert_eq!(
            NumericFormula::parse("snap(1, 0)")
                .unwrap()
                .evaluate(&context),
            Err(FormulaEvaluationError::InvalidSnapGrid)
        );
        assert_eq!(
            NumericFormula::parse("sqrt(-1)")
                .unwrap()
                .evaluate(&context),
            Err(FormulaEvaluationError::NonRepresentable("sqrt"))
        );
        assert_eq!(
            NumericFormula::parse("log(0)").unwrap().evaluate(&context),
            Err(FormulaEvaluationError::NonRepresentable("log"))
        );
    }

    #[test]
    fn enforces_arbitern_parameter_and_variable_surface() {
        assert!(NumericFormula::parse("#9").is_ok());
        assert!(NumericFormula::parse("#10").is_err());
        assert!(NumericFormula::parse("#01").is_err());
        assert!(NumericFormula::parse("long.ask_size").is_err());
        assert!(NumericFormula::parse("long.interest_base_rate_next").is_err());
        assert!(NumericFormula::parse("time.now").is_ok());
    }

    #[test]
    fn enforces_typed_grammar_and_function_arity() {
        assert!(NumericFormula::parse("1 > 0").is_err());
        assert!(BooleanFormula::parse("1 + 2").is_err());
        assert!(NumericFormula::parse("min(1)").is_err());
        assert!(NumericFormula::parse("1 > 0 ? 1 : 0").is_ok());
        assert!(NumericFormula::parse("1 && 2").is_err());
        assert!(BooleanFormula::parse("1 < 2 < 3").is_err());
    }

    #[test]
    fn renders_the_adjustment_expression_with_exact_input_slots() {
        let formula = NumericFormula::parse("max(#0, long.last_price ?? #1)").unwrap();
        let context = FormulaContext::new()
            .with(FormulaVariable::Param(0), Some(decimal(25, 1)))
            .with(FormulaVariable::Param(1), Some(decimal(3, 0)))
            .with(
                FormulaVariable::Ticker {
                    side: FormulaSide::Long,
                    tick: TickType::LastPrice,
                },
                None,
            );

        assert_eq!(
            formula.substituted_expression(&context).unwrap(),
            "max(2.5, null ?? 3)"
        );
    }
}
