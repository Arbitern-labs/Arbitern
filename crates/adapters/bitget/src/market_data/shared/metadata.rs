//! 将 Bitget 行情产品的合约信息响应解析为统一的 `InstrumentMetadata`。
//! 解析器校验产品状态，并从 JSON 转换交易所精度、合约和费率字段。
//! 网络轮询、行情帧、目录发现和私有交易请求不属于本模块。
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
) -> Result<InstrumentMetadata, BitgetMetadataError> {
    let root: Value = serde_json::from_str(text)?;
    if root["code"] != "00000" {
        return Err(BitgetMetadataError::Server(
            root["msg"].as_str().unwrap_or("unknown error").into(),
        ));
    }
    let item = root["data"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["symbol"] == instrument))
        .ok_or_else(|| BitgetMetadataError::MissingInstrument(instrument.into()))?;
    let status = string(item, "status")?;
    // Only `online` accepts orders; maintain/limit_open/restrictedAPI/offline still publish.
    let trading_status = if status == "online" {
        InstrumentTradingStatus::Trading
    } else {
        InstrumentTradingStatus::Halted
    };
    let time = root["requestTime"]
        .as_i64()
        .map(milliseconds_to_nanoseconds)
        .transpose()?
        .unwrap_or(received);
    let futures = market_type == MarketType::Futures;
    if !futures && market_type != MarketType::Spot {
        return Err(BitgetMetadataError::UnsupportedMarketType);
    }
    let expected_category = if futures { "USDT-FUTURES" } else { "SPOT" };
    if string(item, "category")? != expected_category {
        return Err(DataParseError::implausible("category").into());
    }
    let price_tick = if futures {
        decimal(item, "priceMultiplier")?
    } else {
        decimal_step(integer(item, "pricePrecision")?)?
    };
    let quantity_step = if futures {
        decimal(item, "quantityMultiplier")?
    } else {
        decimal_step(integer(item, "quantityPrecision")?)?
    };
    let metadata = InstrumentMetadata {
        pair: market_pair(Venue::Bitget, market_type, instrument),
        venue: Venue::Bitget,
        market_type,
        instrument: instrument.into(),
        base_asset: string(item, "baseCoin")?,
        quote_asset: string(item, "quoteCoin")?,
        settle_asset: futures.then(|| string(item, "quoteCoin")).transpose()?,
        instrument_kind: if futures {
            InstrumentKind::Perpetual
        } else {
            InstrumentKind::Spot
        },
        contract_multiplier: None,
        contract_multiplier_asset: None,
        price_tick: Some(price_tick),
        quantity_step: Some(quantity_step),
        min_quantity: optional_decimal(item, "minOrderQty")?,
        max_market_quantity: optional_positive_decimal(item, "maxMarketOrderQty")?,
        min_notional: optional_decimal(item, "minOrderAmount")?,
        status,
        trading_status,
        maintenance_margin_tiers: None,
        risk_limit_source: if futures {
            RiskLimitSource::ExchangeFiltersFallback
        } else {
            RiskLimitSource::NotApplicable
        },
        time,
        timeliness: received.saturating_sub(time),
        source: format!("GET /api/v3/market/instruments ({})", market_type.as_str()),
    };
    arb_domain::data_anomaly::validate_instrument(&metadata)?;
    Ok(metadata)
}

fn string(item: &Value, field: &'static str) -> Result<String, BitgetMetadataError> {
    item.get(field)
        .ok_or(BitgetMetadataError::MissingField(field))?
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| DataParseError::unparseable(field).into())
}

fn integer(item: &Value, field: &'static str) -> Result<u32, BitgetMetadataError> {
    let raw = item[field]
        .as_str()
        .ok_or(BitgetMetadataError::MissingField(field))?;
    raw.parse()
        .map_err(|_| BitgetMetadataError::InvalidNumber(field, raw.into()))
}

fn decimal(item: &Value, field: &'static str) -> Result<Decimal, BitgetMetadataError> {
    let raw = item[field]
        .as_str()
        .ok_or(BitgetMetadataError::MissingField(field))?;
    Decimal::from_str(raw).map_err(|_| BitgetMetadataError::InvalidNumber(field, raw.into()))
}

fn optional_decimal(
    item: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, BitgetMetadataError> {
    let Some(raw) = item[field].as_str().filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    Decimal::from_str(raw)
        .map(Some)
        .map_err(|_| BitgetMetadataError::InvalidNumber(field, raw.into()))
}

fn optional_positive_decimal(
    item: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, BitgetMetadataError> {
    Ok(optional_decimal(item, field)?.filter(|value| !value.is_zero()))
}

fn decimal_step(scale: u32) -> Result<Decimal, BitgetMetadataError> {
    if scale > Decimal::MAX_SCALE {
        return Err(BitgetMetadataError::InvalidScale(scale));
    }
    Ok(Decimal::new(1, scale))
}

#[derive(Debug, Error)]
pub(crate) enum BitgetMetadataError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Polling(#[from] PollingError),
    #[error("Bitget server error: {0}")]
    Server(String),
    #[error("Bitget metadata does not contain {0}")]
    MissingInstrument(String),
    #[error("Bitget metadata is missing {0}")]
    MissingField(&'static str),
    #[error("invalid Bitget decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("invalid Bitget precision scale: {0}")]
    InvalidScale(u32),
    #[error("unsupported Bitget metadata market type")]
    UnsupportedMarketType,
    #[error(transparent)]
    Data(#[from] DataParseError),
}

impl BitgetMetadataError {
    pub(crate) fn into_source_error(self) -> adapter_polling::SourceError {
        match self {
            Self::Data(error) => error.into(),
            Self::MissingField(field) => DataParseError::missing(field).into(),
            Self::InvalidNumber(field, _) => DataParseError::unparseable(field).into(),
            Self::InvalidScale(_) => DataParseError::implausible("precision").into(),
            Self::Json(_) => DataParseError::unparseable("response").into(),
            Self::MissingInstrument(_) => DataParseError::missing("instrument").into(),
            error => error.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_category_and_nonpositive_tick_reach_reference_anomaly_path() {
        for (fields, expected) in [
            ("", DataParseError::missing("category")),
            (r#","category":7"#, DataParseError::unparseable("category")),
            (
                r#","category":"USDT-FUTURES","priceMultiplier":"0""#,
                DataParseError::implausible("price_tick"),
            ),
        ] {
            let json = format!(
                r#"{{"code":"00000","data":[{{"symbol":"BTCUSDT","status":"online","baseCoin":"BTC","quoteCoin":"USDT","quantityMultiplier":"0.001"{fields}}}]}}"#
            );
            let error = parse_metadata(&json, MarketType::Futures, "BTCUSDT", 0)
                .unwrap_err()
                .into_source_error();
            assert_eq!(error.downcast_ref::<DataParseError>(), Some(&expected));
        }
    }

    #[test]
    fn parses_futures_catalog_rules() {
        let metadata = parse_metadata(
            r#"{"code":"00000","requestTime":1786966951171,"data":[{"symbol":"BTCUSDT","category":"USDT-FUTURES","baseCoin":"BTC","quoteCoin":"USDT","minOrderQty":"0.0001","priceMultiplier":"0.1","quantityMultiplier":"0.0001","minOrderAmount":"5","maxMarketOrderQty":"220","status":"online"}]}"#,
            MarketType::Futures,
            "BTCUSDT",
            1_786_966_951_000_000_000,
        )
        .unwrap();
        assert_eq!(metadata.price_tick, Some(Decimal::new(1, 1)));
        assert_eq!(metadata.quantity_step, Some(Decimal::new(1, 4)));
        assert_eq!(metadata.max_market_quantity, Some(Decimal::new(220, 0)));
        assert!(metadata.timeliness < 0);
        assert_eq!(
            metadata.time + metadata.timeliness,
            1_786_966_951_000_000_000
        );
    }

    #[test]
    fn derives_spot_steps_from_precisions() {
        let metadata = parse_metadata(
            r#"{"code":"00000","data":[{"symbol":"BTCUSDT","category":"SPOT","baseCoin":"BTC","quoteCoin":"USDT","minOrderQty":"0.000001","pricePrecision":"2","quantityPrecision":"6","minOrderAmount":"1","status":"online"}]}"#,
            MarketType::Spot,
            "BTCUSDT",
            1,
        )
        .unwrap();
        assert_eq!(metadata.price_tick, Some(Decimal::new(1, 2)));
        assert_eq!(metadata.quantity_step, Some(Decimal::new(1, 6)));
    }
}
