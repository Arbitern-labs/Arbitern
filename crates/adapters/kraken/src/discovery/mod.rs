//! 提供 Kraken Spot、Tokenized Spot 与 Futures 公开交易品种目录发现。
//! 目录 Adapter 输出控制面使用的 `PairCatalogEntry`，不启动行情、账户或订单生命周期。

pub(crate) mod catalog;
