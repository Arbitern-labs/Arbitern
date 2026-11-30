//! Binance USDⓈ-M Futures 公共行情 Adapter 生命周期实现。
//!
//! 本模块持有 Futures 独立的 BBO WebSocket 会话、订阅状态、Frame Queue 与 REST 辅助轮询，并向
//! 上层输出统一行情数据；`fetch_rest_snapshot`、分钟/溢价指数/已结算费率历史仅返回一次性结果，不触碰实时队列
//! 或 Store；具体 REST 字段解析和私有账户/订单生命周期由其他模块负责。

use super::rest::{
    UsdmRestPoller, fetch_funding_quote as fetch_usdm_funding_quote,
    fetch_instrument_metadata as fetch_usdm_instrument_metadata,
    fetch_minute_candles as fetch_usdm_minute_candles,
    fetch_rest_snapshot as fetch_usdm_rest_snapshot,
};
use crate::market_data::shared::session::{
    BinanceError, BinanceProfile, BinanceSession, binance_subscriptions,
};
use arb_domain::{InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::{AdapterCommand, AdapterStatus, MarketDataAdapter, MarketStoreWriter};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const PROFILE: BinanceProfile = BinanceProfile {
    market_type: MarketType::UsdmFutures,
    ws_url: "wss://fstream.binance.com/ws",
    log_name: "usdm_futures",
};

/// Binance USDⓈ-M Futures lifecycle: public WS plus watched-contract REST polling.
pub struct BinanceUsdmFuturesMarketDataAdapter {
    session: Arc<BinanceSession>,
}

impl BinanceUsdmFuturesMarketDataAdapter {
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
        let rest_poller = UsdmRestPoller::new(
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
        let mut rest_task = tokio::spawn(async move {
            rest_poller.run(watched_rx, rest_shutdown).await;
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
impl MarketDataAdapter for BinanceUsdmFuturesMarketDataAdapter {
    fn venue(&self) -> Venue {
        Venue::Binance
    }

    fn market_type(&self) -> MarketType {
        MarketType::UsdmFutures
    }

    fn take_realtime_receiver(&self) -> Option<mpsc::Receiver<MarketFrame>> {
        self.session.take_realtime_receiver()
    }

    async fn fetch_instrument_metadata(
        &self,
        subscription: &Subscription,
    ) -> Result<InstrumentMetadata, Box<dyn std::error::Error + Send + Sync>> {
        Ok(fetch_usdm_instrument_metadata(subscription).await?)
    }

    async fn fetch_rest_snapshot(
        &self,
        subscription: &Subscription,
    ) -> Result<(InstrumentMetadata, Decimal), Box<dyn std::error::Error + Send + Sync>> {
        fetch_usdm_rest_snapshot(subscription).await
    }

    async fn fetch_minute_candles(
        &self,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, Box<dyn std::error::Error + Send + Sync>> {
        fetch_usdm_minute_candles(subscription, from_ns, to_ns).await
    }

    async fn fetch_funding_quote(
        &self,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Result<Option<arb_domain::FundingRateQuote>, Box<dyn std::error::Error + Send + Sync>>
    {
        fetch_usdm_funding_quote(subscription, target_ns).await
    }

    async fn fetch_rate_history(
        &self,
        subscription: &Subscription,
        kind: arb_ports::RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::HistoricalRatePoint>, Box<dyn std::error::Error + Send + Sync>>
    {
        super::rest::fetch_rate_history(subscription, kind, from_ns, to_ns).await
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
    fn uses_the_public_usdm_market_stream_endpoint() {
        assert_eq!(PROFILE.ws_url, "wss://fstream.binance.com/ws");
    }

    #[test]
    fn watched_instruments_deduplicate_channels() {
        let subscriptions = HashSet::from([
            Subscription {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                channel: MarketChannel::BestBidAsk,
            },
            Subscription {
                venue: Venue::Binance,
                market_type: MarketType::UsdmFutures,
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
