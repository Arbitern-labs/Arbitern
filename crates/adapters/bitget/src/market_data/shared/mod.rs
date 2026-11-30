//! Bitget 公共行情域共享的无状态元数据和行情协议解析器。
//! 本目录声明产品行情模块复用的 JSON 解析和一次性分钟历史能力，输入交易所响应并输出统一元数据、行情帧或闭合 K 线。
//! 订阅协调、轮询生命周期、目录发现、Store 写入、私有账户流和订单执行不属于本目录。
pub(crate) mod bbo_protocol;
pub(crate) mod metadata;
pub(crate) mod protocol;
