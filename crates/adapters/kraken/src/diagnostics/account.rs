//! 实现 Kraken 保存前账户身份、产品可访问性和共享权益诊断。
//! 本模块按 arbitern 使用 Spot balances 与 Futures accounts 执行一次性探测；API-key metadata
//! 权限推断和账户产品运行时不属于这里。

use crate::{KrakenCredentials, account::shared::account::KrakenPrivateAccountClient};
use arb_ports::AccountDataError;
use rust_decimal::Decimal;
use serde_json::Value;

/// Kraken logical-account identity after both arbitern product probes succeed.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct KrakenConnectionDiagnostics {
    pub exchange_account_id: String,
}

#[derive(Clone)]
pub struct KrakenConnectionDiagnosticsAdapter {
    client: KrakenPrivateAccountClient,
}

impl KrakenConnectionDiagnosticsAdapter {
    /// Builds the Kraken account-discovery Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: KrakenCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: KrakenPrivateAccountClient::new(credentials)?,
        })
    }

    /// Runs the two product calls used by arbitern create and takes identity from Futures accounts.
    ///
    /// # Errors
    ///
    /// Preserves the product-specific Kraken rejection so the UI can name the failing key pair.
    pub async fn diagnose(&self) -> Result<KrakenConnectionDiagnostics, AccountDataError> {
        let (_, futures) = tokio::try_join!(
            self.client.spot_balance(),
            self.client.futures_get(
                "/api/v3/accounts",
                "/derivatives/api/v3/accounts",
                "count=1",
            )
        )?;
        parse_connection_diagnostics(&futures)
    }

    /// Reads `arbitern`'s shared Spot/Futures margin-equity pool.
    ///
    /// # Errors
    ///
    /// Preserves Kraken Futures authentication/rejection errors and rejects a response without
    /// `accounts.flex.portfolioValue`.
    pub async fn shared_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let value = self
            .client
            .futures_get("/api/v3/accounts", "/derivatives/api/v3/accounts", "")
            .await?;
        parse_shared_wallet_equity(&value)
    }
}

fn parse_shared_wallet_equity(value: &Value) -> Result<Decimal, AccountDataError> {
    value
        .pointer("/accounts/flex/portfolioValue")
        .and_then(decimal_value)
        .ok_or_else(|| {
            AccountDataError::Transport(
                "Kraken Futures accounts omitted accounts.flex.portfolioValue".into(),
            )
        })
}

fn decimal_value(value: &Value) -> Option<Decimal> {
    match value {
        Value::String(value) => value.parse().ok(),
        Value::Number(value) => value.to_string().parse().ok(),
        _ => None,
    }
}

fn parse_connection_diagnostics(
    futures: &Value,
) -> Result<KrakenConnectionDiagnostics, AccountDataError> {
    let exchange_account_id = futures
        .get("accountUid")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AccountDataError::Transport("Kraken Futures accounts omitted accountUid".into())
        })?;
    Ok(KrakenConnectionDiagnostics {
        exchange_account_id: exchange_account_id.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::{parse_connection_diagnostics, parse_shared_wallet_equity};
    use rust_decimal::Decimal;

    #[test]
    fn connection_diagnostics_uses_the_futures_accounts_identity() {
        let diagnostics =
            parse_connection_diagnostics(&serde_json::json!({"accountUid":"42"})).unwrap();
        assert_eq!(diagnostics.exchange_account_id, "42");
    }

    #[test]
    fn connection_diagnostics_rejects_a_missing_futures_account_id() {
        assert!(parse_connection_diagnostics(&serde_json::json!({})).is_err());
    }

    #[test]
    fn parses_arbitern_shared_wallet_equity() {
        assert_eq!(
            parse_shared_wallet_equity(&serde_json::json!({
                "accounts": {"flex": {"portfolioValue": 42.125}}
            }))
            .unwrap(),
            Decimal::new(42_125, 3)
        );
    }
}
