//! 保存 Kraken 独立 Spot/Futures API key 和 secret 的凭据值对象。
//! 输入是用户注入的两组凭据；本模块不签名、不发送请求，也不持有产品生命周期。

use std::fmt;

#[derive(Clone)]
pub struct KrakenCredentials {
    pub(crate) spot_api_key: String,
    pub(crate) spot_api_secret_base64: String,
    pub(crate) futures_api_key: String,
    pub(crate) futures_api_secret_base64: String,
}

impl KrakenCredentials {
    #[must_use]
    pub fn new(
        spot_api_key: impl Into<String>,
        spot_api_secret_base64: impl Into<String>,
        futures_api_key: impl Into<String>,
        futures_api_secret_base64: impl Into<String>,
    ) -> Self {
        Self {
            spot_api_key: spot_api_key.into(),
            spot_api_secret_base64: spot_api_secret_base64.into(),
            futures_api_key: futures_api_key.into(),
            futures_api_secret_base64: futures_api_secret_base64.into(),
        }
    }

    pub(crate) fn spot_api_key(&self) -> &str {
        &self.spot_api_key
    }

    pub(crate) fn spot_api_secret_base64(&self) -> &str {
        &self.spot_api_secret_base64
    }

    pub(crate) fn futures_api_key(&self) -> &str {
        &self.futures_api_key
    }

    pub(crate) fn futures_api_secret_base64(&self) -> &str {
        &self.futures_api_secret_base64
    }
}

impl fmt::Debug for KrakenCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KrakenCredentials")
            .field("spot_api_key", &"[REDACTED]")
            .field("spot_api_secret_base64", &"[REDACTED]")
            .field("futures_api_key", &"[REDACTED]")
            .field("futures_api_secret_base64", &"[REDACTED]")
            .finish()
    }
}
