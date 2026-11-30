//! 按产品导出 Bitget 公共行情 Source。
//! `PollingAdapter` 负责轮询生命周期，产品模块调用 `market_data::shared` 将 REST 响应映射为统一行情帧、元数据和分钟历史。
//! 本模块不认证私有账户、不执行订单，也不维护目录缓存。

pub mod futures;
pub(crate) mod shared;
pub mod spot;
