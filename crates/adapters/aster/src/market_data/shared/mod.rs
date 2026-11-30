//! Aster 公共行情共享会话机制与协议归一化。
//! 产品模块传入自己的会话实例、订阅状态和关闭令牌，本模块复用连接、重连、轮询与解析算法；
//! Spot/Futures Adapter 类型和生命周期入口不属于这里。

pub(crate) mod session;
