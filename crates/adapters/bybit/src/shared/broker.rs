//! 集中保存 Bybit 下单归因用的 broker 码，是 Bybit Adapter 内这些常量的唯一事实源。
//! 输入为空：Bybit Adapter 在构造私有 REST 与 Trade WS 请求时直接引用；
//! 本模块只描述码值与承载位置，不负责签名、请求组装、订单 ID 生成或返佣对账。

/// Bybit：私有 REST 与 Trade WS `header` 的 `Referer`。
pub(crate) const BYBIT_REFERER_HEADER: &str = "Referer";
/// Bybit broker 码；第二位是小写字母 `l`。
pub(crate) const BYBIT_BROKER_ID: &str = "Sl001190";
