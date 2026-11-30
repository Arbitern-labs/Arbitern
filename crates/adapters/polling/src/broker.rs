//! 集中保存各交易所下单归因用的 broker / channel 码，是这些常量在仓库内的唯一事实源。
//! 输入为空：各 Adapter 在构造原生下单请求（REST 头、WS 头、请求字段或 client ID 前缀）时直接引用；
//! 本模块只描述码值与承载位置，不负责签名、请求组装、client ID 生成或返佣对账。

/// Binance 现货与全仓杠杆：`newClientOrderId` 必须以 `x-<broker id>` 开头。
pub const BINANCE_SPOT_BROKER_ID: &str = "KWWVBDMK";
/// Binance U 本位合约：`newClientOrderId` 必须以 `x-<broker id>` 开头。
pub const BINANCE_FUTURES_BROKER_ID: &str = "qNGaFBN3";
/// OKX：下单请求体 `tag` 字段。
pub const OKX_BROKER_TAG: &str = "c2ae3611d102BCDE";
/// Bybit：私有 REST 与 Trade WS `header` 的 `Referer`。
pub const BYBIT_REFERER_HEADER: &str = "Referer";
/// Bybit broker 码；第二位是小写字母 `l`。
pub const BYBIT_BROKER_ID: &str = "Sl001190";
/// Bitget：私有 REST 请求头 `X-CHANNEL-API-CODE`。
pub const BITGET_CHANNEL_HEADER: &str = "X-CHANNEL-API-CODE";
pub const BITGET_CHANNEL_API_CODE: &str = "j4z64";
/// Gate（含 CrossEx）：私有 REST 请求头 `X-Gate-Channel-Id`，码值全小写。
pub const GATE_CHANNEL_HEADER: &str = "X-Gate-Channel-Id";
pub const GATE_CHANNEL_ID: &str = "smfund";
