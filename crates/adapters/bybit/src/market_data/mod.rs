//! 按产品导出 Bybit 公共行情 Source。
//! `PollingAdapter` 负责轮询生命周期，产品模块调用 `market_data::shared` 将 V5 响应映射为统一行情帧、元数据和分钟历史。
//! 本模块不认证私有账户、不执行订单，也不声明暂不支持的 inverse 产品。

pub mod futures;
pub(crate) mod shared;
pub mod spot;
