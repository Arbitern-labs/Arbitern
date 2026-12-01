//! Venue 和产品的构造期端口。应用提供凭据和运行依赖，工厂返回领域发现结果或独立产品端口。
//! 本模块不选择启用的账户产品，也不负责管线、监督任务或下单生命周期。

use crate::{
    AccountDataError, AccountEventStreamPort, AccountSnapshotPort, AdapterStatus,
    ExecutionHistoryPort, MarketDataAdapter, OrderExecutionPort, OrderPreparationPort,
    OrderRecoveryPort,
};
use arb_domain::{AccountDiscovery, AccountWalletProfile, InstrumentMetadata, MarketType, Venue};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::Arc,
};
use tokio::sync::{mpsc, watch};

pub struct CredentialField {
    pub name: &'static str,
    pub secret: bool,
    pub optional: bool,
}

pub struct CredentialSchema {
    pub fields: &'static [CredentialField],
}

#[derive(Default)]
pub struct VenueCredentials(HashMap<&'static str, String>);

impl VenueCredentials {
    #[must_use]
    pub fn new(fields: impl IntoIterator<Item = (&'static str, String)>) -> Self {
        Self(fields.into_iter().collect())
    }

    #[must_use]
    pub fn get(&self, field: &str) -> Option<&str> {
        self.0.get(field).map(String::as_str)
    }
}

impl fmt::Debug for VenueCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VenueCredentials([redacted])")
    }
}

pub struct MarketDataContext {
    pub status: mpsc::Sender<AdapterStatus>,
    pub scan_instruments: Option<watch::Receiver<HashSet<String>>>,
}

pub struct AccountFactoryContext<'a> {
    pub account_id: &'a str,
    pub wallet_profile: AccountWalletProfile,
    pub metadata: &'a [InstrumentMetadata],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionPurpose {
    Trading,
    Recovery,
}

pub struct ExecutionContext<'a> {
    pub account: AccountFactoryContext<'a>,
    pub instruments: &'a [String],
    pub purpose: ExecutionPurpose,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountWalletEquityKind {
    Futures,
    Spot,
    Unified,
    Stock,
    CrossExchange,
    Shared,
    OnChain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProductCapabilities {
    pub market_data: bool,
    pub account: bool,
    pub execution: bool,
}

pub struct AccountPorts {
    pub snapshot: Arc<dyn AccountSnapshotPort>,
    pub stream: Arc<dyn AccountEventStreamPort>,
}

impl AccountPorts {
    #[must_use]
    pub fn from_adapter<T: AccountSnapshotPort + AccountEventStreamPort + 'static>(
        adapter: T,
    ) -> Self {
        let adapter = Arc::new(adapter);
        Self {
            snapshot: adapter.clone(),
            stream: adapter,
        }
    }
}

pub struct ExecutionPorts {
    pub submit: Arc<dyn OrderExecutionPort>,
    pub prepare: Arc<dyn OrderPreparationPort>,
    pub recovery: Arc<dyn OrderRecoveryPort>,
    pub history: Arc<dyn ExecutionHistoryPort>,
}

impl ExecutionPorts {
    #[must_use]
    pub fn from_adapter<T>(adapter: T) -> Self
    where
        T: OrderExecutionPort
            + OrderPreparationPort
            + OrderRecoveryPort
            + ExecutionHistoryPort
            + 'static,
    {
        let adapter = Arc::new(adapter);
        Self {
            submit: adapter.clone(),
            prepare: adapter.clone(),
            recovery: adapter.clone(),
            history: adapter,
        }
    }
}

#[async_trait]
pub trait VenueModule: Send + Sync {
    fn venue(&self) -> Venue;
    fn credential_schema(&self) -> &'static CredentialSchema;
    fn products(&self) -> &'static [&'static dyn ProductModule];

    /// # Errors
    ///
    /// Returns the account data error from credential validation or discovery.
    async fn discover(
        &self,
        credentials: &VenueCredentials,
        account_id_hint: &str,
    ) -> Result<AccountDiscovery, AccountDataError>;

    /// # Errors
    ///
    /// Returns the account data error from the equity query, or an invalid request for an unsupported wallet.
    async fn wallet_equity(
        &self,
        credentials: &VenueCredentials,
        account_id: &str,
        profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError>;
}

#[async_trait]
pub trait ProductModule: Send + Sync {
    fn venue(&self) -> Venue;
    fn market_type(&self) -> MarketType;
    fn runtime_name(&self) -> &'static str;
    fn capabilities(&self) -> ProductCapabilities;
    fn account_startup_without_public_metadata(&self) -> bool;

    fn market_data(&self, ctx: MarketDataContext) -> Option<Arc<dyn MarketDataAdapter>>;

    /// # Errors
    ///
    /// Returns credential or construction errors for a supported private account factory.
    async fn account(
        &self,
        credentials: &VenueCredentials,
        ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError>;

    /// # Errors
    ///
    /// Returns credential, construction or initialization errors for a supported execution factory.
    async fn execution(
        &self,
        credentials: &VenueCredentials,
        ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError>;
}
