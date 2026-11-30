//! Aster 跨功能共享的凭据、签名传输、时间与历史分页机制。
//! 所有实现均无产品生命周期；账户、行情和执行状态由对应产品 Adapter 独占。

pub(crate) mod private;
pub(crate) use private::*;
