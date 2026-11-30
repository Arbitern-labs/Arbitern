//! Binance 账户创建前的身份与产品能力诊断实现。
//!
//! 本模块使用签名 REST 读取账户 ID、现货/杠杆、Futures 与 Portfolio Margin 能力，输出稳定的
//! 诊断快照；它不启动私有流、不构造行情帧，也不执行下单。

use crate::shared::private::{BinanceCredentials, build_client, signed_get};
use arb_ports::AccountDataError;
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;

/// Binance identity and product capability snapshot returned by the `arbitern` account-create sequence.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct BinanceConnectionDiagnostics {
    pub exchange_account_id: String,
    /// Classic-account restrictions. Portfolio Margin follows arbitern's direct PAPI discovery and
    /// therefore does not request this endpoint.
    pub api_permissions: Option<BinanceApiPermissions>,
    /// Optional advisory state outside arbitern's product-discovery schema.
    pub enable_withdrawals: Option<bool>,
    pub portfolio_margin_retail_enabled: bool,
}

/// Exact non-funds API restrictions reported by Binance for the current key.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct BinanceApiPermissions {
    pub enable_margin: bool,
    pub enable_spot_and_margin_trading: bool,
    pub enable_futures: bool,
}

#[derive(Clone)]
pub struct BinanceConnectionDiagnosticsAdapter {
    client: reqwest::Client,
    credentials: BinanceCredentials,
    recv_window_ms: u64,
}

impl BinanceConnectionDiagnosticsAdapter {
    /// Builds the read-only Binance connection diagnostics Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: BinanceCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: build_client().map_err(AccountDataError::Authentication)?,
            credentials,
            recv_window_ms: 5_000,
        })
    }

    /// Verifies the signed key and follows arbitern's Spot-account → account-info flow, requesting API
    /// restrictions only for a Classic account.
    ///
    /// # Errors
    ///
    /// Preserves Binance rejection codes so the control plane can identify the failing stage.
    pub async fn diagnose(&self) -> Result<BinanceConnectionDiagnostics, AccountDataError> {
        let spot_account = signed_get(
            &self.client,
            &self.credentials,
            "https://api.binance.com",
            "/api/v3/account",
            self.recv_window_ms,
        )
        .await?;
        let account = self.account_info().await?;
        let exchange_account_id = identifier(&spot_account, "uid")?;
        let portfolio_margin_retail_enabled = boolean(&account, "isPortfolioMarginRetailEnabled")?;
        if portfolio_margin_retail_enabled {
            return Ok(BinanceConnectionDiagnostics {
                exchange_account_id,
                api_permissions: None,
                enable_withdrawals: None,
                portfolio_margin_retail_enabled,
            });
        }
        let permissions = signed_get(
            &self.client,
            &self.credentials,
            "https://api.binance.com",
            "/sapi/v1/account/apiRestrictions",
            self.recv_window_ms,
        )
        .await?;
        parse_classic_diagnostics(exchange_account_id, &permissions)
    }

    /// Detects Binance Portfolio Margin with the same account-info flag used by `arbitern`.
    ///
    /// # Errors
    ///
    /// Preserves Binance rejection codes and rejects an account-info response that omits the flag.
    pub async fn portfolio_margin_retail_enabled(&self) -> Result<bool, AccountDataError> {
        boolean(
            &self.account_info().await?,
            "isPortfolioMarginRetailEnabled",
        )
    }

    /// Reads the `arbitern` Futures/Portfolio wallet equity selected by the discovered account mode.
    ///
    /// # Errors
    ///
    /// Preserves Binance rejection codes and rejects an account payload without its `arbitern` equity
    /// field.
    pub async fn futures_wallet_equity(
        &self,
        portfolio_margin: bool,
    ) -> Result<Decimal, AccountDataError> {
        let (base, path, field) = if portfolio_margin {
            (
                "https://papi.binance.com",
                "/papi/v1/account",
                "accountEquity",
            )
        } else {
            (
                "https://fapi.binance.com",
                "/fapi/v3/account",
                "totalMarginBalance",
            )
        };
        let value = signed_get(
            &self.client,
            &self.credentials,
            base,
            path,
            self.recv_window_ms,
        )
        .await?;
        decimal_field(&value, field, "Binance futures wallet")
    }

    /// Values `arbitern`'s Binance Spot wallet in USDT with the all-symbol ticker snapshot.
    ///
    /// # Errors
    ///
    /// Preserves signed account failures and rejects malformed balance/ticker payloads.
    pub async fn spot_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let account = signed_get(
            &self.client,
            &self.credentials,
            "https://api.binance.com",
            "/api/v3/account",
            self.recv_window_ms,
        );
        let prices = async {
            let response = self
                .client
                .get("https://api.binance.com/api/v3/ticker/price")
                .send()
                .await
                .map_err(|error| AccountDataError::Transport(error.to_string()))?;
            let status = response.status().as_u16();
            let value: Value = response
                .json()
                .await
                .map_err(|error| AccountDataError::Transport(format!("invalid JSON: {error}")))?;
            if !(200..300).contains(&status) {
                return Err(AccountDataError::Rejected {
                    status,
                    code: "binance_ticker_error".into(),
                    message: "Binance ticker-price request failed".into(),
                });
            }
            Ok(value)
        };
        let (account, prices) = tokio::try_join!(account, prices)?;
        parse_spot_wallet_equity(&account, &prices)
    }

    async fn account_info(&self) -> Result<Value, AccountDataError> {
        signed_get(
            &self.client,
            &self.credentials,
            "https://api.binance.com",
            "/sapi/v1/account/info",
            self.recv_window_ms,
        )
        .await
    }
}

fn parse_spot_wallet_equity(
    account: &Value,
    ticker_prices: &Value,
) -> Result<Decimal, AccountDataError> {
    let balances = account
        .get("balances")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AccountDataError::Transport("Binance Spot account omitted balances".into())
        })?;
    let prices = ticker_prices
        .as_array()
        .ok_or_else(|| {
            AccountDataError::Transport("Binance ticker prices are not an array".into())
        })?
        .iter()
        .filter_map(|row| {
            Some((
                row.get("symbol")?.as_str()?.to_owned(),
                decimal_field(row, "price", "Binance ticker").ok()?,
            ))
        })
        .collect::<HashMap<_, _>>();
    let mut equity = Decimal::ZERO;
    for row in balances {
        let asset = row.get("asset").and_then(Value::as_str).ok_or_else(|| {
            AccountDataError::Transport("Binance Spot balance omitted asset".into())
        })?;
        let amount = decimal_field(row, "free", "Binance Spot balance")?
            + decimal_field(row, "locked", "Binance Spot balance")?;
        if amount.is_zero() {
            continue;
        }
        if asset == "USDT" {
            equity += amount;
        } else if let Some(price) = prices.get(&format!("{asset}USDT")) {
            equity += amount * *price;
        }
    }
    Ok(equity)
}

fn decimal_field(
    value: &Value,
    field: &'static str,
    label: &str,
) -> Result<Decimal, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| AccountDataError::Transport(format!("{label} omitted {field}")))
}

fn parse_classic_diagnostics(
    exchange_account_id: String,
    permissions: &Value,
) -> Result<BinanceConnectionDiagnostics, AccountDataError> {
    Ok(BinanceConnectionDiagnostics {
        exchange_account_id,
        api_permissions: Some(BinanceApiPermissions {
            enable_margin: boolean(permissions, "enableMargin")?,
            enable_spot_and_margin_trading: boolean(permissions, "enableSpotAndMarginTrading")?,
            enable_futures: boolean(permissions, "enableFutures")?,
        }),
        enable_withdrawals: permissions
            .get("enableWithdrawals")
            .and_then(Value::as_bool),
        portfolio_margin_retail_enabled: false,
    })
}

fn identifier(value: &Value, field: &'static str) -> Result<String, AccountDataError> {
    value
        .get(field)
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_u64().map(|value| value.to_string()))
        })
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::Transport(format!("Binance account response omitted {field}"))
        })
}

fn boolean(value: &Value, field: &'static str) -> Result<bool, AccountDataError> {
    value.get(field).and_then(Value::as_bool).ok_or_else(|| {
        AccountDataError::Transport(format!("Binance connection diagnostics omitted {field}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_missing_permission_flags() {
        let error = boolean(&serde_json::json!({}), "enableReading").unwrap_err();
        assert!(matches!(error, AccountDataError::Transport(_)));
    }

    #[test]
    fn ordinary_discovery_uses_only_the_arbitern_product_routing_flags() {
        let diagnostics = parse_classic_diagnostics(
            "42".into(),
            &serde_json::json!({
                "enableFutures": true,
                "enableMargin": false,
                "enableSpotAndMarginTrading": true,
                "enableWithdrawals": false
            }),
        )
        .unwrap();
        assert_eq!(diagnostics.exchange_account_id, "42");
        let permissions = diagnostics.api_permissions.unwrap();
        assert!(permissions.enable_futures);
        assert!(permissions.enable_spot_and_margin_trading);
        assert!(!permissions.enable_margin);
        assert_eq!(diagnostics.enable_withdrawals, Some(false));
    }

    #[test]
    fn classic_discovery_does_not_require_non_arbitern_advisory_flags() {
        let diagnostics = parse_classic_diagnostics(
            "42".into(),
            &serde_json::json!({
                "enableFutures": false,
                "enableMargin": false,
                "enableSpotAndMarginTrading": true,
            }),
        )
        .unwrap();
        assert!(!diagnostics.portfolio_margin_retail_enabled);
        assert!(!diagnostics.api_permissions.unwrap().enable_futures);
        assert_eq!(diagnostics.enable_withdrawals, None);
    }

    #[test]
    fn account_identifier_accepts_the_numeric_uid_used_by_arbitern() {
        assert_eq!(
            identifier(&serde_json::json!({"uid": 42}), "uid").unwrap(),
            "42"
        );
    }

    #[test]
    fn values_arbitern_spot_wallet_in_usdt() {
        let equity = parse_spot_wallet_equity(
            &serde_json::json!({"balances": [
                {"asset":"USDT","free":"1","locked":"2"},
                {"asset":"BTC","free":"0.25","locked":"0"},
                {"asset":"UNKNOWN","free":"5","locked":"0"}
            ]}),
            &serde_json::json!([{"symbol":"BTCUSDT","price":"200"}]),
        )
        .unwrap();
        assert_eq!(equity, Decimal::from(53));
    }
}
