//! 将 Bybit 行情产品的交易品种信息响应解析为统一的 `InstrumentMetadata`。
//! 校验线性 Futures/Spot 交易品种状态，并从 JSON 转换交易所精度、合约和费率字段。
//! HTTP 轮询、行情帧、目录发现和私有交易调用不属于本模块。
use adapter_polling::{PollingError, milliseconds_to_nanoseconds};
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    InstrumentKind, InstrumentMetadata, InstrumentTradingStatus, MarketType, RiskLimitSource,
    Venue, market_pair,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;
use thiserror::Error;

pub(crate) fn parse_metadata(
    text: &str,
    market_type: MarketType,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, BybitMetadataError> {
    let root: Value = serde_json::from_str(text)?;
    if root["retCode"].as_i64() != Some(0) {
        return Err(BybitMetadataError::Server(
            root["retMsg"].as_str().unwrap_or("unknown error").into(),
        ));
    }
    let item = root["result"]["list"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["symbol"] == instrument))
        .ok_or_else(|| BybitMetadataError::MissingInstrument(instrument.into()))?;
    let status = string(item, "status")?;
    // Only `Trading` accepts orders; PreLaunch, Delivering and Closed still publish metadata.
    let trading_status = if status == "Trading" {
        InstrumentTradingStatus::Trading
    } else {
        InstrumentTradingStatus::Halted
    };
    let time = root["time"]
        .as_i64()
        .map(milliseconds_to_nanoseconds)
        .transpose()?
        .unwrap_or(received);
    let lot = &item["lotSizeFilter"];
    let (kind, settle_asset, quantity_step, min_notional, contract_multiplier) = match market_type {
        MarketType::Futures => (
            instrument_kind(item, market_type)?,
            Some(string(item, "settleCoin")?),
            decimal(lot, "qtyStep")?,
            Some(decimal(lot, "minNotionalValue")?),
            None,
        ),
        MarketType::Spot => (
            InstrumentKind::Spot,
            None,
            decimal(lot, "basePrecision")?,
            Some(decimal(lot, "minOrderAmt")?),
            None,
        ),
        _ => return Err(BybitMetadataError::UnsupportedMarketType),
    };
    let max_market_quantity =
        optional_decimal(lot, "maxMktOrderQty")?.or(optional_decimal(lot, "maxMarketOrderQty")?);
    Ok(InstrumentMetadata {
        pair: market_pair(Venue::Bybit, market_type, instrument),
        venue: Venue::Bybit,
        market_type,
        instrument: instrument.into(),
        base_asset: string(item, "baseCoin")?,
        quote_asset: string(item, "quoteCoin")?,
        settle_asset,
        instrument_kind: kind,
        contract_multiplier,
        contract_multiplier_asset: contract_multiplier
            .map(|_| string(item, "quoteCoin"))
            .transpose()?,
        price_tick: Some(decimal(&item["priceFilter"], "tickSize")?),
        quantity_step: Some(quantity_step),
        // Spot's minOrderQty is deprecated. The quote minimum applies to Spot.
        min_quantity: if market_type == MarketType::Futures {
            Some(decimal(lot, "minOrderQty")?)
        } else {
            optional_decimal(lot, "minOrderQty")?
        },
        max_market_quantity,
        min_notional,
        status,
        trading_status,
        maintenance_margin_tiers: None,
        risk_limit_source: if market_type == MarketType::Futures {
            RiskLimitSource::ExchangeFiltersFallback
        } else {
            RiskLimitSource::NotApplicable
        },
        time,
        timeliness: received.saturating_sub(time),
        source: format!("GET /v5/market/instruments-info ({})", market_type.as_str()),
    })
}

pub(crate) fn instrument_kind(
    item: &Value,
    market_type: MarketType,
) -> Result<InstrumentKind, BybitMetadataError> {
    match market_type {
        MarketType::Futures => {
            let contract_type = string(item, "contractType")?;
            Ok(if contract_type.ends_with("Perpetual") {
                InstrumentKind::Perpetual
            } else {
                InstrumentKind::Delivery
            })
        }
        MarketType::Spot => Ok(InstrumentKind::Spot),
        _ => Err(BybitMetadataError::UnsupportedMarketType),
    }
}

fn string(item: &Value, field: &'static str) -> Result<String, BybitMetadataError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or(BybitMetadataError::MissingField(field))
}

fn decimal(item: &Value, field: &'static str) -> Result<Decimal, BybitMetadataError> {
    let raw = item[field]
        .as_str()
        .ok_or(BybitMetadataError::MissingField(field))?;
    Decimal::from_str(raw).map_err(|_| BybitMetadataError::InvalidNumber(field, raw.into()))
}

fn optional_decimal(
    item: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, BybitMetadataError> {
    let Some(raw) = item[field].as_str().filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    Decimal::from_str(raw)
        .map(Some)
        .map_err(|_| BybitMetadataError::InvalidNumber(field, raw.into()))
}

#[derive(Debug, Error)]
pub(crate) enum BybitMetadataError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("Bybit server error: {0}")]
    Server(String),
    #[error("Bybit metadata does not contain {0}")]
    MissingInstrument(String),
    #[error("Bybit metadata is missing {0}")]
    MissingField(&'static str),
    #[error("invalid Bybit decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("unsupported Bybit metadata market type")]
    UnsupportedMarketType,
}

impl BybitMetadataError {
    pub(crate) fn into_source_error(self) -> adapter_polling::SourceError {
        match self {
            Self::MissingField(field) => DataParseError::missing(field).into(),
            Self::InvalidNumber(field, _) => DataParseError::unparseable(field).into(),
            Self::MissingInstrument(_) => DataParseError::missing("instrument").into(),
            Self::Json(_) => DataParseError::unparseable("response").into(),
            error => error.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linear_catalog_rules() {
        let metadata = parse_metadata(
            r#"{"retCode":0,"retMsg":"OK","time":1786966950762,"result":{"list":[{"symbol":"BTCUSDT","contractType":"LinearPerpetual","status":"Trading","baseCoin":"BTC","quoteCoin":"USDT","settleCoin":"USDT","priceFilter":{"tickSize":"0.10"},"lotSizeFilter":{"minOrderQty":"0.001","qtyStep":"0.001","maxMktOrderQty":"150","minNotionalValue":"5"}}]}}"#,
            MarketType::Futures,
            "BTCUSDT",
            1_786_966_950_000_000_000,
        )
        .unwrap();
        assert_eq!(metadata.price_tick, Some(Decimal::new(1, 1)));
        assert_eq!(metadata.quantity_step, Some(Decimal::new(1, 3)));
        assert_eq!(metadata.min_notional, Some(Decimal::new(5, 0)));
        assert_eq!(metadata.status, "Trading");
        assert!(metadata.timeliness < 0);
        assert_eq!(
            metadata.time + metadata.timeliness,
            1_786_966_950_000_000_000
        );
    }

    #[test]
    fn non_trading_symbol_publishes_halted_metadata() {
        let metadata = parse_metadata(
            r#"{"retCode":0,"result":{"list":[{"symbol":"BTCUSDT","contractType":"LinearPerpetual","status":"Closed","baseCoin":"BTC","quoteCoin":"USDT","settleCoin":"USDT","priceFilter":{"tickSize":"0.10"},"lotSizeFilter":{"minOrderQty":"0.001","qtyStep":"0.001","minNotionalValue":"5"}}]}}"#,
            MarketType::Futures,
            "BTCUSDT",
            1,
        )
        .unwrap();
        assert_eq!(metadata.status, "Closed");
        assert_eq!(metadata.trading_status, InstrumentTradingStatus::Halted);
    }

    #[test]
    fn classifies_linear_delivery_contracts() {
        let metadata = parse_metadata(
            r#"{"retCode":0,"retMsg":"OK","time":1786966950762,"result":{"list":[{"symbol":"BTCUSDT-30JUN27","contractType":"LinearFutures","status":"Trading","baseCoin":"BTC","quoteCoin":"USDT","settleCoin":"USDT","priceFilter":{"tickSize":"0.10"},"lotSizeFilter":{"minOrderQty":"0.001","qtyStep":"0.001","maxMktOrderQty":"150","minNotionalValue":"5"}}]}}"#,
            MarketType::Futures,
            "BTCUSDT-30JUN27",
            1_786_966_950_000_000_000,
        )
        .unwrap();
        assert_eq!(metadata.instrument_kind, InstrumentKind::Delivery);
    }
}
