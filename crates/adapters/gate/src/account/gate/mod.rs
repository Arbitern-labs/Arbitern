//! 标准 Gate 账户产品模块，保持各产品的账户构造函数和私有流生命周期。
//! 子模块输出账户端口实现；`CrossEx` 账户与公共行情和执行适配位于同级 `cross_ex` 模块。

pub mod cross_margin;
pub mod futures;
pub mod spot;
pub mod stock;
pub mod swap;
pub mod usdm_futures;
