//! 集中保存 OKX 下单归因用的 broker 码，是 OKX Adapter 内该常量的唯一事实源。
//! 输入为空：OKX Adapter 在构造原生下单请求体时直接引用；
//! 本模块只描述码值与承载位置，不负责签名、请求组装、订单 ID 生成或返佣对账。

/// OKX：下单请求体 `tag` 字段。
pub(crate) const OKX_BROKER_TAG: &str = "c2ae3611d102BCDE";
