//! 按产品导出 Kraken 公共行情 Source。
//! `PollingAdapter` 负责轮询生命周期，产品模块把 Spot/Futures 响应映射为统一行情帧和元数据。
//! 本模块不认证私有账户、不执行订单，也不负责控制面目录刷新。

pub mod futures;
pub(crate) mod shared;
pub mod spot;
