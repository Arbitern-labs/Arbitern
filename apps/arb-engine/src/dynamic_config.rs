//! `markets.json` 的运行期 last-known-good 重载与订阅协调。
//!
//! 本模块每秒读取完整候选配置，重新执行 JSON、路由、频道和固定监控两腿校验；只有候选
//! 全部有效时才提交到 `SubscriptionRegistry`、目录种子和控制面快照。读取失败、半写文件或
//! 非法变更都保留上一份有效配置和现有 Adapter。这里不重载 `strategy.json`、账户或秘密，
//! 也不直接构造行情管线。

use crate::{
    config::{FixedPairStrategyDescriptor, MarketDataConfig, RegisteredBboMarket},
    subscription_registry::SubscriptionRegistry,
};
use anyhow::{Result, bail};
use arb_domain::MarketChannel;
use arb_engine_core::PairCatalogStore;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{sync::RwLock, task::JoinHandle};
use tokio_util::sync::CancellationToken;

const RELOAD_INTERVAL: Duration = Duration::from_secs(1);

/// 控制面读取的当前有效配置视图；只在管线与 Store 提交成功后替换。
pub(crate) struct MarketConfigSnapshot {
    registered_bbo: RwLock<Vec<RegisteredBboMarket>>,
}

impl MarketConfigSnapshot {
    pub(crate) fn new(initial: &MarketDataConfig) -> Self {
        Self {
            registered_bbo: RwLock::new(initial.registered_bbo_markets()),
        }
    }

    pub(crate) async fn registered_bbo_markets(&self) -> Vec<RegisteredBboMarket> {
        self.registered_bbo.read().await.clone()
    }

    async fn replace(&self, config: &MarketDataConfig) {
        *self.registered_bbo.write().await = config.registered_bbo_markets();
    }

    #[cfg(test)]
    pub(crate) fn from_registered_for_test(registered_bbo: Vec<RegisteredBboMarket>) -> Self {
        Self {
            registered_bbo: RwLock::new(registered_bbo),
        }
    }
}

pub(crate) struct RunningDynamicConfig {
    task: JoinHandle<()>,
}

impl RunningDynamicConfig {
    pub(crate) async fn join(self) {
        let _ = self.task.await;
    }
}

pub(crate) fn start_market_config_reloader(
    path: PathBuf,
    initial: MarketDataConfig,
    fixed_strategy: Option<FixedPairStrategyDescriptor>,
    subscriptions: Arc<SubscriptionRegistry>,
    pair_catalog: Arc<PairCatalogStore>,
    snapshot: Arc<MarketConfigSnapshot>,
    shutdown: CancellationToken,
) -> RunningDynamicConfig {
    let task = tokio::spawn(async move {
        let mut current = initial;
        let mut interval = tokio::time::interval(RELOAD_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // bootstrap 已经应用 initial；跳过 interval 的立即首 Tick，第一次重读发生在一秒后。
        interval.tick().await;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let candidate = match MarketDataConfig::load(&path)
                        .and_then(|candidate| {
                            if let Some(fixed_strategy) = &fixed_strategy {
                                validate_fixed_strategy(&candidate, fixed_strategy)?;
                            }
                            Ok(candidate)
                        }) {
                        Ok(candidate) => candidate,
                        Err(error) => {
                            tracing::warn!(
                                path = %path.display(),
                                %error,
                                "行情配置重载被拒绝，继续使用上一份有效配置"
                            );
                            continue;
                        }
                    };
                    if candidate == current {
                        continue;
                    }
                    match subscriptions.replace_configured(&candidate).await {
                        Ok(route_count) => {
                            pair_catalog
                                .seed_if_missing(candidate.pair_catalog_seed())
                                .await;
                            snapshot.replace(&candidate).await;
                            tracing::info!(
                                path = %path.display(),
                                markets = candidate.market_count(),
                                active_config_routes = route_count,
                                "行情配置已经重新加载"
                            );
                            if route_count == 0 {
                                tracing::info!("当前没有静态行情订阅；系统继续等待运行期配置");
                            }
                            current = candidate;
                        }
                        Err(error) => {
                            tracing::warn!(
                                path = %path.display(),
                                %error,
                                "行情配置应用失败，继续使用上一份有效配置"
                            );
                        }
                    }
                }
            }
        }
    });
    RunningDynamicConfig { task }
}

fn validate_fixed_strategy(
    markets: &MarketDataConfig,
    strategy: &FixedPairStrategyDescriptor,
) -> Result<()> {
    for (name, leg) in [("first", &strategy.first), ("second", &strategy.second)] {
        if !markets.has_subscription(
            leg.venue,
            leg.market_type,
            &leg.instrument,
            MarketChannel::BestBidAsk,
        ) {
            bail!(
                "{name} fixed strategy leg {}:{}:{} must remain configured with best_bid_ask",
                leg.venue.as_str(),
                leg.market_type.as_str(),
                leg.instrument
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::StrategyMarketDescriptor;
    use arb_domain::{MarketType, Venue};

    fn descriptor() -> FixedPairStrategyDescriptor {
        FixedPairStrategyDescriptor {
            opportunity_id: "btc-okx-binance-usdm".into(),
            first: StrategyMarketDescriptor {
                venue: Venue::Okx,
                market_type: MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
            },
            second: StrategyMarketDescriptor {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
            },
        }
    }

    #[test]
    fn reload_rejects_removing_a_running_fixed_strategy_leg() {
        let candidate = MarketDataConfig::from_slice_for_test(
            br#"{
              "schema_version": 1,
              "markets": [
                {"venue":"okx","market_type":"swap","instrument":"BTC-USDT-SWAP","channels":["best_bid_ask"]}
              ]
            }"#,
        )
        .unwrap();

        let error = validate_fixed_strategy(&candidate, &descriptor()).unwrap_err();
        assert!(error.to_string().contains("second fixed strategy leg"));
    }

    #[test]
    fn empty_config_needs_no_fixed_strategy_validation_when_strategy_is_disabled() {
        let candidate =
            MarketDataConfig::from_slice_for_test(br#"{"schema_version":1,"markets":[]}"#).unwrap();

        assert_eq!(candidate.market_count(), 0);
    }
}
