//! 以共用 Venue 工廠建立無訂閱的公開行情客戶端。一次讀取持有一個有界 Future，
//! 資金費的派生市場映射來自 Core 目錄；本模組不管理即時行情、帳戶或委託。

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use arb_domain::{HistoricalRatePoint, InstrumentMetadata, KlinePoint, Subscription, Venue};
use arb_ports::{
    ControlMarketQuery, MarketDataAdapter, MinuteCandlesUnsupported, RateHistoryKind,
    RateHistoryUnsupported, venue_module::MarketDataContext,
};
use rust_decimal::Decimal;

pub(crate) struct PublicMarket {
    pub(crate) native_rate_market: Option<Subscription>,
}

fn adapter(subscription: &Subscription) -> Result<Arc<dyn MarketDataAdapter>> {
    let (status, _) = tokio::sync::mpsc::channel(1);
    arb_venue_registry::product_module(subscription.venue, subscription.market_type)
        .and_then(|product| {
            product.market_data(MarketDataContext {
                status,
                scan_instruments: None,
            })
        })
        .context("public market adapter unavailable")
}

#[async_trait::async_trait]
impl ControlMarketQuery for PublicMarket {
    async fn fetch_rest_snapshot(
        &self,
        request: &Subscription,
    ) -> Result<(InstrumentMetadata, Decimal)> {
        tokio::time::timeout(
            Duration::from_secs(10),
            adapter(request)?.fetch_rest_snapshot(request),
        )
        .await?
        .map_err(anyhow::Error::from_boxed)
    }

    async fn fetch_minute_candles(
        &self,
        request: &Subscription,
        from: i64,
        to: i64,
    ) -> Result<Vec<KlinePoint>> {
        let adapter = adapter(request).map_err(|_| MinuteCandlesUnsupported)?;
        arb_venue_registry::read_minute_candles(adapter.as_ref(), request, from, to).await
    }

    async fn fetch_rate_history(
        &self,
        request: &Subscription,
        kind: RateHistoryKind,
        from: i64,
        to: i64,
    ) -> Result<Vec<HistoricalRatePoint>> {
        let request = if request.venue == Venue::GateCrossEx {
            self.native_rate_market
                .as_ref()
                .ok_or(RateHistoryUnsupported(kind))?
        } else {
            request
        };
        let adapter = adapter(request).map_err(|_| RateHistoryUnsupported(kind))?;
        arb_venue_registry::read_rate_history(adapter.as_ref(), request, kind, from, to).await
    }
}
