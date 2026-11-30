//! 解析 Bybit 线性 Futures 风险档位响应。
//! 输入公开 V5 `market/risk-limit` 的分页 JSON，只保留调用方要求的 symbol 并输出维护保证金率
//! 档位；网络请求、元数据刷新节拍和账户风险快照不属于本模块。
use arb_domain::{MaintenanceMarginTier, MaintenanceMarginTiers};
use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;
use thiserror::Error;

/// Parses one public risk-limit page, retaining only tiers for the requested symbol.
pub(crate) fn parse_risk_limit_page(
    text: &str,
    instrument: &str,
) -> Result<(Vec<MaintenanceMarginTier>, Option<String>), RiskLimitProtocolError> {
    let root: Value = serde_json::from_str(text)?;
    ensure_success(&root)?;
    if root["result"]["category"].as_str() != Some("linear") {
        return Err(RiskLimitProtocolError::WrongCategory);
    }
    let rows = root["result"]["list"]
        .as_array()
        .ok_or(RiskLimitProtocolError::MissingField("result.list"))?;
    let mut tiers = Vec::new();
    for row in rows {
        if row["symbol"].as_str() != Some(instrument) {
            continue;
        }
        tiers.push(MaintenanceMarginTier {
            notional_floor: None,
            id: value_u64(&row["id"], "id")?,
            maintenance_margin_rate: value_decimal(&row["maintenanceMargin"], "maintenanceMargin")?,
        });
    }
    let next = root["result"]["nextPageCursor"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Ok((tiers, next))
}

/// Builds the public reference-data envelope after all risk-limit pages are collected.
pub(crate) fn risk_limit_tiers(
    tiers: Vec<MaintenanceMarginTier>,
    observed_at_ns: i64,
) -> Option<MaintenanceMarginTiers> {
    (!tiers.is_empty()).then_some(MaintenanceMarginTiers {
        tiers,
        observed_at_ns,
        source: "Bybit GET /v5/market/risk-limit".into(),
    })
}

fn ensure_success(root: &Value) -> Result<(), RiskLimitProtocolError> {
    if root["retCode"].as_i64() != Some(0) {
        return Err(RiskLimitProtocolError::Server(
            root["retMsg"]
                .as_str()
                .unwrap_or("unknown error")
                .to_owned(),
        ));
    }
    Ok(())
}

fn value_u64(value: &Value, field: &'static str) -> Result<u64, RiskLimitProtocolError> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|raw| raw.parse().ok()))
        .ok_or(RiskLimitProtocolError::MissingField(field))
}

fn value_decimal(value: &Value, field: &'static str) -> Result<Decimal, RiskLimitProtocolError> {
    let raw = value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_number().map(ToString::to_string))
        .ok_or(RiskLimitProtocolError::MissingField(field))?;
    Decimal::from_str(&raw).map_err(|_| RiskLimitProtocolError::InvalidNumber(field, raw))
}

#[derive(Debug, Error)]
pub(crate) enum RiskLimitProtocolError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("Bybit risk-limit server error: {0}")]
    Server(String),
    #[error("Bybit risk-limit response is missing {0}")]
    MissingField(&'static str),
    #[error("Bybit risk-limit response has the wrong category")]
    WrongCategory,
    #[error("invalid Bybit risk-limit decimal in {0}: {1}")]
    InvalidNumber(&'static str, String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_symbol_tiers_and_cursor_without_inference() {
        let (tiers, cursor) = parse_risk_limit_page(
            r#"{"retCode":0,"retMsg":"OK","result":{"category":"linear","list":[
                {"id":"1","symbol":"ETHUSDT","maintenanceMargin":"0.005"},
                {"id":"7","symbol":"BTCUSDT","maintenanceMargin":"0.0125"}
            ],"nextPageCursor":"next-page"}}"#,
            "BTCUSDT",
        )
        .unwrap();
        assert_eq!(cursor.as_deref(), Some("next-page"));
        assert_eq!(tiers.len(), 1);
        assert_eq!(tiers[0].id, 7);
        assert_eq!(tiers[0].maintenance_margin_rate, Decimal::new(125, 4));
    }

    #[test]
    fn empty_cursor_completes_and_empty_list_is_unavailable() {
        let (tiers, cursor) = parse_risk_limit_page(
            r#"{"retCode":0,"result":{"category":"linear","list":[],"nextPageCursor":""}}"#,
            "BTCUSDT",
        )
        .unwrap();
        assert!(tiers.is_empty());
        assert!(cursor.is_none());
        assert!(risk_limit_tiers(tiers, 123).is_none());
    }

    #[test]
    fn missing_or_empty_maintenance_margin_is_rejected() {
        let missing = parse_risk_limit_page(
            r#"{"retCode":0,"result":{"category":"linear","list":[{"id":1,"symbol":"BTCUSDT"}]}}"#,
            "BTCUSDT",
        );
        assert!(matches!(
            missing,
            Err(RiskLimitProtocolError::MissingField("maintenanceMargin"))
        ));
        let empty = parse_risk_limit_page(
            r#"{"retCode":0,"result":{"category":"linear","list":[{"id":1,"symbol":"BTCUSDT","maintenanceMargin":""}]}}"#,
            "BTCUSDT",
        );
        assert!(matches!(
            empty,
            Err(RiskLimitProtocolError::InvalidNumber(
                "maintenanceMargin",
                _
            ))
        ));
    }
}
