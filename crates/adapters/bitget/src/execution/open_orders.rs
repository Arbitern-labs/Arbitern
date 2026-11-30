//! Bitget Classic/UTA 当前未完成订单的全量分页和条件单安全检查辅助。
//! 输入已经认证的私有 REST 客户端和产品类别，先读取独立计划/策略订单端点阻断仍可能触发的条件单，再输出普通订单定位器；分页游标异常会直接失败。
//! 本模块不查询普通订单状态、不撤单、不执行条件单，也不把缺少原生身份的响应行当作空结果。

use crate::shared::private::{BitgetPrivateRest, BitgetPrivateRestError};
use arb_domain::{MarketType, OrderLocator, Venue};
use arb_ports::OrderExecutionError;
use reqwest::Method;
use serde_json::Value;

const LIMIT: usize = 100;
const CLASSIC_PLAN_TYPES: [&str; 3] = ["normal_plan", "track_plan", "profit_loss"];
const UTA_STRATEGY_PATH: &str = "/api/v3/trade/unfilled-strategy-orders";

pub(crate) async fn list(
    rest: &BitgetPrivateRest,
    unified: bool,
    market_type: MarketType,
    futures: bool,
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    ensure_no_conditional_orders(rest, unified, futures).await?;
    let categories = if futures {
        crate::FUTURES_PRODUCT_TYPES.to_vec()
    } else {
        vec!["SPOT"]
    };
    let mut output = Vec::new();
    for category in categories {
        output.extend(list_category(rest, unified, market_type, futures, category).await?);
    }
    Ok(output)
}

async fn list_category(
    rest: &BitgetPrivateRest,
    unified: bool,
    market_type: MarketType,
    futures: bool,
    category: &str,
) -> Result<Vec<OrderLocator>, OrderExecutionError> {
    let mut cursor = None::<String>;
    let mut output = Vec::new();
    loop {
        let value =
            fetch_open_orders_page(rest, unified, futures, category, cursor.as_deref()).await?;
        let (rows, next) = parse_open_orders_page(&value, unified, futures)?;
        append_locators(&mut output, rows, market_type)?;
        if rows.is_empty() || rows.len() < LIMIT {
            break;
        }
        let next = next.ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Bitget open-orders full page omitted pagination cursor".into(),
            )
        })?;
        advance_cursor(&mut cursor, next, "Bitget open-orders")?;
    }
    Ok(output)
}

async fn fetch_open_orders_page(
    rest: &BitgetPrivateRest,
    unified: bool,
    futures: bool,
    category: &str,
    cursor: Option<&str>,
) -> Result<Value, OrderExecutionError> {
    let mut fields = vec![("limit", LIMIT.to_string())];
    if unified {
        fields.push(("category", category.to_owned()));
        if let Some(value) = cursor {
            fields.push(("cursor", value.to_owned()));
        }
    } else if futures {
        fields.push(("productType", category.to_owned()));
        if let Some(value) = cursor {
            fields.push(("idLessThan", value.to_owned()));
        }
    } else if let Some(value) = cursor {
        fields.push(("idLessThan", value.to_owned()));
    }
    let query = form_query(&fields);
    let path = if unified {
        "/api/v3/trade/unfilled-orders"
    } else if futures {
        "/api/v2/mix/order/orders-pending"
    } else {
        "/api/v2/spot/trade/unfilled-orders"
    };
    rest.signed_request(Method::GET, path, &query, "", &[("locale", "en-US")])
        .await
        .and_then(|response| response.into_value("unknown Bitget open-orders rejection"))
        .map_err(BitgetPrivateRestError::into_order)
}

fn parse_open_orders_page(
    value: &Value,
    unified: bool,
    futures: bool,
) -> Result<(&[Value], Option<String>), OrderExecutionError> {
    if unified {
        let rows = match value.pointer("/data/list") {
            Some(Value::Array(rows)) => rows.as_slice(),
            Some(Value::Null) => &[],
            _ => {
                return Err(OrderExecutionError::Protocol(
                    "Bitget UTA open-orders omitted data.list".into(),
                ));
            }
        };
        return Ok((
            rows,
            value
                .pointer("/data/cursor")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        ));
    }
    if futures {
        let data = value.get("data").ok_or_else(|| {
            OrderExecutionError::Protocol("Bitget Classic futures open-orders omitted data".into())
        })?;
        let rows = data
            .get("entrustedList")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Bitget Classic futures open-orders omitted entrustedList".into(),
                )
            })?;
        return Ok((
            rows.as_slice(),
            data.get("endId")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        ));
    }
    let rows = value.get("data").and_then(Value::as_array).ok_or_else(|| {
        OrderExecutionError::Protocol("Bitget Classic spot open-orders omitted data".into())
    })?;
    Ok((
        rows.as_slice(),
        rows.last()
            .and_then(|row| row.get("orderId"))
            .and_then(value_string)
            .filter(|value| !value.is_empty()),
    ))
}

fn append_locators(
    output: &mut Vec<OrderLocator>,
    rows: &[Value],
    market_type: MarketType,
) -> Result<(), OrderExecutionError> {
    for row in rows {
        let instrument = required_text(row, "symbol")?;
        let order_id = required_value(row, "orderId")?;
        let client_id = row.get("clientOid").and_then(Value::as_str);
        output.push(
            OrderLocator::existing(Venue::Bitget, market_type, instrument, order_id, client_id)
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(
                        "Bitget open-orders row has an invalid order identity".into(),
                    )
                })?,
        );
    }
    Ok(())
}

/// Ordinary pending-order endpoints do not include trigger/strategy orders.  Reset therefore
/// performs a read-only sweep of each product's separate conditional-order endpoint before it
/// returns ordinary locators.  Conditional execution/cancellation remains intentionally outside
/// this Adapter.
async fn ensure_no_conditional_orders(
    rest: &BitgetPrivateRest,
    unified: bool,
    futures: bool,
) -> Result<(), OrderExecutionError> {
    let categories = if futures {
        crate::FUTURES_PRODUCT_TYPES.to_vec()
    } else {
        vec!["SPOT"]
    };
    for category in categories {
        if unified {
            ensure_no_uta_strategy_orders(rest, category).await?;
        } else if futures {
            for plan_type in CLASSIC_PLAN_TYPES {
                ensure_no_classic_futures_plan_orders(rest, category, plan_type).await?;
            }
        } else {
            ensure_no_classic_spot_plan_orders(rest).await?;
        }
    }
    Ok(())
}

async fn ensure_no_classic_futures_plan_orders(
    rest: &BitgetPrivateRest,
    product_type: &str,
    plan_type: &str,
) -> Result<(), OrderExecutionError> {
    let mut cursor = None::<String>;
    loop {
        let mut fields = vec![
            ("planType", plan_type.to_owned()),
            ("productType", product_type.to_owned()),
            ("limit", LIMIT.to_string()),
        ];
        if let Some(value) = &cursor {
            fields.push(("idLessThan", value.clone()));
        }
        let query = form_query(&fields);
        let value = rest
            .signed_request(
                Method::GET,
                "/api/v2/mix/order/orders-plan-pending",
                &query,
                "",
                &[("locale", "en-US")],
            )
            .await
            .and_then(|response| response.into_value("unknown Bitget conditional-order rejection"))
            .map_err(BitgetPrivateRestError::into_order)?;
        let (rows, next) = classic_rows_and_cursor(&value, "futures conditional orders")?;
        if !rows.is_empty() {
            return Err(conditional_orders_block_reset("futures"));
        }
        if rows.len() < LIMIT {
            return Ok(());
        }
        let next = next.ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Bitget Classic futures conditional orders omitted pagination cursor".into(),
            )
        })?;
        advance_cursor(
            &mut cursor,
            next,
            "Bitget Classic futures conditional orders",
        )?;
    }
}

async fn ensure_no_classic_spot_plan_orders(
    rest: &BitgetPrivateRest,
) -> Result<(), OrderExecutionError> {
    let mut cursor = None::<String>;
    loop {
        let mut fields = vec![("limit", LIMIT.to_string())];
        if let Some(value) = &cursor {
            fields.push(("idLessThan", value.clone()));
        }
        let query = form_query(&fields);
        let value = rest
            .signed_request(
                Method::GET,
                "/api/v2/spot/trade/current-plan-order",
                &query,
                "",
                &[("locale", "en-US")],
            )
            .await
            .and_then(|response| response.into_value("unknown Bitget conditional-order rejection"))
            .map_err(BitgetPrivateRestError::into_order)?;
        let (rows, next) = classic_rows_and_cursor(&value, "spot conditional orders")?;
        if !rows.is_empty() {
            return Err(conditional_orders_block_reset("spot"));
        }
        if rows.len() < LIMIT {
            return Ok(());
        }
        let next = next.ok_or_else(|| {
            OrderExecutionError::Protocol(
                "Bitget Classic spot conditional orders omitted pagination cursor".into(),
            )
        })?;
        advance_cursor(&mut cursor, next, "Bitget Classic spot conditional orders")?;
    }
}

async fn ensure_no_uta_strategy_orders(
    rest: &BitgetPrivateRest,
    category: &str,
) -> Result<(), OrderExecutionError> {
    let mut cursor = None::<String>;
    loop {
        let mut fields = vec![
            ("category", category.to_owned()),
            ("limit", LIMIT.to_string()),
        ];
        if let Some(value) = &cursor {
            fields.push(("cursor", value.clone()));
        }
        let query = form_query(&fields);
        let value = rest
            .signed_request(
                Method::GET,
                UTA_STRATEGY_PATH,
                &query,
                "",
                &[("locale", "en-US")],
            )
            .await
            .and_then(|response| response.into_value("unknown Bitget strategy-order rejection"))
            .map_err(BitgetPrivateRestError::into_order)?;
        let (rows, next) = uta_strategy_rows_and_cursor(&value)?;
        if !rows.is_empty() {
            return Err(conditional_orders_block_reset("UTA strategy"));
        }
        let Some(next) = next else {
            return Ok(());
        };
        advance_cursor(&mut cursor, next, "Bitget UTA strategy orders")?;
    }
}

fn form_query(fields: &[(&str, String)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().map(|(key, value)| (*key, value.as_str())))
        .finish()
}

fn classic_rows_and_cursor<'a>(
    value: &'a Value,
    product: &str,
) -> Result<(&'a [Value], Option<String>), OrderExecutionError> {
    let data = value.get("data").ok_or_else(|| {
        OrderExecutionError::Protocol(format!("Bitget Classic {product} response omitted data"))
    })?;
    if let Some(rows) = data.as_array() {
        return Ok((rows.as_slice(), None));
    }
    let object = data.as_object().ok_or_else(|| {
        OrderExecutionError::Protocol(format!("Bitget Classic {product} data is not an object"))
    })?;
    let rows = object
        .get("entrustedList")
        .or_else(|| object.get("orderList"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!(
                "Bitget Classic {product} response omitted order list"
            ))
        })?;
    let next = object
        .get("endId")
        .or_else(|| object.get("idLessThan"))
        .and_then(value_string)
        .filter(|value| !value.is_empty());
    Ok((rows.as_slice(), next))
}

fn uta_strategy_rows_and_cursor(
    value: &Value,
) -> Result<(&[Value], Option<String>), OrderExecutionError> {
    let data = value.get("data").ok_or_else(|| {
        OrderExecutionError::Protocol("Bitget UTA strategy orders response omitted data".into())
    })?;
    if let Some(rows) = data.as_array() {
        return Ok((rows.as_slice(), None));
    }
    let object = data.as_object().ok_or_else(|| {
        OrderExecutionError::Protocol("Bitget UTA strategy orders data is not an object".into())
    })?;
    let rows = object
        .get("list")
        .or_else(|| object.get("orderList"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Bitget UTA strategy orders response omitted list".into())
        })?;
    let next = object
        .get("cursor")
        .and_then(value_string)
        .filter(|value| !value.is_empty());
    Ok((rows.as_slice(), next))
}

fn advance_cursor(
    cursor: &mut Option<String>,
    next: String,
    product: &str,
) -> Result<(), OrderExecutionError> {
    if cursor.as_deref() == Some(next.as_str()) {
        return Err(OrderExecutionError::Protocol(format!(
            "{product} pagination cursor did not advance"
        )));
    }
    *cursor = Some(next);
    Ok(())
}

fn conditional_orders_block_reset(product: &str) -> OrderExecutionError {
    OrderExecutionError::Protocol(format!(
        "Bitget reset blocked: open {product} conditional orders remain"
    ))
}

fn required_text<'a>(row: &'a Value, field: &str) -> Result<&'a str, OrderExecutionError> {
    row.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| OrderExecutionError::Protocol(format!("Bitget open-orders omitted {field}")))
}

fn required_value(row: &Value, field: &str) -> Result<String, OrderExecutionError> {
    row.get(field)
        .and_then(value_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| OrderExecutionError::Protocol(format!("Bitget open-orders omitted {field}")))
}

fn value_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
        .or_else(|| value.as_i64().map(|value| value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_plan_rows_accept_order_list_and_cursor() {
        let value = serde_json::json!({
            "data": {
                "orderList": [{"orderId": "42"}],
                "idLessThan": "41"
            }
        });
        let (rows, cursor) = classic_rows_and_cursor(&value, "spot conditional orders").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(cursor.as_deref(), Some("41"));
    }

    #[test]
    fn uta_strategy_rows_accept_direct_data_array() {
        let value = serde_json::json!({"data": [{"orderId": "42"}]});
        let (rows, cursor) = uta_strategy_rows_and_cursor(&value).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(cursor, None);
    }

    #[test]
    fn malformed_conditional_response_is_not_treated_as_empty() {
        let value = serde_json::json!({"data": {"unexpected": []}});
        assert!(classic_rows_and_cursor(&value, "futures conditional orders").is_err());
    }

    #[test]
    fn native_id_and_invalid_client_id_are_handled_by_shared_locator() {
        let locator = OrderLocator::existing(
            Venue::Bitget,
            MarketType::Spot,
            "BTCUSDT",
            "123",
            Some("client with spaces"),
        )
        .unwrap();
        assert_eq!(locator.venue_order_id.as_deref(), Some("123"));
        assert_eq!(locator.client_order_id.as_str(), "operator-existing");
    }
}
