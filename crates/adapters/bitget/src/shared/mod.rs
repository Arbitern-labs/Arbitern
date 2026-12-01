//! 保存 Bitget 各功能域使用的认证凭据值对象。
//! 子模块只提供受控访问器和脱敏调试输出，认证请求由所属功能模块组合签名并发送。
//! 本模块不负责行情协议、账户事件流、目录发现、运行时装配或订单执行。
pub(crate) mod broker;
pub(crate) mod order_units;
pub(crate) mod private;
