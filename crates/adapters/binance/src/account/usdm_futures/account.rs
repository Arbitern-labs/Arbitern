//! Binance USDⓈ-M Futures 账户同步快照与事件流 Adapter。
//!
//! 本模块校验 Futures 账户请求，复用共享私有流输出统一余额、仓位和订单事件，
//! 并在原快照校正中批量补充风险观测；账户专属档位与 ADL 缓存随 Adapter 销毁。
//! 保留 `OneWay` 原生净仓方向；校正调度、公共行情、订单执行、签名和线协议不属于本模块。

use crate::account::shared::account_stream::{
    BinancePrivateKind, BinancePrivateProfile, run_binance_private_stream,
};
use crate::account::usdm_futures::protocol::{self, SymbolLeverageBrackets};
use crate::shared::private::{
    BinanceCredentials, build_client, parse_derivatives, parse_portfolio_margin_usdm_positions,
    signed_get, unix_nanos, validate_account_request,
};
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::{
    collections::{BTreeSet, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Mutex, time};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct BinanceUsdmFuturesAccountAdapter {
    client: reqwest::Client,
    credentials: BinanceCredentials,
    recv_window_ms: u64,
    portfolio_margin: bool,
    bracket_cache: Arc<Mutex<Option<BracketCache>>>,
    adl_cache: Arc<Mutex<Option<AdlCache>>>,
}

#[derive(Clone, Debug)]
struct BracketCache {
    rules: Option<Vec<SymbolLeverageBrackets>>,
    observed_at_ns: i64,
    attempted_at_ns: i64,
}

#[derive(Clone, Debug)]
struct AdlCache {
    value: Option<serde_json::Value>,
    observed_at_ns: i64,
    attempted_at_ns: i64,
}

const BRACKET_TTL_NS: i64 = 5 * 60 * 1_000_000_000;
const BRACKET_RETRY_TTL_NS: i64 = 30 * 1_000_000_000;
const AUXILIARY_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

impl BinanceUsdmFuturesAccountAdapter {
    /// Builds a read-only Binance USDⓈ-M account Adapter.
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
            bracket_cache: Arc::new(Mutex::new(None)),
            adl_cache: Arc::new(Mutex::new(None)),
        })
    }

    /// Selects Binance's Portfolio Margin UM REST and private-stream endpoints.
    #[must_use]
    pub fn with_portfolio_margin(mut self) -> Self {
        self.portfolio_margin = true;
        self
    }

    async fn optional_signed_get(
        &self,
        base: &'static str,
        path: &'static str,
    ) -> Option<serde_json::Value> {
        match time::timeout(
            AUXILIARY_REQUEST_TIMEOUT,
            signed_get(
                &self.client,
                &self.credentials,
                base,
                path,
                self.recv_window_ms,
            ),
        )
        .await
        {
            Ok(Ok(value)) => Some(value),
            Ok(Err(error)) => {
                tracing::warn!(
                    path,
                    category = account_error_category(&error),
                    "Binance optional risk request failed"
                );
                None
            }
            Err(_) => {
                tracing::warn!(path, "Binance optional risk request timed out");
                None
            }
        }
    }

    async fn fetch_adl_quantile(&self, now_ns: i64) -> Option<(serde_json::Value, i64)> {
        let mut cache = self.adl_cache.lock().await;
        if let Some(existing) = cache.as_ref()
            && is_fresh(now_ns, existing.attempted_at_ns, BRACKET_RETRY_TTL_NS)
        {
            return existing
                .value
                .clone()
                .map(|value| (value, existing.observed_at_ns));
        }
        let (base, path) = if self.portfolio_margin {
            ("https://papi.binance.com", "/papi/v1/um/adlQuantile")
        } else {
            ("https://fapi.binance.com", "/fapi/v1/adlQuantile")
        };
        let value = self.optional_signed_get(base, path).await;
        *cache = Some(AdlCache {
            value: value.clone(),
            observed_at_ns: now_ns,
            attempted_at_ns: now_ns,
        });
        value.map(|value| (value, now_ns))
    }

    async fn fetch_leverage_brackets(&self, now_ns: i64) -> Option<Vec<SymbolLeverageBrackets>> {
        let mut cache = self.bracket_cache.lock().await;
        if let Some(existing) = cache.as_ref() {
            if let Some(rules) = cached_rules(existing, now_ns) {
                return Some(rules);
            }
            if is_fresh(now_ns, existing.attempted_at_ns, BRACKET_RETRY_TTL_NS) {
                return None;
            }
        }
        let (base, path) = if self.portfolio_margin {
            ("https://papi.binance.com", "/papi/v1/um/leverageBracket")
        } else {
            ("https://fapi.binance.com", "/fapi/v1/leverageBracket")
        };
        let result = time::timeout(
            AUXILIARY_REQUEST_TIMEOUT,
            signed_get(
                &self.client,
                &self.credentials,
                base,
                path,
                self.recv_window_ms,
            ),
        )
        .await;
        match result {
            Ok(Ok(value)) => match protocol::parse_leverage_brackets(
                &value,
                now_ns,
                if self.portfolio_margin {
                    "Binance Portfolio Margin UM /papi/v1/um/leverageBracket"
                } else {
                    "Binance USDⓈ-M /fapi/v1/leverageBracket"
                },
            ) {
                Ok(rules) => {
                    *cache = Some(BracketCache {
                        rules: Some(rules.clone()),
                        observed_at_ns: now_ns,
                        attempted_at_ns: now_ns,
                    });
                    Some(rules)
                }
                Err(_error) => {
                    tracing::warn!(
                        path,
                        category = "protocol",
                        "Binance leverage bracket response was invalid"
                    );
                    update_failed_bracket_attempt(&mut cache, now_ns);
                    cache
                        .as_ref()
                        .and_then(|existing| cached_rules(existing, now_ns))
                }
            },
            Ok(Err(error)) => {
                tracing::warn!(
                    path,
                    category = account_error_category(&error),
                    "Binance leverage bracket request failed"
                );
                update_failed_bracket_attempt(&mut cache, now_ns);
                cache
                    .as_ref()
                    .and_then(|existing| cached_rules(existing, now_ns))
            }
            Err(_) => {
                tracing::warn!(
                    path,
                    category = "timeout",
                    "Binance leverage bracket request timed out"
                );
                update_failed_bracket_attempt(&mut cache, now_ns);
                cache
                    .as_ref()
                    .and_then(|existing| cached_rules(existing, now_ns))
            }
        }
    }

    async fn fetch_auxiliary_risk(
        &self,
        now_ns: i64,
    ) -> (
        Option<serde_json::Value>,
        Option<serde_json::Value>,
        Option<(serde_json::Value, i64)>,
        Option<Vec<SymbolLeverageBrackets>>,
    ) {
        if self.portfolio_margin {
            let (account_detail, portfolio_account, adl, brackets) = tokio::join!(
                self.optional_signed_get("https://papi.binance.com", "/papi/v2/um/account"),
                self.optional_signed_get("https://papi.binance.com", "/papi/v1/account"),
                self.fetch_adl_quantile(now_ns),
                self.fetch_leverage_brackets(now_ns),
            );
            (account_detail, portfolio_account, adl, brackets)
        } else {
            let (position_risk, adl, brackets) = tokio::join!(
                self.optional_signed_get("https://fapi.binance.com", "/fapi/v2/positionRisk"),
                self.fetch_adl_quantile(now_ns),
                self.fetch_leverage_brackets(now_ns),
            );
            (position_risk, None, adl, brackets)
        }
    }

    async fn fetch_portfolio_position_state(
        &self,
    ) -> Result<(serde_json::Value, bool), AccountDataError> {
        let (positions, position_mode) = tokio::try_join!(
            signed_get(
                &self.client,
                &self.credentials,
                "https://papi.binance.com",
                "/papi/v1/um/positionRisk",
                self.recv_window_ms,
            ),
            signed_get(
                &self.client,
                &self.credentials,
                "https://papi.binance.com",
                "/papi/v1/um/positionSide/dual",
                self.recv_window_ms,
            ),
        )?;
        let hedge_mode = position_mode
            .get("dualSidePosition")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| {
                AccountDataError::Transport(
                    "Binance Portfolio Margin position mode omitted dualSidePosition".into(),
                )
            })?;
        Ok((positions, hedge_mode))
    }
}

fn is_fresh(now_ns: i64, observed_at_ns: i64, ttl_ns: i64) -> bool {
    now_ns >= observed_at_ns && now_ns - observed_at_ns <= ttl_ns
}

fn cached_rules(cache: &BracketCache, now_ns: i64) -> Option<Vec<SymbolLeverageBrackets>> {
    is_fresh(now_ns, cache.observed_at_ns, BRACKET_TTL_NS)
        .then(|| cache.rules.clone())
        .flatten()
}

fn update_failed_bracket_attempt(cache: &mut Option<BracketCache>, attempted_at_ns: i64) {
    if let Some(existing) = cache.as_mut() {
        existing.attempted_at_ns = attempted_at_ns;
    } else {
        *cache = Some(BracketCache {
            rules: None,
            observed_at_ns: 0,
            attempted_at_ns,
        });
    }
}

fn account_error_category(error: &AccountDataError) -> &'static str {
    match error {
        AccountDataError::InvalidRequest(_) => "invalid_request",
        AccountDataError::Authentication(_) => "authentication",
        AccountDataError::Rejected { .. } => "rejected",
        AccountDataError::Transport(_) => "transport",
        AccountDataError::FactConsumerUnavailable => "consumer_unavailable",
        AccountDataError::UnexpectedStreamEnd => "stream_end",
    }
}

const fn accepts_usdm(market: MarketType) -> bool {
    matches!(
        market,
        MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
    )
}

#[async_trait]
impl AccountSnapshotPort for BinanceUsdmFuturesAccountAdapter {
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        let (base, path) = if self.portfolio_margin {
            ("https://papi.binance.com", "/papi/v1/um/positionRisk")
        } else {
            ("https://fapi.binance.com", "/fapi/v2/positionRisk")
        };
        let value = signed_get(
            &self.client,
            &self.credentials,
            base,
            path,
            self.recv_window_ms,
        )
        .await?;
        let rows = value.as_array().ok_or_else(|| {
            AccountDataError::Transport(format!("Binance {path} response is not an array"))
        })?;
        let mut symbols = BTreeSet::new();
        for row in rows {
            let symbol = row
                .get("symbol")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    AccountDataError::Transport(format!(
                        "Binance {path} position row omitted symbol"
                    ))
                })?;
            let amount = row
                .get("positionAmt")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    AccountDataError::Transport(format!(
                        "Binance {path} position row omitted positionAmt"
                    ))
                })?
                .parse::<rust_decimal::Decimal>()
                .map_err(|_| {
                    AccountDataError::Transport(format!(
                        "Binance {path} position row has invalid positionAmt"
                    ))
                })?;
            if !amount.is_zero() {
                symbols.insert(symbol.to_owned());
            }
        }
        Ok(symbols.into_iter().collect())
    }

    #[allow(clippy::too_many_lines)]
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_account_request(request, accepts_usdm)?;
        // 1. Read authoritative position/balance facts before optional display-only requests.
        let (value, portfolio_hedge_mode) = if self.portfolio_margin {
            let (positions, hedge_mode) = self.fetch_portfolio_position_state().await?;
            (positions, Some(hedge_mode))
        } else {
            (
                signed_get(
                    &self.client,
                    &self.credentials,
                    "https://fapi.binance.com",
                    "/fapi/v3/account",
                    self.recv_window_ms,
                )
                .await?,
                None,
            )
        };
        let observed_at_ns = unix_nanos().map_err(AccountDataError::Transport)?;
        // 2. Reuse this account's batch caches; auxiliary failures cannot discard the facts.
        // All requests are awaited here, so supervisor cancellation leaves no detached tasks.
        let (position_risk, portfolio_account, adl_quantile, leverage_brackets) =
            self.fetch_auxiliary_risk(observed_at_ns).await;
        let requested = requested_markets(request);
        let mut positions = Vec::new();
        let mut balances = Vec::new();
        for market in requested.iter().copied() {
            if self.portfolio_margin {
                if market != MarketType::UsdmFutures {
                    return Err(AccountDataError::InvalidRequest(
                        "Binance Portfolio Margin UM adapter received another market".into(),
                    ));
                }
                parse_portfolio_margin_usdm_positions(
                    &value,
                    portfolio_hedge_mode.ok_or_else(|| {
                        AccountDataError::Transport(
                            "Binance Portfolio Margin position mode was not fetched".into(),
                        )
                    })?,
                    request,
                    observed_at_ns,
                    &mut positions,
                )?;
            } else {
                parse_derivatives(
                    &value,
                    request,
                    market,
                    "REST /fapi/v3/account",
                    observed_at_ns,
                    &mut positions,
                    &mut balances,
                )?;
            }
        }
        let account_rows: &[serde_json::Value] = if self.portfolio_margin {
            value.as_array().map_or(&[], Vec::as_slice)
        } else {
            value
                .get("positions")
                .and_then(serde_json::Value::as_array)
                .map_or(&[], Vec::as_slice)
        };
        // 3. Join by exact native position identity, changing only risk observations.
        protocol::enrich_positions(
            &mut positions,
            request,
            account_rows,
            position_risk
                .as_ref()
                .and_then(|value| {
                    if self.portfolio_margin {
                        value.get("positions").and_then(serde_json::Value::as_array)
                    } else {
                        value.as_array()
                    }
                })
                .map(Vec::as_slice),
            adl_quantile
                .as_ref()
                .and_then(|(value, _)| value.as_array())
                .map(Vec::as_slice),
            adl_quantile
                .as_ref()
                .map(|(_, observed_at_ns)| *observed_at_ns),
            leverage_brackets.as_deref(),
            observed_at_ns,
            if self.portfolio_margin {
                "Binance Portfolio Margin UM REST /papi/v1/um/positionRisk + /papi/v2/um/account"
            } else {
                "Binance USDⓈ-M REST /fapi/v3/account + /fapi/v2/positionRisk"
            },
            self.portfolio_margin
                .then_some(arb_domain::MarginMode::Portfolio),
        );
        let mut risks = if self.portfolio_margin {
            let mut risks = arb_domain::account_risks(
                &request.account,
                [MarketType::UsdmFutures],
                None,
                observed_at_ns,
                "Binance Portfolio Margin UM account risk",
            );
            if let (Some(account), Some(risk)) = (portfolio_account.as_ref(), risks.first_mut()) {
                risk.risk_metrics = protocol::account_equity_to_maintenance_metric(
                    account,
                    "uniMMR",
                    observed_at_ns,
                    "Binance Portfolio Margin REST /papi/v1/account uniMMR",
                );
            }
            risks
        } else {
            arb_domain::account_risks(
                &request.account,
                requested.iter().copied(),
                None,
                observed_at_ns,
                "Binance futures account risk unavailable in arbitern",
            )
        };
        let margin = protocol::available_margin(
            if self.portfolio_margin {
                portfolio_account.as_ref()
            } else {
                Some(&value)
            },
            self.portfolio_margin,
            observed_at_ns,
        );
        for risk in &mut risks {
            risk.risk_metrics.extend(margin.iter().cloned());
        }
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: if self.portfolio_margin {
                Vec::new()
            } else {
                requested.iter().copied().collect()
            },
            positions,
            balances,
            risks,
            observed_at_ns,
            source: if self.portfolio_margin {
                "Binance Portfolio Margin UM signed REST account snapshot".into()
            } else {
                "Binance signed REST account snapshot".into()
            },
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for BinanceUsdmFuturesAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        validate_account_request(&request, accepts_usdm)?;
        let profile = if self.portfolio_margin {
            BinancePrivateProfile {
                kind: BinancePrivateKind::UsdmFutures,
                rest_base: "https://papi.binance.com",
                listen_key_path: "/papi/v1/listenKey",
                websocket_base: "wss://fstream.binance.com/pm/ws/",
                portfolio_margin: true,
            }
        } else {
            BinancePrivateProfile {
                kind: BinancePrivateKind::UsdmFutures,
                rest_base: "https://fapi.binance.com",
                listen_key_path: "/fapi/v1/listenKey",
                websocket_base: "wss://fstream.binance.com/ws/",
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

fn requested_markets(request: &AccountSnapshotRequest) -> HashSet<MarketType> {
    request
        .instruments
        .iter()
        .map(|instrument| instrument.key.market_type)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{
        AccountInstrument, AccountInstrumentKey, AccountScope, OrderSide, PositionSide, Venue,
    };
    use rust_decimal::Decimal;

    #[test]
    fn parses_hedge_mode_positions_as_positive_magnitudes() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        };
        let value = serde_json::json!({
            "updateTime": 7,
            "positions": [{
                "symbol": "BTCUSDT", "positionSide": "SHORT", "positionAmt": "2",
                "entryPrice": "100", "leverage": "5"
            }],
            "assets": []
        });
        let mut positions = Vec::new();
        parse_derivatives(
            &value,
            &request,
            MarketType::UsdmFutures,
            "test",
            1,
            &mut positions,
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(positions[0].quantity, Decimal::new(2, 0));
        assert_eq!(positions[0].key.side, PositionSide::Short);
        assert!(positions[0].net_side.is_none());
        assert_eq!(positions[0].source_version, Some(7));
    }

    #[test]
    fn parses_one_way_position_sign_as_net_direction() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::UsdmFutures,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        };
        for (amount, expected) in [("2", OrderSide::Buy), ("-2", OrderSide::Sell)] {
            let value = serde_json::json!({
                "dualSidePosition": false,
                "positions": [{
                    "symbol": "BTCUSDT", "positionSide": "BOTH", "positionAmt": amount,
                    "entryPrice": "100"
                }],
                "assets": []
            });
            let mut positions = Vec::new();
            parse_derivatives(
                &value,
                &request,
                MarketType::UsdmFutures,
                "test",
                1,
                &mut positions,
                &mut Vec::new(),
            )
            .unwrap();
            assert_eq!(positions[0].quantity, Decimal::from(2));
            assert_eq!(positions[0].key.side, PositionSide::OneWay);
            assert_eq!(positions[0].net_side, Some(expected));
        }
    }

    #[test]
    fn rejects_spot_market_before_network_access() {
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
            validate_account_request(&request, accepts_usdm),
            Err(AccountDataError::InvalidRequest(_))
        ));
    }
}
