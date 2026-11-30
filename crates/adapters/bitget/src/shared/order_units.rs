//! 归一化 Bitget 现货订单的原生数量单位判定。
//! 输入 Classic/UTA REST 或私有 WS 的订单行，输出是否为 quote-unit Market BUY；base 成交字段
//! 仍由所属产品解析器按其协议选择。本模块不发送请求、不决定订单状态，也不拥有账户或执行生命周期。

use serde_json::Value;

pub(crate) fn is_spot_market_buy(row: &Value) -> bool {
    row.get("side")
        .and_then(Value::as_str)
        .is_some_and(|side| side.eq_ignore_ascii_case("buy"))
        && (row
            .get("orderType")
            .or_else(|| row.get("type"))
            .and_then(Value::as_str)
            .is_some_and(|order_type| order_type.eq_ignore_ascii_case("market"))
            || row
                .get("orderSource")
                .and_then(Value::as_str)
                .is_some_and(|source| source.eq_ignore_ascii_case("market")))
}
