//! 订单准备、提交、查询、撤单与不确定结果恢复的统一执行契约。
//! 输入是准备请求、待提交订单或订单定位器，输出是确认和状态；准备端还提供只读杠杆范围和纯现金资产身份映射。
//! 合约执行准入只读取初始化缓存；准备先于下单，超时等不确定结果必须通过恢复端口对账。
//! 双向合约的模式要求与开平方向一致性检查、准备失败步骤标注供 Adapter 复用；不修改交易所设置。
//! 交易所签名/协议、账户编排、重试策略和上层机会或 Hedging 决策不属于本模块。

use arb_domain::{
    LeverageLimits, OrderAcknowledgement, OrderLocator, OrderSide, OrderState, PositionSide,
    PrepareOrder, SubmitOrder, Venue, data_anomaly::DataParseError,
};
use async_trait::async_trait;
use std::borrow::Cow;
use thiserror::Error;

/// Outbound port used by application services to submit a live order.
#[async_trait]
pub trait OrderExecutionPort: Send + Sync {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError>;
}

/// Venue-specific preflight such as position mode, leverage, margin mode and capacity checks.
/// It may set requested leverage, but must not switch position mode or place the order itself.
#[async_trait]
pub trait OrderPreparationPort: Send + Sync {
    /// Returns a contract-specific execution restriction from initialized memory only.
    /// Applies to opening, closing and repair, but never to querying/cancelling existing orders.
    /// No network, logging, or persistence is allowed here; account-wide health is checked separately.
    fn instrument_execution_block(&self, _instrument: &str) -> Option<&'static str> {
        None
    }

    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError>;

    /// Reads this account product's exchange-reported leverage range without changing settings.
    /// Never called by sizing or balance calculations.
    async fn leverage_limits(
        &self,
        _instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        Err(OrderExecutionError::InvalidOrder(
            "此账户市场不支持手动设置杠杆。".into(),
        ))
    }

    /// Maps a normalized metadata asset to the identity used by the account mirror.
    ///
    /// This is a pure identity mapping only: it performs no I/O, balance read, or logging.
    fn cash_balance_asset<'a>(&self, _instrument: &str, asset: &'a str) -> Option<Cow<'a, str>> {
        Some(Cow::Borrowed(asset))
    }
}

/// Recovery port required for safe handling of timeouts and accepted-but-unconfirmed orders.
/// Return a typed parse error when required response data is invalid. Such an error leaves
/// the original order unconfirmed and degrades opening health for the bound account product.
#[async_trait]
pub trait OrderRecoveryPort: Send + Sync {
    /// Enumerates every live order for this bound account product, including orders created
    /// outside this process. `instruments` is the complete current product catalog, for venues
    /// that require symbol-scoped queries. Partial pages must never be returned as a full result.
    /// Used only by explicit account/card liquidation, never by normal Tick execution or ordinary recovery.
    async fn list_open_orders(
        &self,
        _instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        Err(OrderExecutionError::InvalidOrder(
            "此账户产品尚不支持全量未完成订单查询，不能确认全部清理。".into(),
        ))
    }

    /// Instrument-scoped variant of [`Self::list_open_orders`] for single-card liquidation. Order types
    /// the adapter cannot reconcile fail the call only when they rest on `instrument`; the same
    /// types on other instruments belong to no leg of this card and are left out of the result.
    /// Adapters without such unsupported types keep the complete enumeration.
    async fn list_instrument_open_orders(
        &self,
        instruments: &[String],
        _instrument: &str,
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.list_open_orders(instruments).await
    }

    /// Some products implement an IOC request using a native DAY order. Preserve their existing
    /// cancel/requery fallback in background recovery rather than waiting inside submit.
    fn cancel_unfilled_after_query(&self) -> bool {
        false
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError>;

    async fn cancel_order(&self, locator: &OrderLocator)
    -> Result<OrderState, OrderExecutionError>;
}

/// Shared failure semantics for all private execution adapters.
///
/// `Indeterminate` is distinct from `Rejected`: a timeout can occur after the
/// venue accepted an order, so retrying before reconciliation may duplicate it.
#[derive(Debug, Error)]
pub enum OrderExecutionError {
    /// The request was not accepted: local validation or a documented, definitive parameter
    /// rejection. A query's invalid parameters do not establish the original order's outcome.
    #[error("invalid order: {0}")]
    InvalidOrder(String),
    #[error("{venue} does not support {market_type}: {detail}")]
    UnsupportedMarket {
        venue: &'static str,
        market_type: &'static str,
        detail: &'static str,
    },
    #[error("authentication material is invalid: {0}")]
    Authentication(String),
    #[error("order transport failed: {0}")]
    Transport(String),
    #[error("order protocol response is invalid: {0}")]
    Protocol(String),
    /// Required preparation, pre-submit or recovery data was invalid. Submit responses with an unknown
    /// outcome continue to use `Indeterminate`.
    #[error(transparent)]
    DataParse(DataParseError),
    /// A documented balance/margin rejection: no order was accepted. Only a submit response
    /// establishes a zero-fill outcome; the same error from query/cancel does not settle an order.
    #[error("insufficient funds (code {code}): {message}")]
    InsufficientFunds { code: String, message: String },
    /// The venue's documented answer that an IOC order met no resting order inside its limit.
    /// The order is over with zero fill. This is a normal outcome of a limit, not a refusal.
    #[error("order found no match inside its limit (code {code}): {message}")]
    NotFilled { code: String, message: String },
    #[error("venue rejected order (status {status}, code {code}): {message}")]
    Rejected {
        status: u16,
        code: String,
        message: String,
    },
    /// The venue's documented answer that it holds no such order (e.g. Binance `-2013`). Only a
    /// query/cancel response carries this meaning; it is not a submit outcome. A single answer
    /// does not settle an order: the repair scanner requires the contract's corroboration first.
    #[error("venue reports no such order (code {code}): {message}")]
    OrderNotFound { code: String, message: String },
    #[error("order result is indeterminate; reconcile client id {client_order_id}: {detail}")]
    Indeterminate {
        client_order_id: String,
        detail: String,
    },
}

impl OrderExecutionError {
    /// A submit response that proves the venue accepted no order: a zero-fill outcome. Every
    /// other submit error may still have reached the matching engine. A submit-side data parse
    /// error is reserved for prerequisite data read before transmission. Malformed placement
    /// responses must return `Indeterminate` with the original client ID.
    #[must_use]
    pub const fn request_not_accepted(&self) -> bool {
        matches!(
            self,
            Self::InvalidOrder(_)
                | Self::InsufficientFunds { .. }
                | Self::NotFilled { .. }
                | Self::Authentication(_)
                | Self::UnsupportedMarket { .. }
                | Self::DataParse(_)
        )
    }

    /// Names the private request step that failed (e.g. setting leverage during prepare) while
    /// keeping the error class, code and outcome semantics unchanged for every caller.
    #[must_use]
    pub fn during(self, step: &str) -> Self {
        let tag = |detail: String| format!("{step}：{detail}");
        match self {
            Self::InvalidOrder(detail) => Self::InvalidOrder(tag(detail)),
            Self::Authentication(detail) => Self::Authentication(tag(detail)),
            Self::Transport(detail) => Self::Transport(tag(detail)),
            Self::Protocol(detail) => Self::Protocol(tag(detail)),
            Self::InsufficientFunds { code, message } => Self::InsufficientFunds {
                code,
                message: tag(message),
            },
            Self::NotFilled { code, message } => Self::NotFilled {
                code,
                message: tag(message),
            },
            Self::Rejected {
                status,
                code,
                message,
            } => Self::Rejected {
                status,
                code,
                message: tag(message),
            },
            Self::OrderNotFound { code, message } => Self::OrderNotFound {
                code,
                message: tag(message),
            },
            Self::Indeterminate {
                client_order_id,
                detail,
            } => Self::Indeterminate {
                client_order_id,
                detail: tag(detail),
            },
            typed @ (Self::UnsupportedMarket { .. } | Self::DataParse(_)) => typed,
        }
    }

    #[must_use]
    pub fn order_not_found(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::OrderNotFound {
            code: code.into(),
            message: message.into(),
        }
    }

    #[must_use]
    pub fn insufficient_funds(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::InsufficientFunds {
            code: code.into(),
            message: message.into(),
        }
    }

    /// Checks explicit hedge-side order intent before a venue omits its native reduce-only flag.
    ///
    /// # Errors
    /// Returns an invalid order when the side is absent or opening/closing fields disagree.
    pub fn require_hedge_order(order: &SubmitOrder) -> Result<(), Self> {
        Self::require_hedge_mode(
            order.position_side != PositionSide::OneWay,
            order.venue,
            &order.instrument,
        )?;
        let closing = matches!(
            (order.position_side, order.side),
            (PositionSide::Long, OrderSide::Sell) | (PositionSide::Short, OrderSide::Buy)
        );
        if closing != order.reduce_only {
            return Err(Self::InvalidOrder(
                "双向持仓的买卖方向、持仓侧与开平仓标志不一致。".into(),
            ));
        }
        Ok(())
    }

    /// Requires the operator-selected hedge mode without changing exchange settings.
    ///
    /// # Errors
    /// Returns an actionable configuration error when a hedge-capable contract is not in hedge mode.
    pub fn require_hedge_mode(enabled: bool, venue: Venue, scope: &str) -> Result<(), Self> {
        if enabled {
            Ok(())
        } else {
            Err(Self::InvalidOrder(format!(
                "{venue:?} {scope} 不支持单向合约执行，必须使用双向持仓；请在交易所切换为双向持仓后，停用再启用此账户产品以重新检查。程序不会自动切换持仓模式。"
            )))
        }
    }

    #[must_use]
    pub fn rejected(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Rejected {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    #[must_use]
    pub fn indeterminate(order: &SubmitOrder, detail: impl Into<String>) -> Self {
        Self::Indeterminate {
            client_order_id: order.client_order_id.to_string(),
            detail: detail.into(),
        }
    }

    #[must_use]
    pub fn indeterminate_locator(locator: &OrderLocator, detail: impl Into<String>) -> Self {
        Self::Indeterminate {
            client_order_id: locator.client_order_id.to_string(),
            detail: detail.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::OrderExecutionError;

    #[test]
    fn during_names_the_step_and_keeps_the_error_class() {
        let error = OrderExecutionError::insufficient_funds("-2019", "Margin is insufficient.")
            .during("设置杠杆 2x");
        assert!(matches!(
            &error,
            OrderExecutionError::InsufficientFunds { code, message }
                if code == "-2019" && message == "设置杠杆 2x：Margin is insufficient."
        ));
        assert_eq!(
            error.to_string(),
            "insufficient funds (code -2019): 设置杠杆 2x：Margin is insufficient."
        );
    }
}
