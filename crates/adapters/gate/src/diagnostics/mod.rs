//! Gate 连接诊断功能目录，暴露标准 Gate 与 `CrossEx` 的连接状态检查。
//! 诊断只读取连接/认证运行状态，不负责重连、账户同步或订单执行。

pub(crate) mod gate;
