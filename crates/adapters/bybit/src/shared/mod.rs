//! 保存 Bybit 各功能域共享的认证凭据与私有 V5 REST 协议边界。
//! 子模块统一组装签名、认证头、超时传输和响应信封，调用方只解析产品字段。
//! 本模块不负责行情协议、账户事件流、执行历史、目录发现、运行时装配或订单执行。
/// Settlement domains required to enumerate every Bybit linear account position or order.
pub(crate) const LINEAR_SETTLE_COINS: [&str; 2] = ["USDT", "USDC"];
pub(crate) mod broker;
pub(crate) mod private;
