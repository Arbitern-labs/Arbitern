//! 应用装配和生命周期代码使用的 Engine 时间、订单 ID 与可取消等待接口。
//! 具体实现由 Engine 提供，本模块只集中导入，不持有任务或状态。

pub(crate) use arb_engine_core::runtime_support::now_rfc3339;
pub(crate) use arb_engine_core::{
    execution_client_order_id, unix_timestamp_ms, unix_timestamp_ns, wait_or_cancel,
};
