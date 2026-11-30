//! Bybit 执行域共享的历史分页、订单恢复查询和无状态交易 WebSocket 构件。
//! 本目录只接收产品模块提供的已校验输入并输出分页、请求封装或原始协议结果，不保存订单状态。
//! 产品语义、账户 WebSocket 事件、重连生命周期和执行端口装配仍属于相邻产品模块。
pub(crate) mod history;
pub(crate) mod open_orders;
pub(crate) mod order_ws;
