//! 账户同步、执行历史、账户能力和保证金视图的出站/入站契约。
//! 输入是账户范围、快照/历史查询以及取消令牌，输出是标准化快照、私有事件、历史事实或只读能力结果；私有流持续到取消。
//! 交易所认证与协议解析、账户镜像的聚合/对账以及借还款策略不属于本模块。

use crate::order_execution::OrderExecutionError;
use arb_domain::{
    AccountCapability, AccountEvent, AccountScope, AccountSnapshot, AccountSnapshotRequest,
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, MarginAssetState, MarketType,
    TradeFill,
};
use async_trait::async_trait;
use std::sync::Arc;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

/// Outbound query port used by the account reconciler to fetch a complete REST snapshot.
#[async_trait]
pub trait AccountSnapshotPort: Send + Sync {
    /// Enumerates all nonzero derivative position instruments in this bound account product,
    /// independently of strategy subscriptions. A manual account reset uses these native ids to
    /// request metadata and an exact snapshot; it must not infer flatness from a scoped mirror.
    /// Cash products use their complete wallet balances instead and need not implement this call.
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        Err(AccountDataError::InvalidRequest(
            "此账户产品尚不支持全量仓位查询，不能确认全部清理。".into(),
        ))
    }

    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError>;
}

/// On-demand public market input for explicit operator liquidation. Implementations may subscribe
/// to a missing market and wait for its WS BBO, but must not substitute cost or REST reference prices.
#[async_trait]
pub trait AccountCleanupMarketPort: Send + Sync {
    async fn closing_market(
        &self,
        position: &arb_domain::PositionKey,
    ) -> Result<(arb_domain::InstrumentMetadata, arb_domain::ExecutionQuote), AccountDataError>;
}

/// Inbound port through which private exchange streams drive the core account mirror.
#[async_trait]
pub trait AccountEventSink: Send + Sync {
    async fn apply_account_event(&self, event: AccountEvent) -> Result<(), AccountDataError>;
}

/// Outbound lifecycle port implemented by a venue's authenticated private stream Adapter.
#[async_trait]
pub trait AccountEventStreamPort: Send + Sync {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError>;
}

/// Outbound query port for immutable fills and funding facts used by recovery and accounting.
#[async_trait]
pub trait ExecutionHistoryPort: Send + Sync {
    async fn fetch_fills(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError>;

    async fn fetch_fundings(
        &self,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError>;
}

/// Resolves the authenticated history product for one exact exchange account and `arbitern` market.
/// Implementations must return `None` when that account product is not currently running; callers
/// must retry rather than substituting another account's credentials.
#[async_trait]
pub trait ExecutionHistoryResolverPort: Send + Sync {
    async fn resolve_history(
        &self,
        account: &AccountScope,
        market_type: MarketType,
    ) -> Option<Arc<dyn ExecutionHistoryPort>>;
}

/// Read-only account configuration required before an order may be prepared.
#[async_trait]
pub trait AccountCapabilityPort: Send + Sync {
    async fn fetch_capabilities(
        &self,
        account: &AccountScope,
        market_type: MarketType,
        instrument: Option<&str>,
    ) -> Result<Vec<AccountCapability>, AccountDataError>;
}

/// Read-only margin debt and borrow-capacity view. Borrow/repay commands are intentionally not
/// exposed until their policy and audit requirements are defined.
#[async_trait]
pub trait MarginAccountPort: Send + Sync {
    async fn fetch_margin_assets(
        &self,
        account: &AccountScope,
        market_type: MarketType,
    ) -> Result<Vec<MarginAssetState>, AccountDataError>;
}

#[derive(Debug, Error)]
pub enum AccountDataError {
    #[error("invalid account request: {0}")]
    InvalidRequest(String),
    #[error("account authentication failed: {0}")]
    Authentication(String),
    #[error("account endpoint rejected request (status {status}, code {code}): {message}")]
    Rejected {
        status: u16,
        code: String,
        message: String,
    },
    #[error("account transport/protocol error: {0}")]
    Transport(String),
    #[error("account fact consumer is unavailable")]
    FactConsumerUnavailable,
    #[error("account stream ended before shutdown")]
    UnexpectedStreamEnd,
}

// Keep the existing public error variants exhaustive for venue adapters. Only this conversion
// creates the internal field marker, and it never copies private wire values.
const DATA_ERROR_PREFIX: &str = "exchange data anomaly: ";

impl From<arb_domain::data_anomaly::DataParseError> for AccountDataError {
    fn from(error: arb_domain::data_anomaly::DataParseError) -> Self {
        Self::Transport(format!(
            "{DATA_ERROR_PREFIX}{} {}",
            error.kind.as_str(),
            error.field
        ))
    }
}

impl AccountDataError {
    /// Returns the code and field from a typed parser error carried over the account port.
    #[must_use]
    pub fn data_anomaly(&self) -> Option<(arb_domain::data_anomaly::DataErrorKind, &str)> {
        use arb_domain::data_anomaly::DataErrorKind;
        let Self::Transport(message) = self else {
            return None;
        };
        let (kind, field) = message.strip_prefix(DATA_ERROR_PREFIX)?.split_once(' ')?;
        let kind = match kind {
            "missing" => DataErrorKind::Missing,
            "unparseable" => DataErrorKind::Unparseable,
            "implausible" => DataErrorKind::Implausible,
            _ => return None,
        };
        Some((kind, field))
    }

    /// Reports whether a read or account-product initialization may be retried with backoff.
    ///
    /// This classification is for queries and initialization only. It never authorizes
    /// resubmitting an order after `submit`; submission outcomes still require the order
    /// confirmation and reconciliation path.
    #[must_use]
    pub fn is_retryable_read(&self) -> bool {
        match self {
            Self::Transport(_) | Self::UnexpectedStreamEnd => true,
            // Some venues report throttling/service failures inside a successful HTTP envelope.
            // Retrying a rejected read is safe and bounded by the caller; protocol-specific codes
            // stay in adapters. Explicit authentication/invalid-request variants still fail fast.
            Self::Rejected { status, .. } => matches!(*status, 200..=299 | 408 | 429 | 500..=599),
            Self::InvalidRequest(_) | Self::Authentication(_) | Self::FactConsumerUnavailable => {
                false
            }
        }
    }
}

impl From<OrderExecutionError> for AccountDataError {
    fn from(error: OrderExecutionError) -> Self {
        match error {
            OrderExecutionError::Authentication(message) => Self::Authentication(message),
            OrderExecutionError::DataParse(error) => error.into(),
            OrderExecutionError::Transport(message) | OrderExecutionError::Protocol(message) => {
                Self::Transport(message)
            }
            OrderExecutionError::Indeterminate {
                client_order_id,
                detail,
            } => Self::Transport(format!(
                "order result is indeterminate; reconcile client id {client_order_id}: {detail}"
            )),
            OrderExecutionError::Rejected {
                status,
                code,
                message,
            } => Self::Rejected {
                status,
                code,
                message,
            },
            OrderExecutionError::InvalidOrder(message) => Self::InvalidRequest(message),
            OrderExecutionError::InsufficientFunds { code, message }
            | OrderExecutionError::OrderNotFound { code, message } => Self::Rejected {
                status: 400,
                code,
                message,
            },
            OrderExecutionError::UnsupportedMarket {
                venue,
                market_type,
                detail,
            } => Self::InvalidRequest(format!("{venue} does not support {market_type}: {detail}")),
        }
    }
}

impl OrderExecutionError {
    /// Preserves an account-mode discovery error when binding an execution adapter.
    #[must_use]
    pub fn from_account_error(error: AccountDataError) -> Self {
        match error {
            AccountDataError::Authentication(message) => Self::Authentication(message),
            AccountDataError::Rejected {
                status,
                code,
                message,
            } => Self::Rejected {
                status,
                code,
                message,
            },
            AccountDataError::InvalidRequest(message) => Self::InvalidOrder(message),
            AccountDataError::Transport(message) => Self::Transport(message),
            AccountDataError::FactConsumerUnavailable => {
                Self::Transport("account fact consumer is unavailable".into())
            }
            AccountDataError::UnexpectedStreamEnd => {
                Self::Transport("account stream ended before shutdown".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AccountDataError, OrderExecutionError};

    #[test]
    fn read_retryability_is_limited_to_transient_failures() {
        for status in [200, 408, 429, 500, 599] {
            assert!(
                AccountDataError::Rejected {
                    status,
                    code: "temporary".into(),
                    message: "retry".into(),
                }
                .is_retryable_read()
            );
        }
        for status in [400, 401, 499, 600] {
            assert!(
                !AccountDataError::Rejected {
                    status,
                    code: "terminal".into(),
                    message: "do not retry".into(),
                }
                .is_retryable_read()
            );
        }
        assert!(AccountDataError::Transport("offline".into()).is_retryable_read());
        assert!(AccountDataError::UnexpectedStreamEnd.is_retryable_read());
        assert!(!AccountDataError::Authentication("bad key".into()).is_retryable_read());
        assert!(!AccountDataError::FactConsumerUnavailable.is_retryable_read());
    }

    #[test]
    fn execution_error_conversion_preserves_read_categories() {
        let error: AccountDataError = OrderExecutionError::rejected(429, "rate", "limited").into();
        assert!(matches!(
            error,
            AccountDataError::Rejected {
                status: 429,
                code,
                message,
            } if code == "rate" && message == "limited"
        ));

        let error: AccountDataError = OrderExecutionError::Protocol("malformed".into()).into();
        assert!(matches!(error, AccountDataError::Transport(message) if message == "malformed"));

        let error = OrderExecutionError::from_account_error(AccountDataError::Rejected {
            status: 429,
            code: "rate".into(),
            message: "limited".into(),
        });
        assert!(matches!(
            error,
            OrderExecutionError::Rejected { status: 429, .. }
        ));

        let error = OrderExecutionError::from_account_error(AccountDataError::UnexpectedStreamEnd);
        assert!(
            matches!(error, OrderExecutionError::Transport(message) if message.contains("stream"))
        );

        let error = OrderExecutionError::from_account_error(AccountDataError::InvalidRequest(
            "bad route".into(),
        ));
        assert!(
            matches!(error, OrderExecutionError::InvalidOrder(message) if message == "bad route")
        );
    }
}
