//! Binance Stock/Equity 账户同步快照与成交补偿流 Adapter。
//!
//! 本模块读取股票资金账户快照，并通过定时订单终态查询补充不可由公共流直接提供的成交事件；
//! 它只负责 Stock 账户端口，股票行情 WebSocket、签名工具和订单 REST 由相邻模块提供。

use crate::execution::stock::BinanceStockOrderAdapter;
use crate::shared::private::{
    BinanceCredentials, build_client, parse_stock_funding_assets, signed_get, signed_post,
    unix_nanos, validate_account_request,
};
use arb_domain::{AccountEvent, AccountSnapshot, AccountSnapshotRequest, MarketType, TradeFill};
use arb_ports::{
    AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort,
    OrderExecutionError,
};
use async_trait::async_trait;
use std::{
    collections::{HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use tokio_util::sync::CancellationToken;

const ORDER_POLL_INTERVAL: Duration = Duration::from_secs(3);
const COMPLETED_ORDER_CAPACITY: usize = 2_000;

#[derive(Clone)]
pub struct BinanceStockAccountAdapter {
    client: reqwest::Client,
    credentials: BinanceCredentials,
    recv_window_ms: u64,
    equity_access_verified: Arc<AtomicBool>,
}

impl BinanceStockAccountAdapter {
    /// Builds a read-only Binance Equity account Adapter aligned with `arbitern`'s Stock market.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: BinanceCredentials) -> Result<Self, AccountDataError> {
        let client = build_client().map_err(AccountDataError::Authentication)?;
        Ok(Self {
            client,
            credentials,
            recv_window_ms: 5_000,
            equity_access_verified: Arc::new(AtomicBool::new(false)),
        })
    }

    async fn verify_equity_access(&self) -> Result<(), AccountDataError> {
        if self.equity_access_verified.load(Ordering::Acquire) {
            return Ok(());
        }
        signed_get(
            &self.client,
            &self.credentials,
            "https://api.binance.com",
            "/sapi/v1/equity/order/open-orders",
            self.recv_window_ms,
        )
        .await?;
        self.equity_access_verified.store(true, Ordering::Release);
        Ok(())
    }
}

const fn accepts_stock(market: MarketType) -> bool {
    matches!(market, MarketType::Stock)
}

#[async_trait]
impl AccountSnapshotPort for BinanceStockAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_account_request(request, accepts_stock)?;
        self.verify_equity_access().await?;
        let value = signed_post(
            &self.client,
            &self.credentials,
            "https://api.binance.com",
            "/sapi/v1/asset/get-funding-asset",
            self.recv_window_ms,
        )
        .await?;
        let observed_at_ns = unix_nanos().map_err(AccountDataError::Transport)?;
        let mut positions = Vec::new();
        let mut balances = Vec::new();
        parse_stock_funding_assets(
            &value,
            request,
            observed_at_ns,
            &mut positions,
            &mut balances,
        )?;
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: vec![MarketType::Stock],
            positions,
            balances,
            risks: arb_domain::account_risks(
                &request.account,
                [MarketType::Stock],
                None,
                observed_at_ns,
                "Binance Equity funding-wallet account snapshot",
            ),
            observed_at_ns,
            source: "Binance Equity funding-wallet account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for BinanceStockAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        validate_account_request(&request, accepts_stock)?;
        let orders =
            BinanceStockOrderAdapter::new(self.credentials.clone()).map_err(map_order_error)?;
        let mut completed = CompletedOrderTracker::default();
        completed.seed(orders.poll_terminal_fills(&request.account).await?.iter());
        let mut ticker = interval_at(Instant::now() + ORDER_POLL_INTERVAL, ORDER_POLL_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                _ = ticker.tick() => {
                    for fill in orders.poll_terminal_fills(&request.account).await? {
                        if completed.observe(&fill) {
                            sink.apply_account_event(AccountEvent::Fill(fill)).await?;
                        }
                    }
                }
            }
        }
    }
}

#[derive(Default)]
struct CompletedOrderTracker {
    ids: HashSet<String>,
    insertion_order: VecDeque<String>,
}

impl CompletedOrderTracker {
    fn seed<'a>(&mut self, fills: impl IntoIterator<Item = &'a TradeFill>) {
        for fill in fills {
            self.remember(fill.venue_order_id.clone());
        }
    }

    fn observe(&mut self, fill: &TradeFill) -> bool {
        if self.ids.contains(&fill.venue_order_id) {
            return false;
        }
        self.remember(fill.venue_order_id.clone());
        true
    }

    fn remember(&mut self, order_id: String) {
        if !self.ids.insert(order_id.clone()) {
            return;
        }
        self.insertion_order.push_back(order_id);
        while self.insertion_order.len() > COMPLETED_ORDER_CAPACITY {
            if let Some(expired) = self.insertion_order.pop_front() {
                self.ids.remove(&expired);
            }
        }
    }
}

fn map_order_error(error: OrderExecutionError) -> AccountDataError {
    AccountDataError::from(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope, Venue};

    fn request(market_type: MarketType) -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type,
                    instrument: "AAPL".into(),
                },
                base_asset: "AAPL".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        }
    }

    #[test]
    fn accepts_only_the_stock_market_before_network_access() {
        assert!(validate_account_request(&request(MarketType::Stock), accepts_stock).is_ok());
        assert!(matches!(
            validate_account_request(&request(MarketType::UsdmFutures), accepts_stock),
            Err(AccountDataError::InvalidRequest(_))
        ));
    }

    #[test]
    fn arbitern_completed_order_tracker_is_bounded_and_deduplicates() {
        let mut tracker = CompletedOrderTracker::default();
        tracker.remember("seed".into());
        tracker.remember("seed".into());
        assert_eq!(tracker.ids.len(), 1);
        for index in 0..COMPLETED_ORDER_CAPACITY {
            tracker.remember(index.to_string());
        }
        assert_eq!(tracker.ids.len(), COMPLETED_ORDER_CAPACITY);
        assert!(!tracker.ids.contains("seed"));
    }
}
