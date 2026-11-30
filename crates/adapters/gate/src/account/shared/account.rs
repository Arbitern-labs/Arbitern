//! 解析 Gate 私有 REST 返回的余额、现金头寸、保证金和 `CrossEx` 账户 JSON。
//! 调用方提供交易所响应、账户请求和观测时间，本模块把它们追加为统一账户余额/持仓集合；
//! `CrossEx` 的原生 `SINGLE`/`position_qty` 符号保留为 `OneWay` 净方向，含义不明的数量字段仍只取幅值。
//! 它不执行 HTTP/WebSocket、签名，也不负责账户快照或事件流的生命周期。

use arb_domain::{
    AccountBalance, AccountInstrument, AccountPosition, AccountSnapshotRequest, BalanceKey,
    MarketType, PositionKey, PositionSide, RiskMetric, RiskMetricKind,
};
use arb_ports::AccountDataError;
use rust_decimal::Decimal;
use serde_json::Value;

use crate::market_data::cross_ex::router::{CrossExBusiness, parse_cross_ex_symbol};

pub(crate) fn parse_gate_cash(
    value: &Value,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
    balances: &mut Vec<AccountBalance>,
) -> Result<(), AccountDataError> {
    for row in array_or_data(value)? {
        let available = first_decimal(row, &["available"]);
        let locked = first_decimal(row, &["locked"]);
        balances.push(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type,
                asset: first_text(row, &["currency"])?.into(),
            },
            total: available + locked,
            available,
            source_version: None,
            observed_at_ns,
            source: "REST /spot/accounts".into(),
        });
    }
    cash_positions(request, market_type, balances, observed_at_ns, positions);
    Ok(())
}

pub(crate) fn parse_gate_margin(
    value: &Value,
    request: &AccountSnapshotRequest,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
    balances: &mut Vec<AccountBalance>,
) -> Result<(), AccountDataError> {
    for pair in array_or_data(value)? {
        for side in ["base", "quote"] {
            let Some(row) = pair.get(side) else { continue };
            balances.push(AccountBalance {
                key: BalanceKey {
                    account: request.account.clone(),
                    market_type: MarketType::CrossMargin,
                    asset: first_text(row, &["currency"])?.into(),
                },
                total: first_decimal(row, &["net", "available"]),
                available: first_decimal(row, &["available"]),
                source_version: None,
                observed_at_ns,
                source: "REST /margin/accounts".into(),
            });
        }
    }
    cash_positions(
        request,
        MarketType::CrossMargin,
        balances,
        observed_at_ns,
        positions,
    );
    Ok(())
}

pub(crate) fn cash_positions(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    balances: &[AccountBalance],
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
) {
    for instrument in request
        .instruments
        .iter()
        .filter(|instrument| instrument.key.market_type == market_type)
    {
        let quantity = balances
            .iter()
            .find(|balance| {
                balance.key.market_type == market_type
                    && balance
                        .key
                        .asset
                        .eq_ignore_ascii_case(&instrument.base_asset)
            })
            .map_or(Decimal::ZERO, |balance| balance.total);
        positions.push(position(
            request,
            instrument,
            PositionSide::OneWay,
            quantity,
            None,
            None,
            None,
            None,
            observed_at_ns,
            "REST Gate cash account",
        ));
    }
}

pub(crate) fn parse_cross_positions(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    rows: &[Value],
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
) -> Result<(), AccountDataError> {
    for instrument in request
        .instruments
        .iter()
        .filter(|instrument| instrument.key.market_type == market_type)
    {
        let matching: Vec<_> = rows
            .iter()
            .filter(|row| {
                first_text(row, &["symbol", "contract"]).ok()
                    == Some(instrument.key.instrument.as_str())
            })
            .collect();
        if matching.is_empty() {
            positions.push(position(
                request,
                instrument,
                PositionSide::OneWay,
                Decimal::ZERO,
                None,
                None,
                None,
                None,
                observed_at_ns,
                "REST /crossex/positions",
            ));
        }
        for row in matching {
            let side = position_side(row);
            let native_signed_quantity = if side == PositionSide::OneWay
                && row
                    .get("position_side")
                    .and_then(Value::as_str)
                    .is_some_and(|value| value.eq_ignore_ascii_case("single"))
            {
                first_optional_decimal(row, &["position_qty"])
            } else {
                None
            };
            let quantity = native_signed_quantity
                .or_else(|| {
                    first_optional_decimal(row, &["position_qty", "qty", "size", "position_amt"])
                })
                .ok_or_else(|| {
                    AccountDataError::Transport(
                        "Gate CrossEx position has missing or invalid quantity".into(),
                    )
                })?
                .abs();
            let normalized = position(
                request,
                instrument,
                side,
                quantity,
                first_optional_decimal(row, &["entry_price", "avg_price"]),
                first_optional_decimal(row, &["liq_price", "liquidation_price"]),
                first_optional_decimal(row, &["leverage"]),
                first_u64(row, &["update_time", "uTime"]),
                observed_at_ns,
                "REST /crossex/positions",
            );
            positions.push(if let Some(signed_quantity) = native_signed_quantity {
                normalized.with_net_quantity(signed_quantity)
            } else {
                normalized
            });
        }
    }
    Ok(())
}

/// Normalizes Gate's shared position-mode fields for REST and private WS rows.
pub(crate) fn position_side(value: &Value) -> PositionSide {
    match ["mode", "position_side", "side"]
        .into_iter()
        .find_map(|field| value.get(field).and_then(Value::as_str))
    {
        Some("dual_long" | "LONG" | "long") => PositionSide::Long,
        Some("dual_short" | "SHORT" | "short") => PositionSide::Short,
        _ => PositionSide::OneWay,
    }
}

pub(crate) fn parse_cross_spot_assets(
    request: &AccountSnapshotRequest,
    account_value: &Value,
    observed_at_ns: i64,
    positions: &mut Vec<AccountPosition>,
    balances: &mut Vec<AccountBalance>,
) -> Result<(), AccountDataError> {
    let assets = account_value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AccountDataError::Transport("Gate CrossEx account has no assets array".into())
        })?;
    for row in assets {
        let exchange = first_text(row, &["exchange_type"])?;
        let coin = first_text(row, &["coin"])?;
        balances.push(AccountBalance {
            key: BalanceKey {
                account: request.account.clone(),
                market_type: MarketType::Spot,
                // arbitern keys CrossEx assets by `(exchange_type, coin)`. Preserve that compound
                // native identity inside the Domain's single asset identity field.
                asset: format!("{exchange}:{coin}"),
            },
            total: first_decimal(row, &["balance"]),
            available: first_decimal(row, &["available_balance"]),
            source_version: first_u64(account_value, &["update_time"]),
            observed_at_ns,
            source: "REST /crossex/accounts assets".into(),
        });
    }
    for instrument in request
        .instruments
        .iter()
        .filter(|instrument| instrument.key.market_type == MarketType::Spot)
    {
        let parts = parse_cross_ex_symbol(&instrument.key.instrument).ok_or_else(|| {
            AccountDataError::InvalidRequest(format!(
                "invalid Gate CrossEx Spot instrument {}",
                instrument.key.instrument
            ))
        })?;
        if parts.business != CrossExBusiness::Spot {
            return Err(AccountDataError::InvalidRequest(format!(
                "Gate CrossEx Spot instrument {} does not identify a spot product",
                instrument.key.instrument
            )));
        }
        let quantity = assets
            .iter()
            .find(|row| {
                first_text(row, &["exchange_type"]).ok() == Some(parts.exchange)
                    && first_text(row, &["coin"]).ok() == Some(parts.base)
            })
            .map_or(Decimal::ZERO, |row| first_decimal(row, &["balance"]));
        positions.push(position(
            request,
            instrument,
            PositionSide::OneWay,
            quantity,
            None,
            None,
            None,
            first_u64(account_value, &["update_time"]),
            observed_at_ns,
            "REST /crossex/accounts assets",
        ));
    }
    Ok(())
}

pub(crate) fn parse_cross_assets(
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    account_value: &Value,
    observed_at_ns: i64,
) -> Result<Vec<AccountBalance>, AccountDataError> {
    let assets = account_value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AccountDataError::Transport("Gate CrossEx account has no assets array".into())
        })?;
    assets
        .iter()
        .map(|row| {
            let exchange = first_text(row, &["exchange_type"])?;
            let coin = first_text(row, &["coin"])?;
            Ok(AccountBalance {
                key: BalanceKey {
                    account: request.account.clone(),
                    market_type,
                    asset: format!("{exchange}:{coin}"),
                },
                total: first_decimal(row, &["balance"]),
                available: first_decimal(row, &["available_balance"]),
                source_version: first_u64(account_value, &["update_time"]),
                observed_at_ns,
                source: "REST /crossex/accounts assets".into(),
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn position(
    request: &AccountSnapshotRequest,
    instrument: &AccountInstrument,
    side: PositionSide,
    quantity: Decimal,
    entry_price: Option<Decimal>,
    liquidation_price: Option<Decimal>,
    leverage: Option<Decimal>,
    source_version: Option<u64>,
    observed_at_ns: i64,
    source: &str,
) -> AccountPosition {
    AccountPosition {
        risk_metrics: Vec::new(),
        net_side: None,
        key: PositionKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            side,
        },
        quantity,
        entry_price,
        liquidation_price,
        leverage,
        source_version,
        observed_at_ns,
        source: source.into(),
    }
}

pub(crate) fn array_or_data(value: &Value) -> Result<&Vec<Value>, AccountDataError> {
    value
        .as_array()
        .or_else(|| value.get("data").and_then(Value::as_array))
        .ok_or_else(|| AccountDataError::Transport("Gate response has no data array".into()))
}

pub(crate) fn first_text<'a>(
    value: &'a Value,
    fields: &[&str],
) -> Result<&'a str, AccountDataError> {
    fields
        .iter()
        .find_map(|field| value.get(*field).and_then(Value::as_str))
        .ok_or_else(|| AccountDataError::Transport(format!("missing Gate field {fields:?}")))
}

pub(crate) fn first_decimal(value: &Value, fields: &[&str]) -> Decimal {
    first_optional_decimal(value, fields).unwrap_or(Decimal::ZERO)
}

pub(crate) fn first_required_decimal(
    value: &Value,
    fields: &[&str],
) -> Result<Decimal, AccountDataError> {
    first_optional_decimal(value, fields).ok_or_else(|| {
        AccountDataError::Transport(format!("missing or invalid Gate field {fields:?}"))
    })
}

pub(crate) fn first_optional_decimal(value: &Value, fields: &[&str]) -> Option<Decimal> {
    fields
        .iter()
        .find_map(|field| optional_decimal(value, field))
}

/// Preserves Gate's account equity-to-maintenance ratio for Astro consumers.
///
/// Gate names this value a maintenance margin rate, but its documented formula is equity divided
/// by maintenance margin (for example, 4.8 means 1200 / 250 in `CrossEx`). The legacy probability
/// path stores the reciprocal; the unified metric keeps the native safe-high direction.
pub(crate) fn account_equity_to_maintenance_metric(
    value: &Value,
    field: &str,
    observed_at_ns: i64,
    source: &str,
) -> Vec<RiskMetric> {
    let Some(_raw) = value.get(field) else {
        return Vec::new();
    };
    vec![RiskMetric::new(
        RiskMetricKind::AccountEquityToMaintenance,
        optional_decimal(value, field),
        observed_at_ns,
        source,
    )]
}

fn optional_decimal(value: &Value, field: &str) -> Option<Decimal> {
    value.get(field).and_then(|value| match value {
        Value::String(value) if !value.is_empty() => value.parse().ok(),
        Value::Number(value) => value.to_string().parse().ok(),
        _ => None,
    })
}

pub(crate) fn first_u64(value: &Value, fields: &[&str]) -> Option<u64> {
    fields.iter().find_map(|field| {
        value.get(*field).and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountInstrumentKey, AccountScope, Venue};
    use serde_json::json;

    fn cross_spot_request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::GateCrossEx,
                account_id: "main".into(),
            },
            instruments: vec![
                AccountInstrument {
                    key: AccountInstrumentKey {
                        market_type: MarketType::Spot,
                        instrument: "BINANCE_SPOT_BTC_USDT".into(),
                    },
                    base_asset: "BTC".into(),
                    quote_asset: "USDT".into(),
                    settle_asset: Some("USDT".into()),
                },
                AccountInstrument {
                    key: AccountInstrumentKey {
                        market_type: MarketType::Spot,
                        instrument: "OKX_SPOT_ETH_USDT".into(),
                    },
                    base_asset: "ETH".into(),
                    quote_asset: "USDT".into(),
                    settle_asset: Some("USDT".into()),
                },
            ],
        }
    }

    fn cross_futures_request() -> AccountSnapshotRequest {
        AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::GateCrossEx,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Futures,
                    instrument: "BTC_USDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: Some("USDT".into()),
            }],
        }
    }

    #[test]
    fn account_ratio_keeps_gate_equity_to_maintenance_direction() {
        let metrics = account_equity_to_maintenance_metric(
            &json!({"maintenance_margin_rate":"4.8"}),
            "maintenance_margin_rate",
            123,
            "fixture",
        );
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].kind, RiskMetricKind::AccountEquityToMaintenance);
        assert_eq!(metrics[0].value, Some(Decimal::new(48, 1)));
        assert!(
            account_equity_to_maintenance_metric(
                &json!({}),
                "maintenance_margin_rate",
                123,
                "fixture",
            )
            .is_empty()
        );
    }

    #[test]
    fn cross_spot_reconciles_assets_by_exchange_and_coin() {
        let account = json!({
            "update_time": 42,
            "assets": [
                {"exchange_type":"BINANCE","coin":"BTC","balance":"1.25","available_balance":"1"},
                {"exchange_type":"OKX","coin":"BTC","balance":"9","available_balance":"8"}
            ]
        });
        let mut positions = Vec::new();
        let mut balances = Vec::new();
        parse_cross_spot_assets(
            &cross_spot_request(),
            &account,
            7,
            &mut positions,
            &mut balances,
        )
        .unwrap();

        assert_eq!(balances.len(), 2);
        assert_eq!(balances[0].key.asset, "BINANCE:BTC");
        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].quantity, Decimal::new(125, 2));
        assert_eq!(positions[1].quantity, Decimal::ZERO);
        assert_eq!(positions[0].source_version, Some(42));
    }

    #[test]
    fn gate_decimal_fields_accept_json_numbers_and_preserve_zero() {
        let value = json!({"ratio":0.25,"zero":0});
        assert_eq!(
            first_optional_decimal(&value, &["ratio"]),
            Some(Decimal::new(25, 2))
        );
        assert_eq!(
            first_optional_decimal(&value, &["zero"]),
            Some(Decimal::ZERO)
        );
        assert_eq!(
            first_required_decimal(&value, &["zero"]).unwrap(),
            Decimal::ZERO
        );
        assert!(first_required_decimal(&value, &["missing"]).is_err());
    }

    #[test]
    fn cross_ex_single_position_preserves_native_sign_without_guessing_qty() {
        let mut positions = Vec::new();
        parse_cross_positions(
            &cross_futures_request(),
            MarketType::Futures,
            &[
                json!({"symbol":"BTC_USDT", "position_side":"SINGLE", "position_qty":"-2"}),
                json!({"symbol":"BTC_USDT", "position_side":"SINGLE", "qty":"-3"}),
            ],
            7,
            &mut positions,
        )
        .unwrap();

        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].quantity, Decimal::from(2));
        assert_eq!(positions[0].net_side, Some(arb_domain::OrderSide::Sell));
        assert_eq!(positions[1].quantity, Decimal::from(3));
        assert_eq!(positions[1].net_side, None);
    }

    #[test]
    fn gate_position_mode_is_shared_by_rest_and_private_stream_rows() {
        assert_eq!(
            position_side(&json!({"mode":"dual_long"})),
            PositionSide::Long
        );
        assert_eq!(
            position_side(&json!({"position_side":"dual_short"})),
            PositionSide::Short
        );
        assert_eq!(
            position_side(&json!({"mode":"single"})),
            PositionSide::OneWay
        );
    }

    #[test]
    fn cross_ex_position_quantity_requires_a_valid_field_but_accepts_zero() {
        let mut positions = Vec::new();
        parse_cross_positions(
            &cross_futures_request(),
            MarketType::Futures,
            &[json!({"symbol":"BTC_USDT", "position_side":"LONG", "position_qty":"0"})],
            7,
            &mut positions,
        )
        .unwrap();
        assert_eq!(positions[0].quantity, Decimal::ZERO);

        let mut positions = Vec::new();
        assert!(
            parse_cross_positions(
                &cross_futures_request(),
                MarketType::Futures,
                &[json!({"symbol":"BTC_USDT", "position_side":"LONG"})],
                7,
                &mut positions,
            )
            .is_err()
        );
    }
}
