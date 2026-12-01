//! Product construction contract for account supervision.
//! The application supplies product-specific readiness, scope and initialized ports for an
//! account. The Engine owns cancellation, running supervisors, and execution route publication.

use crate::{
    AccountDataError,
    account_repository::RuntimeAccount,
    venue_module::{AccountPorts, ExecutionPorts},
};
use arb_domain::{AccountInstrument, AccountSnapshotRequest};
use async_trait::async_trait;

/// The initial snapshot request and the associated REST/private stream ports for one product.
pub struct AccountRuntimePorts {
    pub request: AccountSnapshotRequest,
    pub ports: AccountPorts,
}

#[async_trait]
pub trait AccountPipelineFactory: Send + Sync {
    async fn market_metadata_ready(&self, account: &RuntimeAccount) -> bool;

    /// Constructs the account ports and their initial scope together.
    async fn build_runtime(
        &self,
        account: &RuntimeAccount,
    ) -> Result<AccountRuntimePorts, AccountDataError>;

    /// Returns the latest validated scope for detecting when to restart a supervisor.
    async fn runtime_instruments(
        &self,
        account: &RuntimeAccount,
    ) -> Result<Vec<AccountInstrument>, AccountDataError>;

    /// Initializes trading capabilities for the exact scope before the route may be published.
    /// `None` means the product has no trading adapter.
    async fn build_trading_execution(
        &self,
        account: &RuntimeAccount,
        instruments: &[String],
    ) -> Result<Option<ExecutionPorts>, AccountDataError>;
}
