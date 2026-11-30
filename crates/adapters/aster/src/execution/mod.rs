//! Aster 执行功能目录，按 Futures/Spot 组织下单、撤单和执行历史。
//! 订单状态与恢复语义在产品适配器中维护，账户和公共行情不属于此处。

pub mod futures;
pub(crate) mod shared;
pub mod spot;
