//! 使用 OKX 账户配置与余额接口验证凭据、发现账户身份和 arbitern 支持的产品能力实现。
//! 输入是未持久化凭据，输出脱敏诊断和钱包估值；本模块不保存秘密，也不启动长期账户或行情会话。

use crate::{
    account::shared::session::OkxPrivateAccountClient, shared::credentials::OkxCredentials,
};
use arb_ports::AccountDataError;
use rust_decimal::Decimal;
use serde_json::Value;

/// Read-only OKX account identity and mode returned during account creation.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct OkxConnectionDiagnostics {
    pub exchange_account_id: String,
    pub can_trade: bool,
    pub can_withdraw: bool,
    pub account_level: String,
}

#[derive(Clone)]
pub struct OkxConnectionDiagnosticsAdapter {
    client: OkxPrivateAccountClient,
}

impl OkxConnectionDiagnosticsAdapter {
    /// Builds the OKX account-discovery Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: OkxCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: OkxPrivateAccountClient::new(credentials)?,
        })
    }

    /// Reads `/api/v5/account/config` and preserves OKX rejection codes.
    ///
    /// # Errors
    ///
    /// Returns an error when OKX rejects the key or omits required account-mode fields.
    pub async fn diagnose(&self) -> Result<OkxConnectionDiagnostics, AccountDataError> {
        let value = self.client.get("/api/v5/account/config").await?;
        parse_account_config(&value)
    }

    /// Reads arbitern's shared OKX trading-account equity.
    ///
    /// # Errors
    ///
    /// Preserves OKX rejection codes and rejects a balance payload without `totalEq`.
    pub async fn trading_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        parse_trading_wallet_equity(&self.client.get("/api/v5/account/balance").await?)
    }
}

fn parse_trading_wallet_equity(value: &Value) -> Result<Decimal, AccountDataError> {
    value
        .pointer("/data/0/totalEq")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<Decimal>().ok())
        .ok_or_else(|| AccountDataError::Transport("OKX account/balance omitted totalEq".into()))
}

fn parse_account_config(value: &Value) -> Result<OkxConnectionDiagnostics, AccountDataError> {
    let config = value.pointer("/data/0").ok_or_else(|| {
        AccountDataError::Transport("OKX account/config returned no account".into())
    })?;
    let permissions = text(config, "perm")?;
    let permissions = permissions.split(',').collect::<Vec<_>>();
    Ok(OkxConnectionDiagnostics {
        exchange_account_id: text(config, "uid")?.to_owned(),
        can_trade: permissions.contains(&"trade"),
        can_withdraw: permissions.contains(&"withdraw"),
        account_level: text(config, "acctLv")?.to_owned(),
    })
}

fn text<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AccountDataError::Transport(format!("OKX account/config omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_the_account_config_fields_used_by_arbitern() {
        let diagnostics = parse_account_config(&serde_json::json!({
            "data": [{
                "uid": "42",
                "perm": "read_only,trade",
                "acctLv": "3"
            }]
        }))
        .unwrap();
        assert_eq!(diagnostics.exchange_account_id, "42");
        assert!(diagnostics.can_trade);
        assert!(!diagnostics.can_withdraw);
        assert_eq!(diagnostics.account_level, "3");
    }

    #[test]
    fn reports_withdraw_permission_separately_from_trade() {
        let diagnostics = parse_account_config(&serde_json::json!({
            "data": [{"uid": "42", "perm": "read_only,trade,withdraw", "acctLv": "3"}]
        }))
        .unwrap();
        assert!(diagnostics.can_trade);
        assert!(diagnostics.can_withdraw);
    }

    #[test]
    fn permission_tokens_match_arbitern_without_whitespace_normalization() {
        let diagnostics = parse_account_config(&serde_json::json!({
            "data": [{"uid": "42", "perm": "read_only, trade", "acctLv": "3"}]
        }))
        .unwrap();
        assert!(!diagnostics.can_trade);
    }

    #[test]
    fn parses_arbitern_trading_wallet_equity() {
        assert_eq!(
            parse_trading_wallet_equity(&serde_json::json!({
                "data": [{"totalEq": "321.25"}]
            }))
            .unwrap(),
            Decimal::new(32_125, 2)
        );
    }
}
