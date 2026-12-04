//! 构造 Gate `CrossEx` 的产品端口，将账户诊断转换为统一的发现结果。
//! 每次创建独立实例，管线和私有任务由应用监督。

use crate::venue_module::{SCHEMA, credentials};
use crate::{
    GateCrossExContractSpec, GateCrossExCrossMarginAccountAdapter,
    GateCrossExFuturesAccountAdapter, GateCrossExFuturesOrderAdapter,
    GateCrossExSpotAccountAdapter, GateCrossExSpotOrderAdapter, GateCrossExSwapAccountAdapter,
};
use arb_domain::{AccountDiscovery, AccountWalletProfile, MarketType, Venue};
use arb_ports::{
    AccountDataError, MarketDataAdapter, PairCatalogPort,
    venue_module::{
        AccountFactoryContext, AccountPorts, AccountWalletEquityKind, CredentialSchema,
        DiscoveryError, ExecutionContext, ExecutionPorts, MarketDataContext, ProductCapabilities,
        ProductModule, VenueCredentials, VenueModule,
    },
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;
pub struct GateCrossExVenueModule;
pub static MODULE: GateCrossExVenueModule = GateCrossExVenueModule;

#[async_trait]
impl VenueModule for GateCrossExVenueModule {
    fn venue(&self) -> Venue {
        Venue::GateCrossEx
    }

    fn discovery_venue(&self) -> Venue {
        Venue::Gate
    }

    fn credential_schema(&self) -> &'static CredentialSchema {
        &SCHEMA
    }

    fn pair_catalog(&self) -> Arc<dyn PairCatalogPort> {
        Arc::new(crate::GateCrossExPairCatalogAdapter::new())
    }

    fn products(&self) -> &'static [&'static dyn ProductModule] {
        &[
            &Product::Futures,
            &Product::Spot,
            &Product::CrossMargin,
            &Product::Swap,
        ]
    }

    async fn discover(
        &self,
        values: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError> {
        crate::venue_module::MODULE.discover(values).await
    }

    async fn wallet_equity(
        &self,
        values: &VenueCredentials,
        _account_id: &str,
        profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError> {
        crate::venue_module::wallet_equity(self.venue(), values, profile, kind).await
    }
}

enum Product {
    Futures,
    Spot,
    CrossMargin,
    Swap,
}

#[async_trait]
impl ProductModule for Product {
    fn venue(&self) -> Venue {
        Venue::GateCrossEx
    }

    fn market_type(&self) -> MarketType {
        match self {
            Self::Futures => MarketType::Futures,
            Self::Spot => MarketType::Spot,
            Self::CrossMargin => MarketType::CrossMargin,
            Self::Swap => MarketType::Swap,
        }
    }

    fn runtime_name(&self) -> &'static str {
        match self {
            Self::Futures => "Gate CrossEx Futures",
            Self::Spot => "Gate CrossEx Spot",
            Self::CrossMargin => "Gate CrossEx Cross Margin",
            Self::Swap => "Gate CrossEx Swap",
        }
    }

    fn capabilities(&self) -> ProductCapabilities {
        ProductCapabilities {
            market_data: matches!(self, Self::Futures | Self::Spot),
            account: true,
            execution: matches!(self, Self::Spot | Self::Futures),
        }
    }

    fn public_account_product(&self) -> bool {
        matches!(self, Self::Spot | Self::Futures)
    }

    fn account_startup_without_public_metadata(&self) -> bool {
        matches!(self, Self::Spot | Self::CrossMargin)
    }

    fn market_data(&self, ctx: MarketDataContext) -> Option<Arc<dyn MarketDataAdapter>> {
        Some(match self {
            Self::Futures => Arc::new(crate::new_cross_ex_futures_market_data_adapter_with_scan(
                ctx.status,
                ctx.scan_instruments?,
            )),
            Self::Spot => Arc::new(crate::new_cross_ex_spot_market_data_adapter_with_scan(
                ctx.status,
                ctx.scan_instruments?,
            )),
            _ => return None,
        })
    }

    async fn account(
        &self,
        values: &VenueCredentials,
        _ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError> {
        let credentials = credentials(values);
        Ok(Some(match self {
            Self::Spot => {
                AccountPorts::from_adapter(GateCrossExSpotAccountAdapter::new(credentials)?)
            }
            Self::CrossMargin => {
                AccountPorts::from_adapter(GateCrossExCrossMarginAccountAdapter::new(credentials)?)
            }
            Self::Swap => {
                AccountPorts::from_adapter(GateCrossExSwapAccountAdapter::new(credentials)?)
            }
            Self::Futures => {
                AccountPorts::from_adapter(GateCrossExFuturesAccountAdapter::new(credentials)?)
            }
        }))
    }

    async fn execution(
        &self,
        values: &VenueCredentials,
        ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        let credentials = credentials(values);
        let recovery_only = ctx.purpose == arb_ports::venue_module::ExecutionPurpose::Recovery;
        Ok(match self {
            Self::Spot => Some(ExecutionPorts::from_adapter(
                GateCrossExSpotOrderAdapter::new(credentials).map_err(AccountDataError::from)?,
            )),
            Self::Futures => {
                let adapter = GateCrossExFuturesOrderAdapter::new(credentials)
                    .map_err(AccountDataError::from)?
                    .with_contracts(futures_contracts(ctx.account.metadata));
                let adapter = if recovery_only {
                    adapter
                } else {
                    adapter.initialize().await.map_err(AccountDataError::from)?
                };
                Some(ExecutionPorts::from_adapter(adapter))
            }
            _ => None,
        })
    }
}

fn futures_contracts(metadata: &[arb_domain::InstrumentMetadata]) -> Vec<GateCrossExContractSpec> {
    metadata
        .iter()
        .map(|metadata| GateCrossExContractSpec {
            instrument: metadata.instrument.clone(),
            min_quantity: metadata.min_quantity,
            min_notional: metadata.min_notional,
        })
        .collect()
}
