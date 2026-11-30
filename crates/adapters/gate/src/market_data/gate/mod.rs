//! 标准 Gate 公共行情产品模块，暴露 Futures、Spot 和 Stock 适配器。
//! WebSocket/REST 会话由产品模块管理，`CrossEx` 公共行情位于同级 `cross_ex` 模块。

pub mod futures;
pub mod spot;
pub mod stock;
