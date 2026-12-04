//! 构造 Gate 的产品端口，将账户诊断转换为统一的发现结果。
//! 每次创建独立实例，管线和私有任务由应用监督。

use crate::{
    GateConnectionDiagnostics, GateConnectionDiagnosticsAdapter, GateContractSpec, GateCredentials,
    GateCrossMarginAccountAdapter, GateFuturesAccountAdapter, GateFuturesOrderAdapter,
    GateSpotAccountAdapter, GateSpotOrderAdapter, GateStockAccountAdapter, GateStockOrderAdapter,
    GateSwapAccountAdapter, GateUsdmFuturesAccountAdapter,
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

pub(super) static SCHEMA: CredentialSchema = CredentialSchema::KEY_SECRET;

pub(super) fn credentials(values: &VenueCredentials) -> GateCredentials {
    GateCredentials::new(
        values.get("api_key").unwrap_or_default().to_owned(),
        values.get("api_secret").unwrap_or_default().to_owned(),
    )
}

pub(super) async fn wallet_equity(
    venue: Venue,
    values: &VenueCredentials,
    profile: AccountWalletProfile,
    kind: AccountWalletEquityKind,
) -> Result<Decimal, AccountDataError> {
    match (profile, kind) {
        (AccountWalletProfile::GateUnified, AccountWalletEquityKind::Unified) => {
            GateConnectionDiagnosticsAdapter::new(credentials(values))?
                .unified_wallet_equity()
                .await
        }
        (AccountWalletProfile::GateClassic, AccountWalletEquityKind::Futures) => {
            GateConnectionDiagnosticsAdapter::new(credentials(values))?
                .classic_futures_wallet_equity()
                .await
        }
        (AccountWalletProfile::GateClassic, AccountWalletEquityKind::Spot) => {
            GateConnectionDiagnosticsAdapter::new(credentials(values))?
                .classic_spot_wallet_equity()
                .await
        }
        (_, AccountWalletEquityKind::Stock) => {
            GateConnectionDiagnosticsAdapter::new(credentials(values))?
                .stock_wallet_equity()
                .await
        }
        (_, AccountWalletEquityKind::CrossExchange) => {
            GateConnectionDiagnosticsAdapter::new(credentials(values))?
                .cross_ex_wallet_equity()
                .await
        }
        _ => Err(AccountDataError::InvalidRequest(format!(
            "unsupported arbitern wallet equity route {venue:?}/{profile:?}/{kind:?}"
        ))),
    }
}

pub struct GateVenueModule;
pub static MODULE: GateVenueModule = GateVenueModule;

#[async_trait]
impl VenueModule for GateVenueModule {
    fn venue(&self) -> Venue {
        Venue::Gate
    }

    fn credential_schema(&self) -> &'static CredentialSchema {
        &SCHEMA
    }

    fn pair_catalog(&self) -> Arc<dyn PairCatalogPort> {
        Arc::new(crate::GatePairCatalogAdapter::new())
    }

    fn products(&self) -> &'static [&'static dyn ProductModule] {
        &[
            &Product::Futures,
            &Product::Spot,
            &Product::Stock,
            &Product::CrossMargin,
            &Product::Swap,
            &Product::UsdmFutures,
        ]
    }

    async fn discover(
        &self,
        values: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError> {
        let diagnostics = GateConnectionDiagnosticsAdapter::new(credentials(values))?
            .diagnose()
            .await?;
        discovery(diagnostics)
    }

    async fn wallet_equity(
        &self,
        values: &VenueCredentials,
        _account_id: &str,
        profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError> {
        wallet_equity(self.venue(), values, profile, kind).await
    }
}

enum Product {
    Futures,
    Spot,
    Stock,
    CrossMargin,
    Swap,
    UsdmFutures,
}

impl Product {
    fn contract_specs(
        &self,
        metadata: &[arb_domain::InstrumentMetadata],
    ) -> Result<Vec<GateContractSpec>, AccountDataError> {
        if matches!(self, Self::Swap | Self::Futures | Self::UsdmFutures) {
            contracts(metadata)
        } else {
            Ok(Vec::new())
        }
    }
}

#[async_trait]
impl ProductModule for Product {
    fn venue(&self) -> Venue {
        Venue::Gate
    }

    fn market_type(&self) -> MarketType {
        match self {
            Self::Futures => MarketType::Futures,
            Self::Spot => MarketType::Spot,
            Self::Stock => MarketType::Stock,
            Self::CrossMargin => MarketType::CrossMargin,
            Self::Swap => MarketType::Swap,
            Self::UsdmFutures => MarketType::UsdmFutures,
        }
    }

    fn runtime_name(&self) -> &'static str {
        match self {
            Self::Futures => "Gate Futures",
            Self::Spot => "Gate Spot",
            Self::Stock => "Gate Stock",
            Self::CrossMargin => "Gate Cross Margin",
            Self::Swap => "Gate Swap",
            Self::UsdmFutures => "Gate USDⓈ-M",
        }
    }

    fn capabilities(&self) -> ProductCapabilities {
        ProductCapabilities {
            market_data: matches!(self, Self::Futures | Self::Spot | Self::Stock),
            account: true,
            execution: matches!(self, Self::Spot | Self::Futures | Self::Stock),
        }
    }

    fn public_account_product(&self) -> bool {
        matches!(self, Self::Spot | Self::Futures | Self::Stock)
    }

    fn account_startup_without_public_metadata(&self) -> bool {
        matches!(self, Self::Spot | Self::Stock | Self::CrossMargin)
    }

    fn validate_account_metadata(
        &self,
        metadata: &[arb_domain::InstrumentMetadata],
    ) -> Result<(), AccountDataError> {
        self.contract_specs(metadata).map(drop)
    }

    fn market_data(&self, ctx: MarketDataContext) -> Option<Arc<dyn MarketDataAdapter>> {
        Some(match self {
            Self::Futures => Arc::new(crate::new_futures_market_data_adapter(ctx.status)),
            Self::Spot => Arc::new(crate::new_spot_market_data_adapter(ctx.status)),
            Self::Stock => Arc::new(crate::new_stock_market_data_adapter(ctx.status)),
            _ => return None,
        })
    }

    async fn account(
        &self,
        values: &VenueCredentials,
        ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError> {
        let contracts = self.contract_specs(ctx.metadata)?;
        let credentials = credentials(values);
        Ok(Some(match self {
            Self::Spot => AccountPorts::from_adapter(GateSpotAccountAdapter::new(credentials)?),
            Self::Stock => AccountPorts::from_adapter(GateStockAccountAdapter::new(credentials)?),
            Self::CrossMargin => {
                AccountPorts::from_adapter(GateCrossMarginAccountAdapter::new(credentials)?)
            }
            Self::Swap => AccountPorts::from_adapter(
                GateSwapAccountAdapter::new(credentials)
                    .map(|adapter| adapter.with_contracts(contracts))?,
            ),
            Self::Futures => AccountPorts::from_adapter(
                GateFuturesAccountAdapter::new(credentials)
                    .map(|adapter| adapter.with_contracts(contracts))?,
            ),
            Self::UsdmFutures => AccountPorts::from_adapter(
                GateUsdmFuturesAccountAdapter::new(credentials)
                    .map(|adapter| adapter.with_contracts(contracts))?,
            ),
        }))
    }

    async fn execution(
        &self,
        values: &VenueCredentials,
        ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        let contracts = self.contract_specs(ctx.account.metadata)?;
        let credentials = credentials(values);
        let recovery_only = ctx.purpose == arb_ports::venue_module::ExecutionPurpose::Recovery;
        Ok(match self {
            Self::Spot => Some(ExecutionPorts::from_adapter(
                GateSpotOrderAdapter::new(credentials).map_err(AccountDataError::from)?,
            )),
            Self::Futures => {
                let adapter = GateFuturesOrderAdapter::new(credentials)
                    .map_err(AccountDataError::from)?
                    .with_contracts(contracts);
                let adapter = if recovery_only {
                    adapter
                } else {
                    adapter.initialize().await.map_err(AccountDataError::from)?
                };
                Some(ExecutionPorts::from_adapter(adapter))
            }
            Self::Stock => {
                let adapter = GateStockOrderAdapter::new(credentials)
                    .map_err(AccountDataError::from)?
                    .initialize()
                    .await
                    .map_err(AccountDataError::from)?;
                Some(ExecutionPorts::from_adapter(adapter))
            }
            _ => None,
        })
    }
}

fn contracts(
    metadata: &[arb_domain::InstrumentMetadata],
) -> Result<Vec<GateContractSpec>, AccountDataError> {
    let mut contracts = metadata
        .iter()
        .map(|metadata| {
            let quanto_multiplier = metadata.contract_multiplier.ok_or_else(|| {
                AccountDataError::InvalidRequest(format!(
                    "Gate contract {} is missing its multiplier",
                    metadata.instrument
                ))
            })?;
            Ok(GateContractSpec {
                instrument: metadata.instrument.clone(),
                quanto_multiplier,
            })
        })
        .collect::<Result<Vec<_>, AccountDataError>>()?;
    contracts.sort_by(|left, right| left.instrument.cmp(&right.instrument));
    Ok(contracts)
}

fn discovery(diagnostics: GateConnectionDiagnostics) -> Result<AccountDiscovery, DiscoveryError> {
    let markets = gate_markets_from_diagnostics(&diagnostics);
    if markets.is_empty() {
        return Err(DiscoveryError::Permission {
            code: "gate_trade_permission_missing",
            message: ("Gate 没有发现可访问的 Spot、Futures、Stock 或 CrossEx 账户产品。").into(),
            exchange_account_id: diagnostics.exchange_account_id,
        });
    }
    Ok(AccountDiscovery {
        exchange_account_id: Some(diagnostics.exchange_account_id),
        markets,
        wallet_profile: if diagnostics.unified_account {
            AccountWalletProfile::GateUnified
        } else {
            AccountWalletProfile::GateClassic
        },
        funds_permission_enabled: false,
    })
}

fn gate_markets_from_diagnostics(diagnostics: &GateConnectionDiagnostics) -> Vec<MarketType> {
    let mut markets = Vec::new();
    if diagnostics.futures_trade {
        markets.push(MarketType::Futures);
    }
    if diagnostics.spot_trade {
        markets.push(MarketType::Spot);
    }
    if diagnostics.stock_trade {
        markets.push(MarketType::Stock);
    }
    if diagnostics.cross_exchange_enabled {
        markets.push(MarketType::CrossExFutures);
        markets.push(MarketType::CrossExSpot);
    }
    markets
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gate_permission_mapping_can_represent_no_write_capability() {
        let markets = gate_markets_from_diagnostics(&crate::GateConnectionDiagnostics {
            exchange_account_id: "42".into(),
            unified_account: false,
            futures_trade: false,
            spot_trade: false,
            stock_trade: false,
            cross_exchange_enabled: false,
        });
        assert!(markets.is_empty());
    }

    #[test]
    fn gate_discovery_returns_all_arbitern_products_under_one_account() {
        let standard = gate_markets_from_diagnostics(&crate::GateConnectionDiagnostics {
            exchange_account_id: "42".into(),
            unified_account: true,
            futures_trade: true,
            spot_trade: true,
            stock_trade: true,
            cross_exchange_enabled: true,
        });
        assert_eq!(
            standard,
            vec![
                MarketType::Futures,
                MarketType::Spot,
                MarketType::Stock,
                MarketType::CrossExFutures,
                MarketType::CrossExSpot,
            ]
        );
    }
}
