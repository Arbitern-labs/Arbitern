//! Binance 公共行情共用的协议、会话和 Spot REST 能力。
//!
//! 会话构件可被多个产品实例使用，但每个调用方必须拥有独立的运行时状态。

pub(crate) mod book_ticker;
pub(crate) mod instrument_rules;
pub(crate) mod reference_protocol;
pub(crate) mod session;
pub(crate) mod spot_market_rest;
pub(crate) mod spot_rest_protocol;
