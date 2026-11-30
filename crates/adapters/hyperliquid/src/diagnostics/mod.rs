//! 提供 Hyperliquid 保存前 API Wallet 身份、主/子账户关系与权益诊断。
//! 诊断结果供控制面和产品发现使用；长期账户同步、行情轮询和订单执行由其他功能目录负责。

pub(crate) mod account;
