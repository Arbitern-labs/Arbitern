//! Aster Futures 公共行情 Adapter 与产品生命周期入口。
//! 本模块创建 Futures 独占的行情队列与会话实例，并把命令、Store 和关闭信号交给共享会话引擎；
//! 同时暴露一次性 REST 价格、交易规则、闭合分钟 K 线、溢价指数与已结算费率历史查询；Spot 状态、账户私有流和交易执行不属于这里。

use crate::market_data::shared::session::{
    AsterPublicSession, FUTURES_PROFILE, fetch_funding_quote, fetch_instrument_metadata,
    fetch_minute_candles, fetch_rest_snapshot as fetch_snapshot, run_adapter,
};
use arb_domain::{InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::{AdapterCommand, AdapterStatus, MarketDataAdapter, MarketStoreWriter};
use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub struct AsterFuturesMarketDataAdapter {
    session: Arc<AsterPublicSession>,
}

impl AsterFuturesMarketDataAdapter {
    #[must_use]
    pub fn new(status: mpsc::Sender<AdapterStatus>) -> Self {
        Self {
            session: Arc::new(AsterPublicSession::new(FUTURES_PROFILE, status)),
        }
    }
}

#[async_trait]
impl MarketDataAdapter for AsterFuturesMarketDataAdapter {
    fn venue(&self) -> Venue {
        Venue::Aster
    }

    fn market_type(&self) -> MarketType {
        MarketType::Futures
    }

    fn take_realtime_receiver(&self) -> Option<mpsc::Receiver<MarketFrame>> {
        self.session.take_realtime_receiver()
    }

    async fn fetch_instrument_metadata(
        &self,
        subscription: &Subscription,
    ) -> Result<InstrumentMetadata, Box<dyn std::error::Error + Send + Sync>> {
        Ok(fetch_instrument_metadata(FUTURES_PROFILE, subscription).await?)
    }

    async fn fetch_rest_snapshot(
        &self,
        subscription: &Subscription,
    ) -> Result<(InstrumentMetadata, Decimal), Box<dyn std::error::Error + Send + Sync>> {
        fetch_snapshot(FUTURES_PROFILE, subscription).await
    }

    async fn fetch_minute_candles(
        &self,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, Box<dyn std::error::Error + Send + Sync>> {
        fetch_minute_candles(FUTURES_PROFILE, subscription, from_ns, to_ns).await
    }

    async fn fetch_funding_quote(
        &self,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Result<Option<arb_domain::FundingRateQuote>, Box<dyn std::error::Error + Send + Sync>>
    {
        fetch_funding_quote(FUTURES_PROFILE, subscription, target_ns).await
    }

    async fn fetch_rate_history(
        &self,
        subscription: &Subscription,
        kind: arb_ports::RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::HistoricalRatePoint>, Box<dyn std::error::Error + Send + Sync>>
    {
        crate::market_data::shared::session::fetch_rate_history(
            FUTURES_PROFILE,
            subscription,
            kind,
            from_ns,
            to_ns,
        )
        .await
    }

    async fn run(
        self: Arc<Self>,
        commands: mpsc::Receiver<AdapterCommand>,
        market_store: Arc<dyn MarketStoreWriter>,
        shutdown: CancellationToken,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        run_adapter(Arc::clone(&self.session), commands, market_store, shutdown).await
    }
}
