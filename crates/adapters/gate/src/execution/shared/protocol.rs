//! Gate `CrossEx` Spot/Futures 共用的订单字段编码。
//! 输入基础币数量、可选现货买入计价金额及持仓方向，输出产品请求 JSON；不计算策略补偿或发送订单。

use crate::shared::private::gate_text;
use arb_domain::{OrderSide, OrderType, SubmitOrder};
use arb_ports::OrderExecutionError;
use serde_json::{Value, json};
fn cross_ex_tif(value: arb_domain::TimeInForce) -> &'static str {
    match value {
        arb_domain::TimeInForce::Gtc => "GTC",
        arb_domain::TimeInForce::Ioc => "IOC",
        arb_domain::TimeInForce::Fok => "FOK",
        arb_domain::TimeInForce::PostOnly => "POC",
    }
}

pub(crate) fn cross_ex_order_body(
    order: &SubmitOrder,
    position_side: &'static str,
    spot: bool,
) -> Result<String, OrderExecutionError> {
    let mut body = json!({
        "symbol": order.instrument,
        "side": if order.side == OrderSide::Buy { "BUY" } else { "SELL" },
        "qty": order.quantity.normalize().to_string(),
        "price": order.limit_price.normalize().to_string(),
        "type": "LIMIT",
        "time_in_force": cross_ex_tif(order.time_in_force),
        "reduce_only": if order.reduce_only { "true" } else { "false" },
        "position_side": position_side,
        "text": gate_text(order)?,
    });
    if order.order_type == OrderType::Market {
        body["type"] = json!("MARKET");
        body["time_in_force"] = json!("IOC");
        let fields = body.as_object_mut().expect("object literal");
        fields.remove("price");
        if spot {
            fields.remove("reduce_only");
            fields.remove("position_side");
            if order.side == OrderSide::Buy {
                fields.remove("qty");
                fields.insert(
                    "quote_qty".into(),
                    Value::String(
                        order
                            .quote_quantity
                            .unwrap_or(order.quantity * order.limit_price)
                            .normalize()
                            .to_string(),
                    ),
                );
            }
        } else if order.reduce_only && order.instrument.starts_with("HYPERLIQUID_FUTURE_") {
            fields.remove("reduce_only");
        } else {
            body["reduce_only"] = json!(order.reduce_only);
        }
    }
    Ok(body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{ClientOrderId, MarketType, PositionSide, TimeInForce, Venue};
    #[test]
    fn market_crossex_units_and_hyperliquid_reduce_only_exception() {
        let mut order = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: Some(rust_decimal::Decimal::new(10016, 2)),
            venue: Venue::Gate,
            market_type: MarketType::Spot,
            instrument: "BINANCE_SPOT_BTC_USDT".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: 1.into(),
            limit_price: 100.into(),
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("market-test").unwrap(),
        };
        let body: Value =
            serde_json::from_str(&cross_ex_order_body(&order, "BOTH", true).unwrap()).unwrap();
        assert_eq!(body["quote_qty"], "100.16");
        for field in ["qty", "price", "reduce_only", "position_side"] {
            assert!(body.get(field).is_none());
        }
        assert_eq!(body["type"], "MARKET");
        assert_eq!(body["time_in_force"], "IOC");
        order.side = OrderSide::Sell;
        order.quote_quantity = None;
        let body: Value =
            serde_json::from_str(&cross_ex_order_body(&order, "BOTH", true).unwrap()).unwrap();
        assert_eq!(body["qty"], "1");
        assert!(body.get("quote_qty").is_none());
        order.reduce_only = true;
        for (instrument, omit_reduce) in [
            ("BINANCE_FUTURE_BTC_USDT", false),
            ("HYPERLIQUID_FUTURE_BTC_USDC", true),
        ] {
            order.instrument = instrument.into();
            let body: Value =
                serde_json::from_str(&cross_ex_order_body(&order, "LONG", false).unwrap()).unwrap();
            assert_eq!(body["qty"], "1");
            assert_eq!(body["position_side"], "LONG");
            assert_eq!(body.get("reduce_only").is_none(), omit_reduce);
            if !omit_reduce {
                assert_eq!(body["reduce_only"], true);
            }
        }
    }
}
