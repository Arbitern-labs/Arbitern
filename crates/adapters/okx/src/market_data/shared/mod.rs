//! OKX Spot/Cross Margin 公共行情共享的无状态 BBO 协议编码与解析。
//! 输入 OKX public WebSocket wire JSON，输出订阅请求或带产品身份的四字段 `MarketFrame`；
//! 连接、订阅差量、重连、心跳发送和行情队列生命周期由 `adapter_polling::public_ws` 负责。

pub(crate) mod bbo_protocol;
