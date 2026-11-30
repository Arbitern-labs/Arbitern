//! Aster Futures 执行产品入口，导出订单准备、提交、恢复与历史 Adapter。
//! 具体签名订单实现位于 order.rs；账户私有流和公共行情不属于本模块。

mod order;

pub use order::AsterFuturesOrderAdapter;
