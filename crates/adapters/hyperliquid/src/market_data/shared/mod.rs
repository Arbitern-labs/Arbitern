//! Hyperliquid Spot/Futures 行情产品共用的 Info/WS 会话机制、协议与元数据解析。
//! 各产品 Source 拥有独立 profile、缓存实例和 `PollingAdapter` 生命周期；私有账户与执行不属于这里。

pub(crate) mod metadata;
pub(crate) mod protocol;
pub(crate) mod public_market;
