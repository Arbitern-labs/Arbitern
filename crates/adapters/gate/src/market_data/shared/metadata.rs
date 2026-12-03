//! 将 Gate 各产品的合约、现货、股票和 `CrossEx` 规则响应解析为统一 `InstrumentMetadata`。
//! 输入单个 instrument 的 JSON 与接收时间，输出交易状态、价格/数量步长、乘数和结算信息。
//! 本模块不轮询价格、不管理订阅，也不负责目录批量获取或下单校验。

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
) -> Result<InstrumentMetadata, GateMetadataError> {
    let item: Value = serde_json::from_str(text)?;
    if item["name"] != instrument {
        return Err(GateMetadataError::MissingInstrument(instrument.into()));
    }
    // A contract in delisting still reports `trading`; surface the delisting as the status.
    let status = if item["in_delisting"].as_bool().unwrap_or(false) {
        "in_delisting".to_owned()
    } else {
        string(&item, "status")?
    };
    let trading_status = if status == "trading" {
        InstrumentTradingStatus::Trading
    } else {
        InstrumentTradingStatus::Halted
    };
    let base = instrument
        .split_once('_')
        .map(|(base, _)| base.to_owned())
        .ok_or(GateMetadataError::InvalidInstrument(instrument.into()))?;
    let quote = instrument
        .rsplit_once('_')
        .map(|(_, quote)| quote.to_owned())
        .ok_or(GateMetadataError::InvalidInstrument(instrument.into()))?;
    let multiplier = decimal(&item, "quanto_multiplier")?;
    let decimal_contract_factor = if item["enable_decimal"].as_bool() == Some(true) {
        Decimal::new(1, 1)
    } else {
        Decimal::ONE
    };
    let quantity_step = multiplier
        .checked_mul(decimal_contract_factor)
        .ok_or(GateMetadataError::DecimalOverflow)?;
    Ok(InstrumentMetadata {
        pair: market_pair(Venue::Gate, MarketType::Futures, instrument),
        venue: Venue::Gate,
        market_type: MarketType::Futures,
        instrument: instrument.into(),
        base_asset: base.clone(),
        quote_asset: quote.clone(),
        settle_asset: Some(quote),
        instrument_kind: InstrumentKind::Perpetual,
        contract_multiplier: Some(multiplier),
        contract_multiplier_asset: Some(base),
        price_tick: Some(decimal(&item, "order_price_round")?),
        quantity_step: Some(quantity_step),
        min_quantity: None,
        max_market_quantity: None,
        min_notional: Some(Decimal::ZERO),
        status,
        trading_status,
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
        time: received,
        timeliness: 0,
        source: "GET /futures/usdt/contracts/{contract}".into(),
    })
}

pub(crate) fn parse_spot_metadata(
    text: &str,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, GateMetadataError> {
    let item: Value = serde_json::from_str(text)?;
    if item["id"] != instrument {
        return Err(GateMetadataError::MissingInstrument(instrument.into()));
    }
    let status = string(&item, "trade_status")?;
    // buyable/sellable keep one side open; only `untradable` closes the pair.
    let trading_status = if matches!(status.as_str(), "tradable" | "buyable" | "sellable") {
        InstrumentTradingStatus::Trading
    } else {
        InstrumentTradingStatus::Halted
    };
    Ok(InstrumentMetadata {
        pair: market_pair(Venue::Gate, MarketType::Spot, instrument),
        venue: Venue::Gate,
        market_type: MarketType::Spot,
        instrument: instrument.into(),
        base_asset: string(&item, "base")?,
        quote_asset: string(&item, "quote")?,
        settle_asset: None,
        instrument_kind: InstrumentKind::Spot,
        contract_multiplier: None,
        contract_multiplier_asset: None,
        price_tick: Some(decimal_step(integer_u32(&item, "precision")?)?),
        quantity_step: Some(decimal_step(integer_u32(&item, "amount_precision")?)?),
        min_quantity: optional_decimal(&item, "min_base_amount")?,
        max_market_quantity: optional_decimal(&item, "market_order_max_stock")?
            .or(optional_decimal(&item, "max_base_amount")?),
        min_notional: optional_decimal(&item, "min_quote_amount")?,
        status,
        trading_status,
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::NotApplicable,
        time: received,
        timeliness: 0,
        source: "GET /spot/currency_pairs/{currency_pair}".into(),
    })
}

pub(crate) fn parse_stock_metadata(
    text: &str,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, GateMetadataError> {
    let root: Value = serde_json::from_str(text)?;
    let item = root["data"]["list"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["symbol"] == instrument))
        .ok_or_else(|| GateMetadataError::MissingInstrument(instrument.into()))?;
    let status = string(item, "trade_status")?;
    if status == "closed" || item["trade_mode"].as_i64() == Some(0) {
        return Err(GateMetadataError::InactiveInstrument {
            instrument: instrument.into(),
            status,
        });
    }
    let quote_asset = string(item, "quote_currency")?;
    let settle_asset = string(item, "settlement_currency")?;
    if quote_asset != settle_asset {
        return Err(GateMetadataError::UnsupportedSettlement {
            quote: quote_asset,
            settle: settle_asset,
        });
    }
    let time = root["timestamp"]
        .as_i64()
        .and_then(|value| value.checked_mul(1_000_000))
        .unwrap_or(received);
    Ok(InstrumentMetadata {
        pair: market_pair(Venue::Gate, MarketType::Stock, instrument),
        venue: Venue::Gate,
        market_type: MarketType::Stock,
        instrument: instrument.into(),
        base_asset: instrument.into(),
        quote_asset: quote_asset.clone(),
        settle_asset: Some(quote_asset),
        instrument_kind: InstrumentKind::Equity,
        contract_multiplier: None,
        contract_multiplier_asset: None,
        price_tick: Some(decimal_step(integer_u32(item, "price_precision")?)?),
        quantity_step: Some(decimal(item, "step_order_volume")?),
        min_quantity: optional_decimal(item, "min_order_volume")?,
        max_market_quantity: optional_decimal(item, "max_order_volume")?,
        min_notional: None,
        status,
        // Closed sessions are still rejected above; their meaning (session vs delisting) is unverified.
        trading_status: InstrumentTradingStatus::Trading,
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::NotApplicable,
        time,
        timeliness: received.saturating_sub(time),
        source: "GET /stock/symbols/detail".into(),
    })
}

pub(crate) fn parse_cross_ex_metadata(
    text: &str,
    market_type: MarketType,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, GateMetadataError> {
    let root: Value = serde_json::from_str(text)?;
    let item = root
        .as_array()
        .and_then(|items| items.iter().find(|item| item["symbol"] == instrument))
        .ok_or_else(|| GateMetadataError::MissingInstrument(instrument.into()))?;
    let expected_business = match market_type {
        MarketType::Futures => "FUTURE",
        MarketType::Spot => "SPOT",
        _ => return Err(GateMetadataError::UnsupportedMarketType),
    };
    if item["business_type"] != expected_business {
        return Err(GateMetadataError::WrongBusinessType(instrument.into()));
    }
    let status = string(item, "state")?;
    let delist_time = item["delist_time"]
        .as_str()
        .unwrap_or("0")
        .parse::<i64>()
        .map_err(|_| {
            GateMetadataError::InvalidNumber("delist_time", item["delist_time"].to_string())
        })?;
    // A scheduled delist time closes the product even while it still reports `live`.
    let status = if delist_time != 0 {
        "delisting".to_owned()
    } else {
        status
    };
    let trading_status = if status == "live" {
        InstrumentTradingStatus::Trading
    } else {
        InstrumentTradingStatus::Halted
    };
    let mut parts = instrument.rsplit('_');
    let quote = parts
        .next()
        .ok_or_else(|| GateMetadataError::InvalidInstrument(instrument.into()))?;
    let base = parts
        .next()
        .ok_or_else(|| GateMetadataError::InvalidInstrument(instrument.into()))?;
    Ok(InstrumentMetadata {
        pair: market_pair(Venue::GateCrossEx, market_type, instrument),
        venue: Venue::GateCrossEx,
        market_type,
        instrument: instrument.into(),
        base_asset: base.into(),
        quote_asset: quote.into(),
        settle_asset: (market_type == MarketType::Futures).then(|| quote.into()),
        instrument_kind: if market_type == MarketType::Futures {
            InstrumentKind::Perpetual
        } else {
            InstrumentKind::Spot
        },
        contract_multiplier: optional_decimal(item, "contract_size")?,
        contract_multiplier_asset: optional_decimal(item, "contract_size")?.map(|_| base.into()),
        price_tick: optional_decimal(item, "tick_size")?,
        quantity_step: optional_decimal(item, "lot_size")?,
        min_quantity: optional_decimal(item, "min_size")?,
        max_market_quantity: optional_decimal(item, "max_market_size")?,
        min_notional: optional_decimal(item, "min_notional")?,
        status,
        trading_status,
        maintenance_margin_tiers: None,
        risk_limit_source: if market_type == MarketType::Futures {
            RiskLimitSource::ExchangeFiltersFallback
        } else {
            RiskLimitSource::NotApplicable
        },
        time: received,
        timeliness: 0,
        source: "GET /crossex/rule/symbols".into(),
    })
}

fn string(item: &Value, field: &'static str) -> Result<String, GateMetadataError> {
    item[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or(GateMetadataError::MissingField(field))
}

fn decimal(item: &Value, field: &'static str) -> Result<Decimal, GateMetadataError> {
    optional_decimal(item, field)?.ok_or(GateMetadataError::MissingField(field))
}

fn optional_decimal(
    item: &Value,
    field: &'static str,
) -> Result<Option<Decimal>, GateMetadataError> {
    let Some(raw) = item[field].as_str().filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    Decimal::from_str(raw)
        .map(Some)
        .map_err(|_| GateMetadataError::InvalidNumber(field, raw.into()))
}

fn integer_u32(item: &Value, field: &'static str) -> Result<u32, GateMetadataError> {
    item[field]
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .ok_or(GateMetadataError::MissingField(field))
}

fn decimal_step(scale: u32) -> Result<Decimal, GateMetadataError> {
    if scale > Decimal::MAX_SCALE {
        return Err(GateMetadataError::InvalidScale(scale));
    }
    Ok(Decimal::new(1, scale))
}

#[derive(Debug, Error)]
pub(crate) enum GateMetadataError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("Gate metadata does not contain {0}")]
    MissingInstrument(String),
    #[error("Gate instrument {instrument} is not tradable: {status}")]
    InactiveInstrument { instrument: String, status: String },
    #[error("Gate metadata is missing {0}")]
    MissingField(&'static str),
    #[error("invalid Gate decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
    #[error("invalid Gate precision scale: {0}")]
    InvalidScale(u32),
    #[error("invalid Gate instrument: {0}")]
    InvalidInstrument(String),
    #[error("Gate CrossEx symbol has wrong business type: {0}")]
    WrongBusinessType(String),
    #[error("unsupported Gate metadata market type")]
    UnsupportedMarketType,
    #[error("Gate Stock quote/settlement mismatch: {quote}/{settle}")]
    UnsupportedSettlement { quote: String, settle: String },
    #[error("Gate metadata decimal arithmetic overflow")]
    DecimalOverflow,
}

impl GateMetadataError {
    pub(crate) fn into_source_error(self) -> adapter_polling::SourceError {
        match self {
            Self::MissingField(field) => DataParseError::missing(field).into(),
            Self::InvalidNumber(field, _) => DataParseError::unparseable(field).into(),
            Self::MissingInstrument(_) => DataParseError::missing("instrument").into(),
            Self::Json(_) => DataParseError::unparseable("response").into(),
            Self::InvalidScale(_) => DataParseError::implausible("precision").into(),
            Self::DecimalOverflow => DataParseError::implausible("contract_multiplier").into(),
            Self::WrongBusinessType(_) => DataParseError::implausible("business_type").into(),
            error => error.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gate_futures_rules_in_base_units() {
        let metadata = parse_futures_metadata(
            r#"{"name":"BTC_USDT","status":"trading","in_delisting":false,"quanto_multiplier":"0.0001","order_price_round":"0.1","enable_decimal":false}"#,
            "BTC_USDT",
            1,
        )
        .unwrap();
        assert_eq!(metadata.contract_multiplier, Some(Decimal::new(1, 4)));
        assert_eq!(metadata.quantity_step, Some(Decimal::new(1, 4)));
        assert_eq!(metadata.min_quantity, None);
        assert_eq!(metadata.max_market_quantity, None);
        assert_eq!(metadata.min_notional, Some(Decimal::ZERO));

        let decimal_contract = parse_futures_metadata(
            r#"{"name":"BTC_USDT","status":"trading","in_delisting":false,"quanto_multiplier":"0.0001","order_price_round":"0.1","enable_decimal":true}"#,
            "BTC_USDT",
            1,
        )
        .unwrap();
        assert_eq!(decimal_contract.quantity_step, Some(Decimal::new(1, 5)));
    }

    #[test]
    fn parses_cross_ex_rules_and_marks_delisting_symbol_halted() {
        let live = r#"[{"symbol":"GATE_SPOT_BTC_USDT","business_type":"SPOT","state":"live","min_size":"0.000001","min_notional":"3","lot_size":"0.000001","tick_size":"0.1","max_market_size":"5000000","contract_size":null,"delist_time":"0"}]"#;
        let metadata =
            parse_cross_ex_metadata(live, MarketType::Spot, "GATE_SPOT_BTC_USDT", 1).unwrap();
        assert_eq!(metadata.min_notional, Some(Decimal::new(3, 0)));
        assert_eq!(metadata.trading_status, InstrumentTradingStatus::Trading);

        let delisted = live.replace("\"0\"", "\"1787000000000\"");
        let metadata =
            parse_cross_ex_metadata(&delisted, MarketType::Spot, "GATE_SPOT_BTC_USDT", 1).unwrap();
        assert_eq!(metadata.status, "delisting");
        assert_eq!(metadata.trading_status, InstrumentTradingStatus::Halted);
    }

    #[test]
    fn parses_gate_spot_one_sided_status_and_stock_order_rules() {
        let spot = parse_spot_metadata(
            r#"{"id":"BTC_USDT","base":"BTC","quote":"USDT","min_base_amount":"0.000001","min_quote_amount":"3","amount_precision":6,"precision":1,"trade_status":"buyable","market_order_max_stock":"76"}"#,
            "BTC_USDT",
            1,
        )
        .unwrap();
        assert_eq!(spot.status, "buyable");
        assert_eq!(spot.min_notional, Some(Decimal::new(3, 0)));

        let stock = parse_stock_metadata(
            r#"{"data":{"list":[{"symbol":"AAPL","quote_currency":"USD","settlement_currency":"USD","trade_status":"pre_market","trade_mode":4,"price_precision":2,"step_order_volume":"0.01","min_order_volume":"0.01","max_order_volume":"1621"}]},"timestamp":1786968525291}"#,
            "AAPL",
            1_786_968_525_000_000_000,
        )
        .unwrap();
        assert_eq!(stock.quantity_step, Some(Decimal::new(1, 2)));
        assert_eq!(stock.min_quantity, Some(Decimal::new(1, 2)));
        assert_eq!(stock.max_market_quantity, Some(Decimal::from(1621)));
        assert_eq!(stock.settle_asset.as_deref(), Some("USD"));
        assert!(stock.timeliness < 0);
        assert_eq!(stock.time + stock.timeliness, 1_786_968_525_000_000_000);
    }
}
