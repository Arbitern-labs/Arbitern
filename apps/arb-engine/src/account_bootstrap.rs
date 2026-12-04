//! 公开账户目录装配及持久账户的启动期恢复用例。
//!
//! 本模块读取本地账户库，跳过禁用账户，并用已持久化的产品能力和账户模式重建运行时。
//! 尚未验证的新账户与缺少权威身份的旧格式账户会执行一次发现；正常权限更新只发生在新增账户或
//! 用户显式刷新时。它不管理产品 Supervisor 的持续运行，也不解析交易所协议。

use crate::runtime_support::now_rfc3339;
use anyhow::Result;
use arb_domain::{MarketType, Venue};
use arb_engine_core::AccountRuntimeManager;
use arb_engine_core::account_discovery::{
    SupportedAccountRoute, discover_account_routes, rediscovered_account_markets,
};
use arb_ports::AccountRepositoryPort;
use arb_ports::account_repository::public_account_product_identity;
use arb_venue_registry::{VENUE_MODULES, venue_module};
use std::sync::Arc;

/// Projects the public account catalogue in the console's established response order.
pub(crate) fn account_routes() -> Vec<SupportedAccountRoute> {
    let mut routes = VENUE_MODULES
        .iter()
        .flat_map(|module| {
            module.products().iter().filter_map(move |product| {
                if !product.public_account_product() {
                    return None;
                }
                let (venue, market_type) =
                    public_account_product_identity(product.venue(), product.market_type());
                Some(SupportedAccountRoute {
                    venue,
                    market_type,
                    credential_profile: module.credential_schema().profile,
                })
            })
        })
        .collect::<Vec<_>>();
    // Venue declaration order is the console order, independent of catalogue startup order.
    routes.sort_by_key(|route| {
        let market_order = match (route.venue, route.market_type) {
            (_, MarketType::Spot) => u8::from(route.venue == Venue::Aster),
            (Venue::Aster, MarketType::Futures) => 0,
            (_, MarketType::Stock) => 2,
            (_, MarketType::CrossExFutures) => 3,
            (_, MarketType::CrossExSpot) => 4,
            _ => 1,
        };
        (route.venue as u8, market_order)
    });
    routes
}

pub(crate) async fn restore_persisted_accounts(
    accounts: &dyn AccountRepositoryPort,
    runtimes: &Arc<AccountRuntimeManager>,
) -> Result<()> {
    for mut stored in accounts.runtime_accounts().await? {
        // arbitern 收到账户配置后先处理 disabled：不执行 Venue create()，因此停用账户不会在
        // 进程启动时产生任何私有 API 请求。
        if stored.account.disabled {
            continue;
        }

        if !stored.identity_verified {
            // 未验证记录和旧 schema 在启动时尝试一次发现；失败保留密文并显示诊断。
            let mut discovered_account = stored.account.clone();
            match discover_account_routes(venue_module, &mut discovered_account).await {
                Ok(discovery) => {
                    // 首次成功发现后才允许重绑 AAD 和稳定 ID；沿用各 Venue 的初始启用语义。
                    discovered_account.enabled_markets = rediscovered_account_markets(
                        discovered_account.venue,
                        &stored.account.exchange_account_id,
                        discovered_account.enabled_markets.clone(),
                        &discovery.markets,
                    );
                    let Some(view) = accounts
                        .replace_discovered_identity(
                            &stored.id,
                            discovered_account.clone(),
                            discovery.markets,
                            now_rfc3339()?,
                            discovery.wallet_profile,
                            discovery.funds_permission_enabled,
                        )
                        .await?
                    else {
                        tracing::warn!(
                            venue = ?stored.account.venue,
                            alias = %stored.account.alias,
                            "unverified account resolves to an existing arbitern account identity; duplicate runtime skipped"
                        );
                        runtimes.record_discovery_failure(stored.id.clone(),
                            "重新发现的交易所账户已经存在，请保留已验证记录并删除这条重复记录。".into()).await;
                        continue;
                    };
                    stored.id = view.id;
                    stored.account = discovered_account;
                    stored.wallet_profile = view.wallet_profile;
                    tracing::info!(
                        venue = ?stored.account.venue,
                        alias = %stored.account.alias,
                        exchange_account_id = %stored.account.exchange_account_id,
                        "account identity verified"
                    );
                }
                Err(error) => {
                    let (code, message) = error.into_public_message();
                    let error = format!("{message} ({code})");
                    tracing::warn!(
                        venue = ?stored.account.venue,
                        alias = %stored.account.alias,
                        %error,
                        "account discovery failed; runtime not started"
                    );
                    runtimes
                        .record_discovery_failure(stored.id.clone(), error.clone())
                        .await;
                    continue;
                }
            }
        }

        // 每次启动都按保存的产品重建 Supervisor；在线状态仍由各产品 Adapter 当前快照
        // 和私有流决定，绝不继承上一次进程的健康结论。
        runtimes
            .register(stored.id, stored.account, stored.wallet_profile)
            .await?;
    }
    Ok(())
}
