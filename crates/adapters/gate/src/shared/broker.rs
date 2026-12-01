//! 集中保存 Gate 下单归因用的 broker / channel 码，是 Gate Adapter 内这些常量的唯一事实源。
//! 输入为空：Gate Adapter 在构造私有 REST 请求时直接引用；
//! 本模块只描述码值与承载位置，不负责签名、请求组装、订单 ID 生成或返佣对账。

/// Gate（含 CrossEx）：私有 REST 请求头 `X-Gate-Channel-Id`，码值全小写。
pub(crate) const GATE_CHANNEL_HEADER: &str = "X-Gate-Channel-Id";
pub(crate) const GATE_CHANNEL_ID: &str = "smfund";
