//! 将 Kraken Spot 与 Futures 交易品种响应解析为统一的 `InstrumentMetadata`。
//! 校验可交易状态，并从交易所 JSON 转换资产、合约、精度、跳动和费率字段。
//! 网络访问、行情帧、目录刷新和私有交易调用不属于本模块。
use crate::shared::assets::normalize_asset;
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    InstrumentKind, InstrumentMetadata, InstrumentTradingStatus, MarketType, RiskLimitSource,
    Venue, market_pair,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;
use thiserror::Error;

pub(crate) fn parse_futures_metadata(
    text: &str,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, KrakenMetadataError> {
    let root: Value = serde_json::from_str(text)?;
    let item = root["instruments"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["symbol"] == instrument))
        .ok_or_else(|| KrakenMetadataError::MissingInstrument(instrument.into()))?;
    if item["type"] != "flexible_futures" || !crate::shared::assets::is_supported_future(instrument)
    {
        return Err(KrakenMetadataError::InactiveInstrument(instrument.into()));
    }
    let tradeable = item
        .get("tradeable")
        .ok_or(DataParseError::missing("tradeable"))?
        .as_bool()
        .ok_or(DataParseError::unparseable("tradeable"))?;
    // The flag is only sent when the instrument has a post-only restriction.
    let post_only = item.get("postOnly").map_or(Ok(false), |value| {
        value
            .as_bool()
            .ok_or(DataParseError::unparseable("postOnly"))
    })?;
    let base = normalize_asset(&string(item, "base")?);
    let quote = normalize_asset(&string(item, "quote")?);
    let multiplier = number_decimal(item, "contractSize")?;
    let quantity_step = decimal_step(u32_field(item, "contractValueTradePrecision")?)?;
    let status = if !tradeable {
        "untradeable"
    } else if post_only {
        "post_only"
    } else {
        "online"
    };
    Ok(InstrumentMetadata {
        pair: market_pair(Venue::Kraken, MarketType::Futures, instrument),
        venue: Venue::Kraken,
        market_type: MarketType::Futures,
        instrument: instrument.into(),
        base_asset: base.clone(),
        quote_asset: quote.clone(),
        settle_asset: Some(quote),
        instrument_kind: InstrumentKind::Perpetual,
        contract_multiplier: Some(multiplier),
        contract_multiplier_asset: Some(base),
        price_tick: Some(number_decimal(item, "tickSize")?),
        quantity_step: Some(quantity_step),
        min_quantity: Some(quantity_step),
        max_market_quantity: None,
        min_notional: None,
        status: status.into(),
        trading_status: if tradeable {
            InstrumentTradingStatus::Trading
        } else {
            InstrumentTradingStatus::Halted
        },
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
        time: received,
        timeliness: 0,
        source: "GET /derivatives/api/v3/instruments".into(),
    })
}

pub(crate) fn parse_spot_metadata(
    text: &str,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, KrakenMetadataError> {
    let root: Value = serde_json::from_str(text)?;
    if root["error"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(KrakenMetadataError::Server(root["error"].to_string()));
    }
    let item = root["result"]
        .as_object()
        .and_then(|items| {
            items.values().find(|item| {
                item["altname"] == instrument || item["wsname"].as_str() == Some(instrument)
            })
        })
        .ok_or_else(|| KrakenMetadataError::MissingInstrument(instrument.into()))?;
    let status = string(item, "status")?;
    if !matches!(
        status.as_str(),
        "online"
            | "reduce_only"
            | "cancel_only"
            | "post_only"
            | "limit_only"
            | "maintenance"
            | "delisted"
    ) {
        return Err(DataParseError::unparseable("status").into());
    }
    // cancel_only, post_only, limit_only, maintenance and delisted all close market orders.
    let trading_status = if matches!(status.as_str(), "online" | "reduce_only") {
        InstrumentTradingStatus::Trading
    } else {
        InstrumentTradingStatus::Halted
    };
    let wsname = string(item, "wsname")?;
    let (base, quote) = wsname
        .split_once('/')
        .ok_or_else(|| KrakenMetadataError::InvalidPair(wsname.clone()))?;
    let base = normalize_asset(base);
    let quote = normalize_asset(quote);
    let quantity_step = decimal_step(u32_field(item, "lot_decimals")?)?;
    Ok(InstrumentMetadata {
        pair: market_pair(Venue::Kraken, MarketType::Spot, instrument),
        venue: Venue::Kraken,
        market_type: MarketType::Spot,
        instrument: instrument.into(),
        base_asset: base,
        quote_asset: quote,
        settle_asset: None,
        instrument_kind: InstrumentKind::Spot,
        contract_multiplier: None,
        contract_multiplier_asset: None,
        price_tick: Some(decimal(item, "tick_size")?),
        quantity_step: Some(quantity_step),
        min_quantity: Some(decimal(item, "ordermin")?),
        max_market_quantity: None,
        min_notional: Some(decimal(item, "costmin")?),
        status,
        trading_status,
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::NotApplicable,
        time: received,
        timeliness: 0,
        source: "GET /0/public/AssetPairs".into(),
    })
}

fn string(item: &Value, field: &'static str) -> Result<String, KrakenMetadataError> {
    Ok(item
        .get(field)
        .ok_or(DataParseError::missing(field))?
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or(DataParseError::unparseable(field))?)
}

fn decimal(item: &Value, field: &'static str) -> Result<Decimal, KrakenMetadataError> {
    let raw = item
        .get(field)
        .ok_or(DataParseError::missing(field))?
        .as_str()
        .ok_or(DataParseError::unparseable(field))?;
    Decimal::from_str(raw).map_err(|_| KrakenMetadataError::InvalidNumber(field, raw.into()))
}

fn number_decimal(item: &Value, field: &'static str) -> Result<Decimal, KrakenMetadataError> {
    let raw = item
        .get(field)
        .ok_or(DataParseError::missing(field))?
        .to_string();
    Decimal::from_str(&raw).map_err(|_| KrakenMetadataError::InvalidNumber(field, raw))
}

fn u32_field(item: &Value, field: &'static str) -> Result<u32, KrakenMetadataError> {
    Ok(item
        .get(field)
        .ok_or(DataParseError::missing(field))?
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .ok_or(DataParseError::unparseable(field))?)
}

fn decimal_step(scale: u32) -> Result<Decimal, KrakenMetadataError> {
    if scale > Decimal::MAX_SCALE {
        return Err(KrakenMetadataError::InvalidScale(scale));
    }
    Ok(Decimal::new(1, scale))
}

#[derive(Debug, Error)]
pub(crate) enum KrakenMetadataError {
    #[error(transparent)]
    Data(#[from] DataParseError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("Kraken server error: {0}")]
    Server(String),
    #[error("Kraken metadata does not contain {0}")]
    MissingInstrument(String),
    #[error("Kraken instrument is not a supported perpetual product: {0}")]
    InactiveInstrument(String),
    #[error("invalid Kraken decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("invalid Kraken decimal scale: {0}")]
    InvalidScale(u32),
    #[error("invalid Kraken pair: {0}")]
    InvalidPair(String),
}

impl KrakenMetadataError {
    pub(crate) fn into_poll_error(self) -> adapter_polling::SourceError {
        let error = match self {
            Self::Data(error) => error,
            Self::Json(_) => DataParseError::unparseable("metadata"),
            Self::MissingInstrument(_) => DataParseError::missing("instrument"),
            Self::InvalidScale(_) => DataParseError::implausible("quantity_step"),
            Self::InvalidNumber(field, _) => DataParseError::unparseable(field),
            Self::InvalidPair(_) => DataParseError::unparseable("wsname"),
            Self::InactiveInstrument(_) => DataParseError::implausible("type"),
            other @ Self::Server(_) => return other.into(),
        };
        error.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_tradeable_is_a_metadata_anomaly() {
        let error = parse_futures_metadata(
            r#"{"instruments":[{"symbol":"PF_XBTUSD","type":"flexible_futures"}]}"#,
            "PF_XBTUSD",
            1,
        )
        .unwrap_err()
        .into_poll_error();
        assert_eq!(
            error.downcast_ref::<DataParseError>(),
            Some(&DataParseError::missing("tradeable"))
        );
    }

    #[test]
    fn parses_futures_catalog_rules() {
        let metadata = parse_futures_metadata(
            r#"{"instruments":[{"symbol":"PF_XBTUSD","type":"flexible_futures","tickSize":1,"contractSize":1,"tradeable":true,"postOnly":false,"contractValueTradePrecision":4,"base":"BTC","quote":"USD"}]}"#,
            "PF_XBTUSD",
            1,
        )
        .unwrap();
        assert_eq!(metadata.price_tick, Some(Decimal::ONE));
        assert_eq!(metadata.quantity_step, Some(Decimal::new(1, 4)));
    }

    #[test]
    fn parses_spot_catalog_rules() {
        let metadata = parse_spot_metadata(
            r#"{"error":[],"result":{"XXBTZUSD":{"altname":"XBTUSD","wsname":"XBT/USD","lot_decimals":8,"ordermin":"0.00005","costmin":"0.5","tick_size":"0.1","status":"online"}}}"#,
            "XBTUSD",
            1,
        )
        .unwrap();
        assert_eq!(metadata.base_asset, "BTC");
        assert_eq!(metadata.price_tick, Some(Decimal::new(1, 1)));
        assert_eq!(metadata.min_notional, Some(Decimal::new(5, 1)));
    }
}
