//! Binance Stock/Equity 公共行情轮询 Adapter 与目录解析实现。
//!
//! 本模块实现 `PublicMarketSource`，按 watched instruments 获取股票目录元数据并输出统一行情；
//! 全量目录读取使用共享目录超时，不继承常规行情请求的短超时。
//! 实时 BBO/LastPrice 由专用 Equity WebSocket 会话 `ws` 提供，账户私有流和订单执行不属于这里。

use super::ws::run_equity_stream;
use crate::shared::PUBLIC_CATALOG_TIMEOUT;
use adapter_polling::{
    LifecycleReporter, PollGroup, PollingAdapter, PublicMarketSource, SourceError,
};
use arb_domain::{
    InstrumentKind, InstrumentMetadata, InstrumentTradingStatus, MarketFrame, MarketType,
    RiskLimitSource, Subscription, Venue, market_pair,
};
use arb_ports::AdapterStatus;
use async_trait::async_trait;
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::HashSet, str::FromStr};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const EQUITY_EXCHANGE_INFO_URL: &str =
    "https://www.binance.com/bapi/equity/v2/public/equity/symbol/get-exchange-info";
const TOKENISED_ASSETS_URL: &str =
    "https://www.binance.com/bapi/asset/v2/public/asset/asset/get-tokenised-asset";
pub type BinanceStockMarketDataAdapter = PollingAdapter<BinanceStockSource>;

#[must_use]
pub fn new(status: mpsc::Sender<AdapterStatus>) -> BinanceStockMarketDataAdapter {
    PollingAdapter::new(BinanceStockSource, status)
}

#[derive(Default)]
pub struct BinanceStockSource;

#[async_trait]
impl PublicMarketSource for BinanceStockSource {
    fn venue(&self) -> Venue {
        Venue::Binance
    }

    fn market_type(&self) -> MarketType {
        MarketType::Stock
    }

    fn source_name(&self) -> &'static str {
        "Binance Equity price and quote WebSocket streams"
    }

    fn has_auxiliary_fields(&self) -> bool {
        false
    }

    fn has_realtime_stream(&self) -> bool {
        true
    }

    fn has_watched_poll(&self, _group: PollGroup) -> bool {
        false
    }

    async fn stream(
        &self,
        desired_rx: watch::Receiver<HashSet<Subscription>>,
        market_tx: mpsc::Sender<MarketFrame>,
        lifecycle: LifecycleReporter,
        shutdown: CancellationToken,
    ) -> Result<(), SourceError> {
        run_equity_stream(desired_rx, market_tx, lifecycle, shutdown).await
    }

    async fn poll(
        &self,
        _client: &Client,
        _subscriptions: &HashSet<Subscription>,
        _received: i64,
        _group: PollGroup,
    ) -> Result<Vec<MarketFrame>, SourceError> {
        Ok(Vec::new())
    }

    async fn fetch_instrument_metadata(
        &self,
        client: &Client,
        subscription: &Subscription,
        received: i64,
    ) -> Result<InstrumentMetadata, SourceError> {
        let (exchange_info, tokenised_assets) = tokio::try_join!(
            fetch_text(client, EQUITY_EXCHANGE_INFO_URL),
            fetch_text(client, TOKENISED_ASSETS_URL),
        )?;
        parse_stock_metadata(
            &exchange_info,
            &tokenised_assets,
            &subscription.instrument,
            received,
        )
        .map_err(|error| -> SourceError {
            use arb_domain::data_anomaly::DataParseError;
            match error {
                BinanceStockError::Data(error) => Box::new(error),
                BinanceStockError::MissingField(field) => Box::new(DataParseError::missing(field)),
                BinanceStockError::InvalidNumber(field, _) => {
                    Box::new(DataParseError::unparseable(field))
                }
                BinanceStockError::MissingInstrument(_) => {
                    Box::new(DataParseError::missing("symbol"))
                }
                other => Box::new(other),
            }
        })
    }
}

async fn fetch_text(client: &Client, url: &str) -> Result<String, reqwest::Error> {
    client
        .get(url)
        .timeout(PUBLIC_CATALOG_TIMEOUT)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await
}

fn parse_stock_metadata(
    exchange_info: &str,
    tokenised_assets: &str,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, BinanceStockError> {
    let exchange_info: Value = serde_json::from_str(exchange_info)?;
    let item = exchange_info["data"]["syms"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["s"] == instrument))
        .ok_or_else(|| BinanceStockError::MissingInstrument(instrument.into()))?;
    let tokenised_assets: Value = serde_json::from_str(tokenised_assets)?;
    let is_tokenised = tokenised_assets["data"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["uq"] == instrument));
    if !is_tokenised {
        return Err(BinanceStockError::NotTokenised(instrument.into()));
    }
    let tradability = required_text(item, "tr")?;
    let trading_status = match tradability {
        "BUY_SELL" | "OFFMARKET" => InstrumentTradingStatus::Trading,
        "BUY" | "SELL" | "NONE" => InstrumentTradingStatus::Halted,
        _ => return Err(arb_domain::data_anomaly::DataParseError::unparseable("tr").into()),
    };
    let fractionable = item["fr"].as_bool().ok_or_else(|| {
        if item.get("fr").is_none() {
            arb_domain::data_anomaly::DataParseError::missing("fr")
        } else {
            arb_domain::data_anomaly::DataParseError::unparseable("fr")
        }
    })?;
    let metadata = InstrumentMetadata {
        pair: market_pair(Venue::Binance, MarketType::Stock, instrument),
        venue: Venue::Binance,
        market_type: MarketType::Stock,
        instrument: instrument.into(),
        base_asset: instrument.into(),
        quote_asset: "USDT".into(),
        settle_asset: Some("USDT".into()),
        instrument_kind: InstrumentKind::Equity,
        contract_multiplier: None,
        contract_multiplier_asset: None,
        price_tick: Some(required_decimal(item, "ts")?),
        quantity_step: Some(if fractionable {
            required_decimal(item, "ss")?
        } else {
            Decimal::ONE
        }),
        // Equity rules can omit order-size bounds for products that use only step and notional.
        min_quantity: item
            .get("mnq")
            .filter(|raw| !raw.is_null())
            .map(|raw| value_decimal(Some(raw), "mnq"))
            .transpose()?,
        max_market_quantity: item
            .get("mxq")
            .filter(|raw| !raw.is_null())
            .map(|raw| value_decimal(Some(raw), "mxq"))
            .transpose()?,
        min_notional: Some(required_decimal(item, "mnn")?),
        status: if tradability == "BUY_SELL" {
            "TRADING"
        } else {
            tradability
        }
        .into(),
        // OFFMARKET is the regular closed session, not a delisting; session hours gate trading.
        trading_status,
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::NotApplicable,
        time: received,
        timeliness: 0,
        source: "GET Binance Equity exchange-info + tokenised-assets".into(),
    };
    arb_domain::data_anomaly::validate_instrument(&metadata)?;
    Ok(metadata)
}

fn required_text<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, BinanceStockError> {
    value[field]
        .as_str()
        .ok_or(BinanceStockError::MissingField(field))
}

fn required_decimal(value: &Value, field: &'static str) -> Result<Decimal, BinanceStockError> {
    value_decimal(value.get(field), field)
}

fn value_decimal(value: Option<&Value>, field: &'static str) -> Result<Decimal, BinanceStockError> {
    let value = value.ok_or(BinanceStockError::MissingField(field))?;
    let raw = value
        .as_str()
        .map_or_else(|| value.to_string(), ToOwned::to_owned);
    Decimal::from_str(&raw).map_err(|_| BinanceStockError::InvalidNumber(field, raw))
}

#[derive(Debug, Error)]
enum BinanceStockError {
    #[error(transparent)]
    Data(#[from] arb_domain::data_anomaly::DataParseError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("Binance Equity response does not contain {0}")]
    MissingInstrument(String),
    #[error("Binance Equity instrument {0} is not in the tokenised-asset catalog")]
    NotTokenised(String),
    #[error("Binance Equity response is missing {0}")]
    MissingField(&'static str),
    #[error("invalid Binance Equity decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_has_no_rest_watched_lane() {
        let source = BinanceStockSource;
        assert!(!source.has_watched_poll(PollGroup::Price));
        assert!(!source.has_watched_poll(PollGroup::Auxiliary));
    }

    #[test]
    fn accepts_only_tokenised_equity_catalog_entries() {
        let metadata = parse_stock_metadata(
            r#"{"code":"000000","data":{"syms":[{"s":"arbitern","tr":"BUY_SELL","fr":true,"ts":"0.01","ss":"0.000000001","mnq":null,"mxq":"1000000","mnn":"5"}]}}"#,
            r#"{"code":"000000","data":[{"uq":"arbitern"}]}"#,
            "arbitern",
            1,
        )
        .unwrap();
        assert_eq!(metadata.instrument_kind, InstrumentKind::Equity);
        assert_eq!(metadata.instrument, "arbitern");
        assert_eq!(metadata.price_tick, Some(Decimal::new(1, 2)));

        assert!(matches!(
            parse_stock_metadata(
                r#"{"code":"000000","data":{"syms":[{"s":"AAPL","tr":"BUY_SELL","fr":false,"ts":"0.01","ss":"0.1","mnn":"5"}]}}"#,
                r#"{"code":"000000","data":[{"uq":"arbitern"}]}"#,
                "AAPL",
                1,
            ),
            Err(BinanceStockError::NotTokenised(_))
        ));
    }
}
