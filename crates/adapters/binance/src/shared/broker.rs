//! 集中保存 Binance 下单归因用的 broker 码，是 Binance Adapter 内这些常量的唯一事实源。
//! 输入为空：Binance Adapter 在添加和剥离原生 client ID 的 broker 前缀时直接引用；
//! 本模块只描述码值与承载位置，不负责签名、请求组装、client ID 生成或返佣对账。

/// Binance 现货与全仓杠杆：`newClientOrderId` 必须以 `x-<broker id>` 开头。
pub(crate) const BINANCE_SPOT_BROKER_ID: &str = "DFVUP2BA";
/// Binance U 本位合约：`newClientOrderId` 必须以 `x-<broker id>` 开头。
pub(crate) const BINANCE_FUTURES_BROKER_ID: &str = "aG7DMMNc";
