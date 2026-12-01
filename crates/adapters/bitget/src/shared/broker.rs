//! 集中保存 Bitget 下单归因用的 broker / channel 码，是 Bitget Adapter 内这些常量的唯一事实源。
//! 输入为空：Bitget Adapter 在构造私有 REST 请求时直接引用；
//! 本模块只描述码值与承载位置，不负责签名、请求组装、订单 ID 生成或返佣对账。

/// Bitget：私有 REST 请求头 `X-CHANNEL-API-CODE`。
pub(crate) const BITGET_CHANNEL_HEADER: &str = "X-CHANNEL-API-CODE";
pub(crate) const BITGET_CHANNEL_API_CODE: &str = "j4z64";
