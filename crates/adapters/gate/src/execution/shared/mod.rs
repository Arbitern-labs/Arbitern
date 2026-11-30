//! Gate 与 `CrossEx` 执行产品共用的历史查询和成交归一化机制。
//! 产品模块拥有订单客户端和恢复生命周期；账户同步与公共行情不属于这里。

pub(crate) mod history;
pub(crate) mod open_orders;

pub(crate) mod protocol;
