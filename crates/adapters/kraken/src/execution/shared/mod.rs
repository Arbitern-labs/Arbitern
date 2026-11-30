//! Kraken Spot/Futures 执行产品共用的订单传输、历史查询与事实归一化。
//! 产品 Adapter 拥有订单 client 和确认语义；账户私有流与公共行情不属于这里。

pub(crate) mod history;
pub(crate) mod order;
