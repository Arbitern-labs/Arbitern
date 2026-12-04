//! 构造 OKX 的产品端口，将账户诊断转换为统一的发现结果。
//! 每次创建独立实例，管线和私有任务由应用监督。

use crate::{
    OkxConnectionDiagnostics, OkxConnectionDiagnosticsAdapter, OkxCredentials,
    OkxCrossMarginAccountAdapter, OkxSpotAccountAdapter, OkxSpotOrderAdapter,
    OkxSwapAccountAdapter, OkxSwapContractSpec, OkxSwapMarketDataAdapter, OkxSwapOrderAdapter,
};
use arb_domain::{AccountDiscovery, AccountWalletProfile, MarketType, Venue};
use arb_ports::venue_module::DiscoveryErrorMessage;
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

static SCHEMA: CredentialSchema = CredentialSchema::KEY_SECRET_PASSPHRASE;

fn credentials(values: &VenueCredentials) -> Result<OkxCredentials, AccountDataError> {
    Ok(OkxCredentials::new(
        // Missing local credential fields are passed to the credential validator as empty input.
        values.get("api_key").unwrap_or_default().to_owned(),
        values.get("api_secret").unwrap_or_default().to_owned(),
        values
            .get("passphrase")
            .ok_or_else(|| AccountDataError::InvalidRequest("okx passphrase is required".into()))?
            .to_owned(),
    ))
}

pub struct OkxVenueModule;
pub static MODULE: OkxVenueModule = OkxVenueModule;

#[async_trait]
impl VenueModule for OkxVenueModule {
    fn venue(&self) -> Venue {
        Venue::Okx
    }

    fn credential_schema(&self) -> &'static CredentialSchema {
        &SCHEMA
    }

    fn pair_catalog(&self) -> Arc<dyn PairCatalogPort> {
        Arc::new(crate::OkxPairCatalogAdapter::new())
    }

    fn products(&self) -> &'static [&'static dyn ProductModule] {
        &[&Product::Swap, &Product::Spot, &Product::CrossMargin]
    }

    async fn discover(
        &self,
        values: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError> {
        let diagnostics = OkxConnectionDiagnosticsAdapter::new(credentials(values)?)?
            .diagnose()
            .await?;
        discovery(diagnostics)
    }

    fn account_error_message(&self, error: &AccountDataError) -> Option<DiscoveryErrorMessage> {
        Some(match error {
            AccountDataError::Rejected { code, .. } if code == "50112" => {
                DiscoveryErrorMessage::unprocessable(
                    "exchange_timestamp_invalid",
                    "OKX 请求时间戳格式无效（50112）：OK-ACCESS-TIMESTAMP 必须为 UTC 毫秒格式。这是客户端认证请求格式问题，请更新并重启后端后重试。",
                )
            }
            _ => return None,
        })
    }

    async fn wallet_equity(
        &self,
        values: &VenueCredentials,
        _account_id: &str,
        profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError> {
        match (profile, kind) {
            (_, AccountWalletEquityKind::Unified) => {
                OkxConnectionDiagnosticsAdapter::new(credentials(values)?)?
                    .trading_wallet_equity()
                    .await
            }
            _ => Err(AccountDataError::InvalidRequest(format!(
                "unsupported arbitern wallet equity route {:?}/{profile:?}/{kind:?}",
                self.venue()
            ))),
        }
    }
}

enum Product {
    Swap,
    Spot,
    CrossMargin,
}

#[async_trait]
impl ProductModule for Product {
    fn venue(&self) -> Venue {
        Venue::Okx
    }

    fn market_type(&self) -> MarketType {
        match self {
            Self::Swap => MarketType::Swap,
            Self::Spot => MarketType::Spot,
            Self::CrossMargin => MarketType::CrossMargin,
        }
    }

    fn runtime_name(&self) -> &'static str {
        match self {
            Self::Swap => "OKX Swap",
            Self::Spot => "OKX Spot",
            Self::CrossMargin => "OKX Cross Margin",
        }
    }

    fn capabilities(&self) -> ProductCapabilities {
        ProductCapabilities {
            market_data: true,
            account: true,
            execution: matches!(self, Self::Spot | Self::Swap),
        }
    }

    fn public_account_product(&self) -> bool {
        matches!(self, Self::Spot | Self::Swap)
    }

    fn account_startup_without_public_metadata(&self) -> bool {
        matches!(self, Self::Spot | Self::CrossMargin)
    }

    fn market_data(&self, ctx: MarketDataContext) -> Option<Arc<dyn MarketDataAdapter>> {
        Some(match self {
            Self::Swap => Arc::new(OkxSwapMarketDataAdapter::new(ctx.status)),
            Self::Spot => Arc::new(crate::new_spot_market_data_adapter(ctx.status)),
            Self::CrossMargin => Arc::new(crate::new_cross_margin_market_data_adapter(ctx.status)),
        })
    }

    async fn account(
        &self,
        values: &VenueCredentials,
        ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError> {
        let contracts = if matches!(self, Self::Swap) {
            swap_contracts(ctx.metadata)?
        } else {
            Vec::new()
        };
        let credentials = credentials(values)?;
        Ok(Some(match self {
            Self::Spot => AccountPorts::from_adapter(OkxSpotAccountAdapter::new(credentials)?),
            Self::CrossMargin => {
                AccountPorts::from_adapter(OkxCrossMarginAccountAdapter::new(credentials)?)
            }
            Self::Swap => AccountPorts::from_adapter(
                OkxSwapAccountAdapter::new(credentials)
                    .map(|adapter| adapter.with_contracts(contracts))?,
            ),
        }))
    }

    async fn execution(
        &self,
        values: &VenueCredentials,
        ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        let contracts = if matches!(self, Self::Swap) {
            swap_contracts(ctx.account.metadata)?
        } else {
            Vec::new()
        };
        if matches!(self, Self::CrossMargin) {
            return Ok(None);
        }
        let credentials = credentials(values)?;
        let recovery_only = ctx.purpose == arb_ports::venue_module::ExecutionPurpose::Recovery;
        Ok(match self {
            Self::Spot => Some(ExecutionPorts::from_adapter(
                OkxSpotOrderAdapter::new(credentials).map_err(AccountDataError::from)?,
            )),
            Self::Swap => {
                let adapter = OkxSwapOrderAdapter::new(credentials)
                    .map_err(AccountDataError::from)?
                    .with_contracts(contracts);
                let adapter = if recovery_only {
                    adapter
                } else {
                    adapter.initialize().await.map_err(AccountDataError::from)?
                };
                Some(ExecutionPorts::from_adapter(adapter))
            }
            Self::CrossMargin => None,
        })
    }
}

fn swap_contracts(
    metadata: &[arb_domain::InstrumentMetadata],
) -> Result<Vec<OkxSwapContractSpec>, AccountDataError> {
    metadata
        .iter()
        .map(|metadata| {
            let contract_multiplier = metadata.contract_multiplier.ok_or_else(|| {
                AccountDataError::InvalidRequest(format!(
                    "OKX contract {} is missing its multiplier",
                    metadata.instrument
                ))
            })?;
            let instrument_family = metadata
                .instrument
                .strip_suffix("-SWAP")
                .ok_or_else(|| {
                    AccountDataError::InvalidRequest(format!(
                        "OKX swap instrument {} has no -SWAP suffix",
                        metadata.instrument
                    ))
                })?
                .to_owned();
            Ok(OkxSwapContractSpec {
                instrument: metadata.instrument.clone(),
                instrument_family,
                contract_multiplier,
            })
        })
        .collect()
}

fn discovery(diagnostics: OkxConnectionDiagnostics) -> Result<AccountDiscovery, DiscoveryError> {
    if !diagnostics.can_trade {
        return Err(DiscoveryError::Permission {
            code: "okx_trade_permission_missing",
            message: ("OKX API Key 验证成功，但 perm 中没有 trade。请开启交易权限。").into(),
            exchange_account_id: diagnostics.exchange_account_id,
        });
    }
    let mut discovery = AccountDiscovery::standard(okx_markets_from_diagnostics(&diagnostics)?)
        .with_funds_permission(diagnostics.can_withdraw);
    discovery.exchange_account_id = Some(diagnostics.exchange_account_id);
    Ok(discovery)
}

fn okx_markets_from_diagnostics(
    diagnostics: &OkxConnectionDiagnostics,
) -> Result<Vec<MarketType>, DiscoveryError> {
    match diagnostics.account_level.as_str() {
        "1" => Ok(vec![MarketType::Spot]),
        "2" | "3" | "4" => Ok(vec![MarketType::Swap, MarketType::Spot]),
        _ => Err(DiscoveryError::Permission {
            code: "okx_account_level_unsupported",
            message: format!(
                "OKX 返回了不支持的账户等级 acctLv={}；已拒绝按未知模式启用交易。",
                diagnostics.account_level
            ),
            exchange_account_id: diagnostics.exchange_account_id.clone(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn okx_account_level_controls_swap_without_inventing_margin() {
        let spot_only = crate::OkxConnectionDiagnostics {
            exchange_account_id: "42".into(),
            can_trade: true,
            can_withdraw: false,
            account_level: "1".into(),
        };
        assert_eq!(
            okx_markets_from_diagnostics(&spot_only).unwrap(),
            vec![MarketType::Spot]
        );

        let unified = crate::OkxConnectionDiagnostics {
            account_level: "3".into(),
            ..spot_only
        };
        assert_eq!(
            okx_markets_from_diagnostics(&unified).unwrap(),
            vec![MarketType::Swap, MarketType::Spot]
        );
    }

    #[test]
    fn okx_unknown_account_level_fails_closed() {
        let unknown = crate::OkxConnectionDiagnostics {
            exchange_account_id: "42".into(),
            can_trade: true,
            can_withdraw: false,
            account_level: "future-value".into(),
        };
        let error = okx_markets_from_diagnostics(&unknown).unwrap_err();
        assert!(matches!(
            error,
            DiscoveryError::Permission {
                code: "okx_account_level_unsupported",
                ..
            }
        ));
    }
}
