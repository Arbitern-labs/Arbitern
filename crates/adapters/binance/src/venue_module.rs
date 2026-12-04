//! 构造 Binance 产品端口并归一化账户发现结果。调用方管理管线与账户任务的生命周期。

use crate::{
    BinanceConnectionDiagnostics, BinanceConnectionDiagnosticsAdapter, BinanceCredentials,
    BinanceCrossMarginAccountAdapter, BinanceCrossMarginMarketDataAdapter,
    BinanceSpotAccountAdapter, BinanceSpotMarketDataAdapter, BinanceSpotOrderAdapter,
    BinanceStockAccountAdapter, BinanceStockOrderAdapter, BinanceUsdmFuturesAccountAdapter,
    BinanceUsdmFuturesMarketDataAdapter, BinanceUsdmFuturesOrderAdapter,
};
use arb_domain::{AccountDiscovery, AccountWalletProfile, MarketType, Venue};
use arb_ports::{
    AccountDataError, MarketDataAdapter, PairCatalogPort,
    venue_module::{
        AccountFactoryContext, AccountPorts, AccountWalletEquityKind, CredentialSchema,
        DiscoveryError, DiscoveryErrorKind, DiscoveryErrorMessage, ExecutionContext,
        ExecutionPorts, ExecutionPurpose, MarketDataContext, ProductCapabilities, ProductModule,
        VenueCredentials, VenueModule, exchange_code, safe_exchange_message,
        transport_failure_reason,
    },
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;

pub struct BinanceVenueModule;

pub static MODULE: BinanceVenueModule = BinanceVenueModule;

static SCHEMA: CredentialSchema = CredentialSchema::KEY_SECRET;

fn credentials(values: &VenueCredentials) -> BinanceCredentials {
    BinanceCredentials::new(
        // Missing local credential fields are passed to the credential validator as empty input.
        values.get("api_key").unwrap_or_default().to_owned(),
        values.get("api_secret").unwrap_or_default().to_owned(),
    )
}

#[async_trait]
impl VenueModule for BinanceVenueModule {
    fn venue(&self) -> Venue {
        Venue::Binance
    }

    fn credential_schema(&self) -> &'static CredentialSchema {
        &SCHEMA
    }

    fn pair_catalog(&self) -> Arc<dyn PairCatalogPort> {
        Arc::new(crate::BinancePairCatalogAdapter::new())
    }

    fn products(&self) -> &'static [&'static dyn ProductModule] {
        &[
            &BinanceProduct::Spot,
            &BinanceProduct::CrossMargin,
            &BinanceProduct::UsdmFutures,
            &BinanceProduct::Stock,
        ]
    }

    async fn discover(
        &self,
        values: &VenueCredentials,
    ) -> Result<AccountDiscovery, DiscoveryError> {
        let diagnostics = BinanceConnectionDiagnosticsAdapter::new(credentials(values))?
            .diagnose()
            .await?;
        discovery(diagnostics)
    }

    fn discovery_error_message(&self, error: &AccountDataError) -> Option<DiscoveryErrorMessage> {
        Some(diagnostics_error(error))
    }

    async fn wallet_equity(
        &self,
        values: &VenueCredentials,
        _account_id: &str,
        profile: AccountWalletProfile,
        kind: AccountWalletEquityKind,
    ) -> Result<Decimal, AccountDataError> {
        match kind {
            AccountWalletEquityKind::Futures => {
                BinanceConnectionDiagnosticsAdapter::new(credentials(values))?
                    .futures_wallet_equity(profile == AccountWalletProfile::BinancePortfolio)
                    .await
            }
            AccountWalletEquityKind::Spot => {
                BinanceConnectionDiagnosticsAdapter::new(credentials(values))?
                    .spot_wallet_equity()
                    .await
            }

            _ => Err(AccountDataError::InvalidRequest(format!(
                "unsupported arbitern wallet equity route {:?}/{profile:?}/{kind:?}",
                self.venue()
            ))),
        }
    }
}

enum BinanceProduct {
    Spot,
    CrossMargin,
    UsdmFutures,
    Stock,
}

#[async_trait]
impl ProductModule for BinanceProduct {
    fn venue(&self) -> Venue {
        Venue::Binance
    }

    fn market_type(&self) -> MarketType {
        match self {
            Self::Spot => MarketType::Spot,
            Self::CrossMargin => MarketType::CrossMargin,
            Self::UsdmFutures => MarketType::UsdmFutures,
            Self::Stock => MarketType::Stock,
        }
    }

    fn runtime_name(&self) -> &'static str {
        match self {
            Self::Spot => "Binance Spot",
            Self::CrossMargin => "Binance Cross Margin",
            Self::UsdmFutures => "Binance USDⓈ-M",
            Self::Stock => "Binance Stock",
        }
    }

    fn capabilities(&self) -> ProductCapabilities {
        ProductCapabilities {
            market_data: true,
            account: true,
            execution: !matches!(self, Self::CrossMargin),
        }
    }

    fn public_account_product(&self) -> bool {
        !matches!(self, Self::CrossMargin)
    }

    fn account_startup_without_public_metadata(&self) -> bool {
        !matches!(self, Self::UsdmFutures)
    }

    fn market_data(&self, ctx: MarketDataContext) -> Option<Arc<dyn MarketDataAdapter>> {
        Some(match self {
            Self::Spot => Arc::new(BinanceSpotMarketDataAdapter::new(ctx.status)),
            Self::CrossMargin => Arc::new(BinanceCrossMarginMarketDataAdapter::new(ctx.status)),
            Self::UsdmFutures => Arc::new(BinanceUsdmFuturesMarketDataAdapter::new(ctx.status)),
            Self::Stock => Arc::new(crate::new_stock_market_data_adapter(ctx.status)),
        })
    }

    async fn account(
        &self,
        values: &VenueCredentials,
        ctx: AccountFactoryContext<'_>,
    ) -> Result<Option<AccountPorts>, AccountDataError> {
        let portfolio = ctx.wallet_profile == AccountWalletProfile::BinancePortfolio;
        if portfolio && matches!(self, Self::CrossMargin) {
            return Err(AccountDataError::InvalidRequest(
                "Binance Portfolio Margin only exposes the unified Spot and USDⓈ-M products; standalone Cross Margin is not a valid runtime route".into(),
            ));
        }
        let credentials = credentials(values);
        Ok(Some(match self {
            Self::Spot => AccountPorts::from_adapter(BinanceSpotAccountAdapter::new(credentials)?),
            Self::CrossMargin => {
                AccountPorts::from_adapter(BinanceCrossMarginAccountAdapter::new(credentials)?)
            }
            Self::UsdmFutures => {
                let adapter = BinanceUsdmFuturesAccountAdapter::new(credentials)?;
                AccountPorts::from_adapter(if portfolio {
                    adapter.with_portfolio_margin()
                } else {
                    adapter
                })
            }
            Self::Stock => {
                AccountPorts::from_adapter(BinanceStockAccountAdapter::new(credentials)?)
            }
        }))
    }

    async fn execution(
        &self,
        values: &VenueCredentials,
        ctx: ExecutionContext<'_>,
    ) -> Result<Option<ExecutionPorts>, AccountDataError> {
        let credentials = credentials(values);
        let recovery_only = ctx.purpose == ExecutionPurpose::Recovery;
        Ok(match self {
            Self::Spot => Some(ExecutionPorts::from_adapter(
                BinanceSpotOrderAdapter::new(credentials).map_err(AccountDataError::from)?,
            )),
            Self::UsdmFutures => {
                let adapter = BinanceUsdmFuturesOrderAdapter::new(credentials)
                    .map_err(AccountDataError::from)?;
                let adapter =
                    if ctx.account.wallet_profile == AccountWalletProfile::BinancePortfolio {
                        adapter.with_portfolio_margin()
                    } else {
                        adapter
                    };
                let adapter = if recovery_only {
                    adapter
                } else {
                    adapter.initialize().await.map_err(AccountDataError::from)?
                };
                Some(ExecutionPorts::from_adapter(adapter))
            }
            Self::Stock => {
                let adapter = BinanceStockOrderAdapter::new(credentials)
                    .map_err(AccountDataError::from)?
                    .initialize()
                    .await
                    .map_err(AccountDataError::from)?;
                Some(ExecutionPorts::from_adapter(adapter))
            }

            Self::CrossMargin => None,
        })
    }
}

fn discovery(
    diagnostics: BinanceConnectionDiagnostics,
) -> Result<AccountDiscovery, DiscoveryError> {
    let markets = binance_markets_from_diagnostics(&diagnostics);
    if markets.is_empty() {
        return Err(DiscoveryError::Permission {
            code: "binance_no_supported_products",
            message: format!(
                "Binance API Key 已通过基础认证，但没有发现本工具可用的账户市场；{}",
                binance_permission_summary(&diagnostics)
            ),
            exchange_account_id: diagnostics.exchange_account_id,
        });
    }
    Ok(AccountDiscovery {
        exchange_account_id: Some(diagnostics.exchange_account_id),
        markets,
        wallet_profile: if diagnostics.portfolio_margin_retail_enabled {
            AccountWalletProfile::BinancePortfolio
        } else {
            AccountWalletProfile::BinanceClassic
        },
        funds_permission_enabled: diagnostics.enable_withdrawals.unwrap_or(false),
    })
}

fn binance_markets_from_diagnostics(diagnostics: &BinanceConnectionDiagnostics) -> Vec<MarketType> {
    // arbitern 对 Portfolio Margin 不读取 apiRestrictions，固定发现 PAPI Futures、Spot 与
    // Stock；Classic 才用两个产品开关，且 Stock 无条件存在。
    if diagnostics.portfolio_margin_retail_enabled {
        return vec![MarketType::UsdmFutures, MarketType::Spot, MarketType::Stock];
    }
    let mut markets = Vec::new();
    if let Some(permissions) = diagnostics.api_permissions {
        if permissions.enable_futures {
            markets.push(MarketType::UsdmFutures);
        }
        if permissions.enable_spot_and_margin_trading {
            markets.push(MarketType::Spot);
        }
        markets.push(MarketType::Stock);
    }
    markets
}

fn binance_permission_summary(diagnostics: &BinanceConnectionDiagnostics) -> String {
    let markets = binance_markets_from_diagnostics(diagnostics);
    format!(
        "当前检测：统一账户{}、现货{}、股票{}、U 本位交易{}、提现{}",
        check_mark(diagnostics.portfolio_margin_retail_enabled),
        check_mark(markets.contains(&MarketType::Spot)),
        check_mark(markets.contains(&MarketType::Stock)),
        check_mark(markets.contains(&MarketType::UsdmFutures)),
        optional_check_mark(diagnostics.enable_withdrawals),
    )
}

const fn optional_check_mark(enabled: Option<bool>) -> &'static str {
    match enabled {
        Some(enabled) => check_mark(enabled),
        None => "未检查",
    }
}

const fn check_mark(enabled: bool) -> &'static str {
    if enabled { "✓" } else { "✗" }
}

fn error_message(
    kind: DiscoveryErrorKind,
    code: &'static str,
    message: impl Into<String>,
) -> DiscoveryErrorMessage {
    DiscoveryErrorMessage {
        kind,
        code,
        message: message.into(),
    }
}

fn diagnostics_error(error: &AccountDataError) -> DiscoveryErrorMessage {
    // Binance 基础诊断阶段无法可靠区分 Key、Secret、出口 IP 和读取权限，只有交易所
    // 明确的 -2008 等边界被单独命名；网络错误保留安全分类，不回传签名 URL/原文。
    match error {
        AccountDataError::Rejected { code, message, .. } if code == "-2008" => error_message(
            DiscoveryErrorKind::Unprocessable,
            "binance_api_key_unknown",
            format!(
                "Binance 无法识别这个 API Key（-2008）：{}。请确认填写的是 arbitern 正在使用的同一把生产环境 Key；此时尚未进入 IP 白名单和产品权限检查。",
                safe_exchange_message(message)
            ),
        ),
        AccountDataError::Rejected { code, message, .. } => error_message(
            DiscoveryErrorKind::Unprocessable,
            "binance_credentials_or_ip_rejected",
            format!(
                "Binance 基础验证失败（{}）：{}。Binance 在这个阶段不会区分 API Key/Secret 错误、当前出口 IP 不在白名单或读取权限不足，请依次核对这三项。",
                exchange_code(code),
                safe_exchange_message(message)
            ),
        ),
        AccountDataError::Authentication(_) => error_message(
            DiscoveryErrorKind::Unprocessable,
            "binance_signature_failed",
            "Binance API 签名无法生成：请确认 API Key 和 Secret 完整且没有首尾空格。",
        ),
        AccountDataError::Transport(message) => error_message(
            DiscoveryErrorKind::Unavailable,
            "binance_diagnostics_unavailable",
            format!(
                "Binance 基础验证接口已自动重试但仍失败：{}；尚未检查 API Key、IP 白名单和权限，请检查代理/Fake-IP 链路后重试。",
                transport_failure_reason(message)
            ),
        ),
        AccountDataError::InvalidRequest(message) => error_message(
            DiscoveryErrorKind::Conflict,
            "binance_diagnostics_invalid",
            safe_exchange_message(message),
        ),
        AccountDataError::FactConsumerUnavailable | AccountDataError::UnexpectedStreamEnd => {
            error_message(
                DiscoveryErrorKind::Internal,
                "internal_error",
                "unexpected Binance connection diagnostics state",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binance_classic_discovery_matches_arbitern_api_restriction_flags() {
        let diagnostics = crate::BinanceConnectionDiagnostics {
            exchange_account_id: "42".into(),
            api_permissions: Some(crate::BinanceApiPermissions {
                enable_margin: false,
                enable_spot_and_margin_trading: true,
                enable_futures: true,
            }),
            enable_withdrawals: Some(false),
            portfolio_margin_retail_enabled: false,
        };

        let markets = binance_markets_from_diagnostics(&diagnostics);
        assert_eq!(
            markets,
            vec![MarketType::UsdmFutures, MarketType::Spot, MarketType::Stock,]
        );
    }

    #[test]
    fn binance_portfolio_margin_matches_arbitern_product_discovery() {
        let diagnostics = crate::BinanceConnectionDiagnostics {
            exchange_account_id: "42".into(),
            api_permissions: None,
            enable_withdrawals: None,
            portfolio_margin_retail_enabled: true,
        };

        let markets = binance_markets_from_diagnostics(&diagnostics);
        assert_eq!(
            markets,
            vec![MarketType::UsdmFutures, MarketType::Spot, MarketType::Stock,]
        );
        assert!(binance_permission_summary(&diagnostics).contains("统一账户✓"));
    }

    #[test]
    fn binance_classic_stock_is_always_discovered_like_arbitern() {
        let diagnostics = crate::BinanceConnectionDiagnostics {
            exchange_account_id: "42".into(),
            api_permissions: Some(crate::BinanceApiPermissions {
                enable_margin: false,
                enable_spot_and_margin_trading: false,
                enable_futures: false,
            }),
            enable_withdrawals: Some(false),
            portfolio_margin_retail_enabled: false,
        };

        let markets = binance_markets_from_diagnostics(&diagnostics);
        assert_eq!(markets, vec![MarketType::Stock]);
    }
}
