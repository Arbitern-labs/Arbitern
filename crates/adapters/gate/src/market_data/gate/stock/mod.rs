//! Gate Stock 公共行情产品模块；声明并导出数据源，并声明同级 WebSocket 会话实现。

mod source;
mod ws;
pub use source::*;
