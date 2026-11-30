//! 按产品导出 Hyperliquid 公共行情 Source。
//! 产品模块选择 Spot 或永续数据平面，轮询/实时会话由 `adapter-polling` 与独占 profile 管理。
//! 本模块不认证私有账户、不执行订单，也不负责控制面目录缓存。

pub mod futures;
pub(crate) mod shared;
pub mod spot;
