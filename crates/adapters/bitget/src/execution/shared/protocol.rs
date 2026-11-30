//! Bitget Spot/Futures 共用的市价与限价字段映射。
//! 输入统一订单与产品请求对象，原地设置类型并移除市价不适用的字段；不计算策略数量或访问网络。

use arb_domain::{OrderType, SubmitOrder};
use serde_json::{Value, json};

pub(crate) fn apply_order_style(body: &mut Value, order: &SubmitOrder) {
    if order.order_type == OrderType::Market {
        body["orderType"] = json!("market");
        if let Some(fields) = body.as_object_mut() {
            for name in ["price", "force", "timeInForce"] {
                fields.remove(name);
            }
        }
    }
}
