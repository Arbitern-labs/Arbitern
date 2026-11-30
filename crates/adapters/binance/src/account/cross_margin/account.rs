//! Binance Cross Margin 账户同步快照与事件流 Adapter。
//!
//! 本模块校验 Cross Margin 请求，选择 Margin 账户快照解析并复用共享私有流输出统一账户事件；
//! 签名/线协议在 `shared` 或行情功能共享模块，借币利率和公共行情轮询分别由本市场其他模块负责。

use crate::account::shared::account_stream::{
    BinancePrivateKind, BinancePrivateProfile, run_binance_private_stream,
};
use crate::shared::private::{
    BinanceCredentials, build_client, parse_margin, parse_portfolio_margin, signed_get, unix_nanos,
    validate_account_request,
};
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct BinanceCrossMarginAccountAdapter {
    client: reqwest::Client,
    credentials: BinanceCredentials,
    recv_window_ms: u64,
    portfolio_margin: bool,
}

impl BinanceCrossMarginAccountAdapter {
    /// Builds a read-only Binance Cross Margin account Adapter.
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
            portfolio_margin: false,
        })
    }

    /// Selects Binance's Portfolio Margin REST and private-stream endpoints.
    #[must_use]
    pub fn with_portfolio_margin(mut self) -> Self {
        self.portfolio_margin = true;
        self
    }
}

#[async_trait]
impl AccountSnapshotPort for BinanceCrossMarginAccountAdapter {
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_account_request(request, |market| market == MarketType::CrossMargin)?;
        let (base, path) = if self.portfolio_margin {
            ("https://papi.binance.com", "/papi/v1/balance")
        } else {
            ("https://api.binance.com", "/sapi/v1/margin/account")
        };
        let value = signed_get(
            &self.client,
            &self.credentials,
            base,
            path,
            self.recv_window_ms,
        )
        .await?;
        let observed_at_ns = unix_nanos().map_err(AccountDataError::Transport)?;
        let mut positions = Vec::new();
        let mut balances = Vec::new();
        if self.portfolio_margin {
            parse_portfolio_margin(
                &value,
                request,
                observed_at_ns,
                &mut positions,
                &mut balances,
            )?;
        } else {
            parse_margin(
                &value,
                request,
                observed_at_ns,
                &mut positions,
                &mut balances,
            )?;
        }
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: vec![MarketType::CrossMargin],
            positions,
            balances,
            risks: arb_domain::account_risks(
                &request.account,
                [MarketType::CrossMargin],
                None,
                observed_at_ns,
                "Binance cross-margin account snapshot",
            ),
            observed_at_ns,
            source: if self.portfolio_margin {
                "Binance Portfolio Margin signed REST account snapshot".into()
            } else {
                "Binance signed REST account snapshot".into()
            },
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for BinanceCrossMarginAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        validate_account_request(&request, |market| market == MarketType::CrossMargin)?;
        let profile = if self.portfolio_margin {
            BinancePrivateProfile {
                kind: BinancePrivateKind::CrossMargin,
                rest_base: "https://papi.binance.com",
                listen_key_path: "/papi/v1/listenKey",
                websocket_base: "wss://fstream.binance.com/pm/ws/",
                portfolio_margin: true,
            }
        } else {
            BinancePrivateProfile {
                kind: BinancePrivateKind::CrossMargin,
                rest_base: "https://api.binance.com",
                listen_key_path: "/sapi/v1/userDataStream",
                websocket_base: "wss://stream.binance.com:9443/ws/",
                portfolio_margin: false,
            }
        };
        run_binance_private_stream(
            &self.client,
            &self.credentials,
            profile,
            request,
            sink,
            shutdown,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope, Venue};
    use rust_decimal::Decimal;

    #[test]
    fn rejects_spot_market() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: None,
            }],
        };
        assert!(matches!(
            validate_account_request(&request, |market| market == MarketType::CrossMargin),
            Err(AccountDataError::InvalidRequest(_))
        ));
    }

    #[test]
    fn parses_portfolio_margin_balance_as_net_cross_margin_equity() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::CrossMargin,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: None,
            }],
        };
        let value = serde_json::json!([{
            "asset": "BTC",
            "crossMarginFree": "2",
            "crossMarginLocked": "1",
            "crossMarginBorrowed": "0.5",
            "crossMarginInterest": "0.1",
            "updateTime": 7
        }]);
        let mut positions = Vec::new();
        let mut balances = Vec::new();

        parse_portfolio_margin(&value, &request, 9, &mut positions, &mut balances).unwrap();

        assert_eq!(balances[0].total, Decimal::new(24, 1));
        assert_eq!(balances[0].available, Decimal::new(2, 0));
        assert_eq!(positions[0].quantity, Decimal::new(24, 1));
    }
}
