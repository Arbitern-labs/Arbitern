//! Binance Cross Margin 公共行情 Adapter 生命周期实现。
//!
//! 本模块为 Cross Margin 创建独立的 Spot API WebSocket/REST 会话、Frame Queue 与停止流程，并
//! 叠加借币利率轮询；`fetch_rest_snapshot` 和分钟历史仅返回一次性结果，不触碰实时队列或 Store；
//! 协议解析在行情共享模块，账户私有流和订单执行不属于此模块。

use super::interest::MarginInterestPoller;
use crate::market_data::shared::{
    session::{BinanceError, BinanceProfile, BinanceSession, binance_subscriptions},
    spot_market_rest::{
        SpotMarketRestPoller, SpotRestProfile,
        fetch_instrument_metadata as fetch_spot_instrument_metadata,
        fetch_minute_candles as fetch_spot_minute_candles,
        fetch_rest_snapshot as fetch_spot_rest_snapshot,
    },
};
use arb_domain::{InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::{AdapterCommand, AdapterStatus, MarketDataAdapter, MarketStoreWriter};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

// Cross Margin public BBO uses Binance's Spot market-data endpoint, but owns
// an independent Adapter lifecycle so future margin-specific tasks stay isolated.
const PROFILE: BinanceProfile = BinanceProfile {
    market_type: MarketType::CrossMargin,
    ws_url: "wss://stream.binance.com:9443/ws",
    log_name: "cross_margin",
};

const REST_PROFILE: SpotRestProfile = SpotRestProfile {
    market_type: MarketType::CrossMargin,
    log_name: "Cross Margin",
};

/// Binance Cross Margin public-market lifecycle.
pub struct BinanceCrossMarginMarketDataAdapter {
    session: Arc<BinanceSession>,
}

impl BinanceCrossMarginMarketDataAdapter {
    #[must_use]
    pub fn new(status: mpsc::Sender<AdapterStatus>) -> Self {
        Self {
            session: Arc::new(BinanceSession::new(PROFILE, status)),
        }
    }

    async fn run_with_rest(
        self: Arc<Self>,
        mut commands: mpsc::Receiver<AdapterCommand>,
        market_store: Arc<dyn MarketStoreWriter>,
        shutdown: CancellationToken,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let public_rest = SpotMarketRestPoller::new(
            REST_PROFILE,
            self.session.market_sender(),
            Arc::clone(&market_store),
            self.session.status_sender(),
        )?;
        let interest_rest = MarginInterestPoller::new(
            self.session.market_sender(),
            market_store,
            self.session.status_sender(),
        )?;
        let child_shutdown = shutdown.child_token();
        let (watched_tx, watched_rx) = watch::channel(HashSet::default());
        let session = Arc::clone(&self.session);
        let session_shutdown = child_shutdown.clone();
        let mut session_task =
            tokio::spawn(Box::pin(session.run(watched_rx.clone(), session_shutdown)));
        let rest_shutdown = child_shutdown.clone();
        let interest_watched_rx = watched_rx.clone();
        let mut rest_task = tokio::spawn(async move {
            tokio::join!(
                public_rest.run(watched_rx, rest_shutdown.clone()),
                interest_rest.run(interest_watched_rx, rest_shutdown),
            );
        });

        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                command = commands.recv() => {
                    match command {
                        Some(AdapterCommand::SetDesiredSubscriptions { subscriptions }) => {
                            watched_tx.send_replace(binance_subscriptions(subscriptions)?);
                        }
                        Some(AdapterCommand::Shutdown) | None => break,
                    }
                }
                result = &mut session_task => {
                    child_shutdown.cancel();
                    let _ = rest_task.await;
                    return result
                        .map_err(|error| BinanceError::Task(error.to_string()))?;
                }
                result = &mut rest_task => {
                    result.map_err(|error| BinanceError::Task(error.to_string()))?;
                    child_shutdown.cancel();
                    let session_result = session_task
                        .await
                        .map_err(|error| BinanceError::Task(error.to_string()))?;
                    if shutdown.is_cancelled() {
                        return session_result;
                    }
                    return Err(Box::new(BinanceError::RestPollerStopped));
                }
            }
        }

        child_shutdown.cancel();
        let session_result = session_task
            .await
            .map_err(|error| BinanceError::Task(error.to_string()))?;
        rest_task
            .await
            .map_err(|error| BinanceError::Task(error.to_string()))?;
        session_result
    }
}

#[async_trait]
impl MarketDataAdapter for BinanceCrossMarginMarketDataAdapter {
    fn venue(&self) -> Venue {
        Venue::Binance
    }

    fn market_type(&self) -> MarketType {
        MarketType::CrossMargin
    }

    fn take_realtime_receiver(&self) -> Option<mpsc::Receiver<MarketFrame>> {
        self.session.take_realtime_receiver()
    }

    async fn fetch_instrument_metadata(
        &self,
        subscription: &Subscription,
    ) -> Result<InstrumentMetadata, Box<dyn std::error::Error + Send + Sync>> {
        Ok(fetch_spot_instrument_metadata(REST_PROFILE, subscription).await?)
    }

    async fn fetch_rest_snapshot(
        &self,
        subscription: &Subscription,
    ) -> Result<(InstrumentMetadata, Decimal), Box<dyn std::error::Error + Send + Sync>> {
        fetch_spot_rest_snapshot(REST_PROFILE, subscription).await
    }

    async fn fetch_minute_candles(
        &self,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, Box<dyn std::error::Error + Send + Sync>> {
        fetch_spot_minute_candles(REST_PROFILE, subscription, from_ns, to_ns).await
    }

    async fn run(
        self: Arc<Self>,
        commands: mpsc::Receiver<AdapterCommand>,
        market_store: Arc<dyn MarketStoreWriter>,
        shutdown: CancellationToken,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.run_with_rest(commands, market_store, shutdown).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market_data::shared::session::watched_instruments;
    use arb_domain::{MarketChannel, Subscription};
    use std::collections::HashSet;

    #[test]
    fn watched_instruments_deduplicate_channels() {
        let subscriptions = HashSet::from([
            Subscription {
                venue: Venue::Binance,
                market_type: MarketType::CrossMargin,
                instrument: "BTCUSDT".into(),
                channel: MarketChannel::BestBidAsk,
            },
            Subscription {
                venue: Venue::Binance,
                market_type: MarketType::CrossMargin,
                instrument: "BTCUSDT".into(),
                channel: MarketChannel::Trades,
            },
        ]);

        assert_eq!(
            watched_instruments(&subscriptions),
            HashSet::from(["BTCUSDT".into()])
        );
    }
}
