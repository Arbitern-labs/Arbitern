//! Bitget 账户域共享的私有 WebSocket 账户流构件。
//! 本目录声明账户产品共用的无状态解析与单次流运行入口，输入凭据和账户请求并输出统一账户事件。
//! REST 快照、订单执行、公开行情以及跨产品生命周期和重连归属不属于本目录。
pub(crate) mod account_stream;
pub(crate) mod protocol;
