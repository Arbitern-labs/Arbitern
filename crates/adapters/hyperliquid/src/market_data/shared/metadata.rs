//! 解析 Hyperliquid Spot/Perp 元数据、精度和交易规则，构造统一 `InstrumentMetadata`。
//! 输入是公共 Info 响应，输出无状态领域值；HTTP 调度、订阅生命周期和账户级风险不在本模块处理。

use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    InstrumentKind, InstrumentMetadata, InstrumentTradingStatus, MarketType, RiskLimitSource,
    Venue, market_pair,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;
use thiserror::Error;

const PERP_MAX_DECIMALS: u32 = 6;
const SPOT_MAX_DECIMALS: u32 = 8;
const MIN_NOTIONAL: Decimal = Decimal::TEN;

pub(crate) fn parse_metadata(
    text: &str,
    market_type: MarketType,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, HyperliquidMetadataError> {
    let root: Value = serde_json::from_str(text)?;
    let meta = root
        .as_array()
        .and_then(|items| items.first())
        .ok_or(HyperliquidMetadataError::MissingField("meta"))?;
    let contexts = root
        .as_array()
        .and_then(|items| items.get(1))
        .ok_or(HyperliquidMetadataError::MissingField("asset contexts"))?;
    match market_type {
        MarketType::Futures => parse_futures(meta, contexts, instrument, received),
        MarketType::Spot => parse_spot(meta, contexts, instrument, received),
        _ => Err(HyperliquidMetadataError::UnsupportedMarketType),
    }
}

pub(crate) fn parse_futures_metadata(
    text: &str,
    spot_text: &str,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, HyperliquidMetadataError> {
    let root: Value = serde_json::from_str(text)?;
    let meta = root
        .as_array()
        .and_then(|items| items.first())
        .ok_or(HyperliquidMetadataError::MissingField("meta"))?;
    let contexts = root
        .as_array()
        .and_then(|items| items.get(1))
        .ok_or(HyperliquidMetadataError::MissingField("asset contexts"))?;
    let spot_root: Value = serde_json::from_str(spot_text)?;
    let spot_meta = spot_root
        .as_array()
        .and_then(|items| items.first())
        .ok_or(HyperliquidMetadataError::MissingField("spot meta"))?;
    let collateral = meta["collateralToken"]
        .as_u64()
        .ok_or(HyperliquidMetadataError::MissingField("collateralToken"))?;
    let quote = spot_meta["tokens"]
        .as_array()
        .and_then(|tokens| {
            tokens
                .iter()
                .find(|token| token["index"].as_u64() == Some(collateral))
        })
        .and_then(|token| token["name"].as_str())
        .ok_or(HyperliquidMetadataError::MissingField(
            "collateral token name",
        ))?;
    parse_futures_with_quote(meta, contexts, instrument, quote, received)
}

fn parse_futures(
    meta: &Value,
    contexts: &Value,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, HyperliquidMetadataError> {
    parse_futures_with_quote(meta, contexts, instrument, "USDC", received)
}

fn parse_futures_with_quote(
    meta: &Value,
    contexts: &Value,
    instrument: &str,
    quote: &str,
    received: i64,
) -> Result<InstrumentMetadata, HyperliquidMetadataError> {
    let (index, item) = find_indexed(&meta["universe"], "name", instrument)?;
    // Active perpetuals can omit the delisting flag.
    let delisted = item.get("isDelisted").map_or(Ok(false), |value| {
        value
            .as_bool()
            .ok_or(DataParseError::unparseable("isDelisted"))
    })?;
    let size_decimals = u32_field(item, "szDecimals")?;
    let quantity_step = decimal_step(size_decimals)?;
    let context = context_for_instrument(contexts, index, instrument)?;
    Ok(InstrumentMetadata {
        pair: market_pair(Venue::Hyperliquid, MarketType::Futures, instrument),
        venue: Venue::Hyperliquid,
        market_type: MarketType::Futures,
        instrument: instrument.into(),
        base_asset: instrument
            .split_once(':')
            .map_or(instrument, |(_, base)| base)
            .into(),
        quote_asset: quote.into(),
        settle_asset: Some(quote.into()),
        instrument_kind: InstrumentKind::Perpetual,
        contract_multiplier: Some(Decimal::ONE),
        contract_multiplier_asset: Some(instrument.into()),
        price_tick: Some(current_price_tick(
            PERP_MAX_DECIMALS,
            size_decimals,
            context,
        )?),
        quantity_step: Some(quantity_step),
        min_quantity: Some(quantity_step),
        max_market_quantity: None,
        min_notional: Some(MIN_NOTIONAL),
        status: if delisted { "delisted" } else { "active" }.into(),
        trading_status: if delisted {
            InstrumentTradingStatus::Halted
        } else {
            InstrumentTradingStatus::Trading
        },
        maintenance_margin_tiers: crate::market_data::futures::protocol::maintenance_tiers(
            meta, item, received,
        ),
        risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
        time: received,
        timeliness: 0,
        source: "POST /info type=metaAndAssetCtxs".into(),
    })
}

fn parse_spot(
    meta: &Value,
    contexts: &Value,
    instrument: &str,
    received: i64,
) -> Result<InstrumentMetadata, HyperliquidMetadataError> {
    let (index, pair) = find_indexed(&meta["universe"], "name", instrument)?;
    let token_indexes = pair["tokens"]
        .as_array()
        .filter(|items| items.len() == 2)
        .ok_or(HyperliquidMetadataError::MissingField("tokens"))?;
    let base = token(&meta["tokens"], &token_indexes[0])?;
    let quote = token(&meta["tokens"], &token_indexes[1])?;
    let base_name = string(base, "name")?;
    let quote_name = string(quote, "name")?;
    let size_decimals = u32_field(base, "szDecimals")?;
    let quantity_step = decimal_step(size_decimals)?;
    let context = context_for_instrument(contexts, index, instrument)?;
    Ok(InstrumentMetadata {
        pair: market_pair(Venue::Hyperliquid, MarketType::Spot, instrument),
        venue: Venue::Hyperliquid,
        market_type: MarketType::Spot,
        instrument: instrument.into(),
        base_asset: base_name,
        quote_asset: quote_name,
        settle_asset: None,
        instrument_kind: InstrumentKind::Spot,
        contract_multiplier: None,
        contract_multiplier_asset: None,
        price_tick: Some(current_price_tick(
            SPOT_MAX_DECIMALS,
            size_decimals,
            context,
        )?),
        quantity_step: Some(quantity_step),
        min_quantity: Some(quantity_step),
        max_market_quantity: None,
        min_notional: Some(MIN_NOTIONAL),
        status: "active".into(),
        // spotMeta has no delisting flag; a removed pair surfaces as a missing instrument.
        trading_status: InstrumentTradingStatus::Trading,
        maintenance_margin_tiers: None,
        risk_limit_source: RiskLimitSource::NotApplicable,
        time: received,
        timeliness: 0,
        source: "POST /info type=spotMetaAndAssetCtxs".into(),
    })
}

fn find_indexed<'a>(
    items: &'a Value,
    field: &'static str,
    value: &str,
) -> Result<(usize, &'a Value), HyperliquidMetadataError> {
    items
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .enumerate()
                .find(|(_, item)| item[field] == value)
        })
        .ok_or_else(|| HyperliquidMetadataError::MissingInstrument(value.into()))
}

fn context_for_instrument<'a>(
    contexts: &'a Value,
    index: usize,
    instrument: &str,
) -> Result<&'a Value, HyperliquidMetadataError> {
    let contexts = contexts
        .as_array()
        .ok_or(HyperliquidMetadataError::MissingField("asset contexts"))?;
    contexts
        .iter()
        .find(|context| context["coin"].as_str() == Some(instrument))
        .or_else(|| {
            contexts
                .get(index)
                .filter(|context| context.get("coin").is_none())
        })
        .ok_or(HyperliquidMetadataError::MissingField("asset context"))
}

fn current_price_tick(
    max_decimals: u32,
    size_decimals: u32,
    context: &Value,
) -> Result<Decimal, HyperliquidMetadataError> {
    let scale = max_decimals
        .checked_sub(size_decimals)
        .ok_or(DataParseError::implausible("szDecimals"))?;
    let decimal_limit_tick = decimal_step(scale)?;
    // Mid is optional on an empty book. The asset context still publishes a mark.
    let field = if context.get("midPx").is_some_and(|value| !value.is_null()) {
        "midPx"
    } else {
        "markPx"
    };
    let price = context
        .get(field)
        .ok_or(DataParseError::missing(field))?
        .as_str()
        .and_then(|raw| Decimal::from_str(raw).ok())
        .ok_or(DataParseError::unparseable(field))?;
    if price <= Decimal::ZERO {
        return Err(DataParseError::implausible(field).into());
    }
    let significant_figure_tick = decimal_power10(decimal_magnitude(price)? - 4)?;
    Ok(decimal_limit_tick.max(significant_figure_tick))
}

fn decimal_magnitude(value: Decimal) -> Result<i32, HyperliquidMetadataError> {
    let text = value.normalize().to_string();
    let (integer, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let integer = integer.trim_start_matches('-').trim_start_matches('0');
    if !integer.is_empty() {
        return i32::try_from(integer.len() - 1)
            .map_err(|_| HyperliquidMetadataError::DecimalOverflow);
    }
    let leading_zeroes = fraction.bytes().take_while(|byte| *byte == b'0').count();
    let leading_zeroes =
        i32::try_from(leading_zeroes).map_err(|_| HyperliquidMetadataError::DecimalOverflow)?;
    Ok(-leading_zeroes - 1)
}

fn decimal_power10(exponent: i32) -> Result<Decimal, HyperliquidMetadataError> {
    if exponent < 0 {
        let scale = exponent
            .checked_neg()
            .and_then(|scale| u32::try_from(scale).ok())
            .ok_or(HyperliquidMetadataError::DecimalOverflow)?;
        return decimal_step(scale);
    }
    u32::try_from(exponent)
        .ok()
        .and_then(|exponent| 10_i64.checked_pow(exponent))
        .map(Decimal::from)
        .ok_or(HyperliquidMetadataError::DecimalOverflow)
}

fn token<'a>(items: &'a Value, index: &Value) -> Result<&'a Value, HyperliquidMetadataError> {
    items
        .as_array()
        .and_then(|items| items.iter().find(|item| item["index"] == *index))
        .ok_or(HyperliquidMetadataError::MissingField("token index"))
}

fn string(item: &Value, field: &'static str) -> Result<String, HyperliquidMetadataError> {
    Ok(item
        .get(field)
        .ok_or(DataParseError::missing(field))?
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or(DataParseError::unparseable(field))?)
}

fn u32_field(item: &Value, field: &'static str) -> Result<u32, HyperliquidMetadataError> {
    Ok(item
        .get(field)
        .ok_or(DataParseError::missing(field))?
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .ok_or(DataParseError::unparseable(field))?)
}

fn decimal_step(scale: u32) -> Result<Decimal, HyperliquidMetadataError> {
    if scale > Decimal::MAX_SCALE {
        return Err(HyperliquidMetadataError::InvalidScale(scale));
    }
    Ok(Decimal::new(1, scale))
}

#[derive(Debug, Error)]
pub(crate) enum HyperliquidMetadataError {
    #[error(transparent)]
    Data(#[from] DataParseError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("Hyperliquid metadata does not contain {0}")]
    MissingInstrument(String),
    #[error("Hyperliquid metadata is missing {0}")]
    MissingField(&'static str),
    #[error("invalid Hyperliquid decimal scale: {0}")]
    InvalidScale(u32),
    #[error("Hyperliquid decimal arithmetic overflow")]
    DecimalOverflow,
    #[error("unsupported Hyperliquid metadata market type")]
    UnsupportedMarketType,
}

impl HyperliquidMetadataError {
    pub(crate) fn into_poll_error(self) -> adapter_polling::SourceError {
        let error = match self {
            Self::Data(error) => error,
            Self::Json(_) => DataParseError::unparseable("metadata"),
            Self::MissingInstrument(_) => DataParseError::missing("instrument"),
            Self::MissingField(field) => DataParseError::missing(field),
            Self::InvalidScale(_) => DataParseError::implausible("quantity_step"),
            Self::DecimalOverflow => DataParseError::implausible("price_tick"),
            other @ Self::UnsupportedMarketType => return other.into(),
        };
        error.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_size_precision_and_invalid_mark_route_as_metadata_anomalies() {
        for (text, error) in [
            (
                r#"[{"universe":[{"name":"BTC"}]},[{"markPx":"10"}]]"#,
                DataParseError::missing("szDecimals"),
            ),
            (
                r#"[{"universe":[{"name":"BTC","szDecimals":1}]},[{"markPx":"0"}]]"#,
                DataParseError::implausible("markPx"),
            ),
        ] {
            let error_observed = parse_metadata(text, MarketType::Futures, "BTC", 1)
                .unwrap_err()
                .into_poll_error();
            assert_eq!(
                error_observed.downcast_ref::<DataParseError>(),
                Some(&error)
            );
        }
    }

    #[test]
    fn parses_perpetual_size_rules() {
        let metadata = parse_metadata(
            r#"[{"universe":[{"name":"BTC","szDecimals":5,"isDelisted":false}]},[{"markPx":"63245"}]]"#,
            MarketType::Futures,
            "BTC",
            1,
        )
        .unwrap();
        assert_eq!(metadata.price_tick, Some(Decimal::ONE));
        assert_eq!(metadata.quantity_step, Some(Decimal::new(1, 5)));
        assert_eq!(metadata.min_notional, Some(Decimal::TEN));
    }

    #[test]
    fn resolves_spot_token_names_and_rules() {
        let metadata = parse_metadata(
            r#"[{"tokens":[{"name":"PURR","index":1,"szDecimals":2},{"name":"USDC","index":0,"szDecimals":8}],"universe":[{"name":"PURR/USDC","tokens":[1,0]}]},[{"coin":"PURR/USDC","markPx":"0.12345"}]]"#,
            MarketType::Spot,
            "PURR/USDC",
            1,
        )
        .unwrap();
        assert_eq!(metadata.base_asset, "PURR");
        assert_eq!(metadata.quantity_step, Some(Decimal::new(1, 2)));
        assert_eq!(metadata.price_tick, Some(Decimal::new(1, 5)));
    }

    #[test]
    fn resolves_sparse_spot_context_by_coin() {
        let metadata = parse_metadata(
            r#"[{"tokens":[{"name":"HYPE","index":150,"szDecimals":2},{"name":"USDC","index":0,"szDecimals":8}],"universe":[{"name":"@107","tokens":[150,0]}]},[{"coin":"@105","markPx":"0.084"},{"coin":"@107","markPx":"84.0"}]]"#,
            MarketType::Spot,
            "@107",
            1,
        )
        .unwrap();
        assert_eq!(metadata.price_tick, Some(Decimal::new(1, 3)));
    }
}
