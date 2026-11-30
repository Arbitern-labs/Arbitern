//! Gate `CrossEx` 公共行情模块，维护 `CrossEx` 路由表、会话和产品行情适配器。
//! 它不改变 Gate/`CrossEx` 身份边界；账户和订单适配器位于各自功能目录。

pub mod futures;
pub(crate) mod router;
pub(crate) mod session;
pub mod spot;

pub use router::CrossExRouteTable;
