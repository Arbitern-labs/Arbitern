//! 标准 Gate 执行产品模块，保留各市场订单适配器的公开类型和构造函数。
//! `CrossEx` 执行适配器位于同级 `cross_ex` 模块，通用历史查询位于 `shared`。

pub mod cross_margin;
pub mod futures;
pub mod spot;
pub mod stock;
pub mod swap;
pub mod usdm_futures;
