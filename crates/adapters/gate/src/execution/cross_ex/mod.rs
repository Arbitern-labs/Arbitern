//! Gate `CrossEx` 执行产品模块，保持 `CrossEx` 订单身份并复用统一执行历史语义。
//! 子模块只处理订单端口和执行响应；账户同步、公共行情和目录发现位于对应功能目录。

pub mod cross_margin;
pub mod futures;
pub mod spot;
pub mod swap;
