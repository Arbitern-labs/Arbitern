//! `arb-ports` crate 的公共契约门面，集中导出行情、账户、目录、控制面、Episode、执行和持久化端口。
//! 调用方通过这些 trait 传入领域请求并接收标准化结果、状态或错误；具体实现通常随 Adapter、Engine 或持久化组件持续运行。
//! 本 crate 不实现交易所协议、业务策略、数据库存储或应用生命周期装配。

mod account;
mod account_pipeline;
pub mod account_repository;
mod auth;
pub mod card_commands;
mod catalog;
mod control_state;
mod episode_state;
mod funding_quote;
mod market_data;
mod market_routing;
mod operator;
mod order_execution;
mod persistence;
pub mod plugins;
mod spread_history;
pub mod trading_reset;

pub use account::{
    AccountCapabilityPort, AccountCleanupMarketPort, AccountDataError, AccountEventSink,
    AccountEventStreamPort, AccountSnapshotPort, ExecutionHistoryPort,
    ExecutionHistoryResolverPort, MarginAccountPort,
};
pub use account_pipeline::{AccountPipelineFactory, AccountRuntimePorts};
pub use account_repository::AccountRepositoryPort;
pub use auth::{AuthFailure, AuthPort, AuthenticatedSession, LoginSession};
pub use catalog::{
    PairCatalogError, PairCatalogPort, PairCatalogScope, PairCatalogStateError,
    PairCatalogStatePort,
};
pub use control_state::{ControlStateError, ControlStatePort};
pub use episode_state::{EpisodeStateError, EpisodeStatePort};
pub use funding_quote::FundingQuotePort;
pub use market_data::{
    AdapterCommand, AdapterState, AdapterStatus, MarketDataAdapter, MarketStoreWriter,
    MinuteCandlesUnsupported, RateHistoryKind, RateHistoryUnsupported,
};
pub use market_routing::{
    DerivedMarketRouter, MarketPipelineControl, MarketRoute, SubscriptionCoordinator,
};
pub use operator::{
    AccessTokenStatePort, NotificationDeliveryError, NotificationDeliveryPort,
    NotificationStatePort, OperatorLogStatePort, OperatorStateError,
};
pub use order_execution::{
    OrderExecutionError, OrderExecutionPort, OrderPreparationPort, OrderRecoveryPort,
};
pub use persistence::{
    AppendOutcome, DuplicateReason, FillAuditTrail, LedgerReplayQuery, OrderAuditTrail,
    OwnedOrderRecord, PersistedLedgerEvent, PersistenceError, PersistencePort, RecoveredOrder,
    RestartRecovery,
};
pub use spread_history::{SpreadHistoryError, SpreadHistoryPort};
pub mod venue_module;

mod control_market_query;
pub use control_market_query::ControlMarketQuery;
