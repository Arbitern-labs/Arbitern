//! OKX 交易对目录发现功能。
//!
//! 本功能只读取交易所 instruments 目录并输出统一 PairCatalog，不持有行情、账户或订单状态。

pub(crate) mod catalog;
