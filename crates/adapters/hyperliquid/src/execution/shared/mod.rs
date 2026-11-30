//! Hyperliquid Spot/Futures 执行产品共用的订单传输、历史查询与事实归一化。
//! 产品 Adapter 拥有资产规格、订单客户端与准备状态；账户私有流和公共行情不属于这里。

pub(crate) mod history;
pub(crate) mod order;
