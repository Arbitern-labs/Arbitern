//! OKX 执行产品共用的历史查询、签名订单传输与状态归一化机制。
//! 产品 Adapter 拥有市场校验、合约换算和生命周期入口；账户会话与公共行情不属于这里。

pub(crate) mod history;
pub(crate) mod order;
