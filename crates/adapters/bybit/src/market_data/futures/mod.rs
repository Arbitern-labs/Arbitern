//! Bybit 线性 Futures 行情产品边界：公开行情轮询与交易品种元数据。
//! 本目录只导出该产品的行情 Source；私有账户、订单执行和 Spot 行情由相邻功能目录负责。
//! 通用行情 JSON 解析辅助位于 `market_data::shared`，本目录另保有线性风险档位解析器；本目录不拥有轮询生命周期或共享订阅状态。
pub(crate) mod protocol;
mod source;
pub use source::*;
