//! 通过签名 REST 调用验证 Bybit 凭据，并发现账户身份与保证金能力。
//! 将原始账户响应归一化为连接诊断和产品初始化所需的权益事实。
//! 长期私有流、账户快照和订单执行由各产品模块负责。
use crate::shared::private::{BybitCredentials, BybitPrivateRest, BybitPrivateRestError};
use arb_ports::AccountDataError;
use rust_decimal::Decimal;
use serde_json::Value;

/// Read-only Bybit API-key identity and product permissions used during account creation.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct BybitConnectionDiagnostics {
    pub exchange_account_id: String,
    pub read_only: bool,
    pub contract_trade: bool,
    pub derivatives_trade: bool,
    pub spot_trade: bool,
    pub withdraw_enabled: bool,
}

#[derive(Clone)]
pub struct BybitConnectionDiagnosticsAdapter {
    rest: BybitPrivateRest,
}

impl BybitConnectionDiagnosticsAdapter {
    /// Builds the read-only Bybit account-discovery Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: BybitCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            rest: BybitPrivateRest::new(credentials)
                .map_err(BybitPrivateRestError::into_account)?,
        })
    }

    /// Verifies the key and discovers the product families enabled on it.
    ///
    /// # Errors
    ///
    /// Preserves Bybit rejection codes so the control plane can identify the failing stage.
    pub async fn diagnose(&self) -> Result<BybitConnectionDiagnostics, AccountDataError> {
        let value = self.signed_get("/v5/user/query-api", "").await?;
        parse_query_api(&value)
    }

    /// Reads `arbitern`'s single unified wallet equity.
    ///
    /// # Errors
    ///
    /// Preserves Bybit authentication/rejection errors and rejects a malformed wallet response.
    pub async fn unified_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let value = self
            .signed_get("/v5/account/wallet-balance", "accountType=UNIFIED")
            .await?;
        parse_unified_wallet_equity(&value)
    }
}

fn parse_unified_wallet_equity(value: &Value) -> Result<Decimal, AccountDataError> {
    decimal(
        value.pointer("/result/list/0/totalEquity"),
        "Bybit unified wallet totalEquity",
    )
}

fn parse_query_api(value: &Value) -> Result<BybitConnectionDiagnostics, AccountDataError> {
    let result = value
        .get("result")
        .ok_or_else(|| AccountDataError::Transport("Bybit query-api has no result".into()))?;
    let permissions = result
        .get("permissions")
        .ok_or_else(|| AccountDataError::Transport("Bybit query-api has no permissions".into()))?;
    let read_only = integer(result, "readOnly")? != 0;
    Ok(BybitConnectionDiagnostics {
        exchange_account_id: identifier(result, "userID")?,
        read_only,
        contract_trade: !read_only && permission_group_non_empty(permissions, "ContractTrade")?,
        derivatives_trade: !read_only && permission_group_non_empty(permissions, "Derivatives")?,
        spot_trade: !read_only && permission_group_non_empty(permissions, "Spot")?,
        // arbitern 0.0.80 的 query-api schema 不要求 Wallet；资金权限仅作提示，缺失时不能
        // 反过来阻断账户发现。
        withdraw_enabled: contains_optional_permission(permissions, "Wallet", "Withdraw"),
    })
}

impl BybitConnectionDiagnosticsAdapter {
    async fn signed_get(&self, path: &str, query: &str) -> Result<Value, AccountDataError> {
        self.rest
            .signed_get(path, query)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit account rejection"))
            .map_err(BybitPrivateRestError::into_account)
    }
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
        .ok_or_else(|| AccountDataError::Transport(format!("Bybit query-api omitted {field}")))
}

fn integer(value: &Value, field: &'static str) -> Result<i64, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_i64)
        .ok_or_else(|| AccountDataError::Transport(format!("Bybit query-api omitted {field}")))
}

fn permission_group_non_empty(
    value: &Value,
    field: &'static str,
) -> Result<bool, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(|values| !values.is_empty())
        .ok_or_else(|| AccountDataError::Transport(format!("Bybit query-api omitted {field}")))
}

fn contains_optional_permission(value: &Value, field: &str, permission: &str) -> bool {
    value
        .get(field)
        .and_then(Value::as_array)
        .is_some_and(|values| {
            values
                .iter()
                .any(|value| value.as_str() == Some(permission))
        })
}

fn decimal(value: Option<&Value>, field: &str) -> Result<Decimal, AccountDataError> {
    value
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<Decimal>().ok())
        .ok_or_else(|| AccountDataError::Transport(format!("{field} is missing or invalid")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numeric_and_string_account_identifiers() {
        assert_eq!(
            identifier(&serde_json::json!({"userID": 42}), "userID").unwrap(),
            "42"
        );
        assert_eq!(
            identifier(&serde_json::json!({"userID": "43"}), "userID").unwrap(),
            "43"
        );
    }

    #[test]
    fn rejects_missing_permission_arrays() {
        let error = permission_group_non_empty(&serde_json::json!({}), "Spot").unwrap_err();
        assert!(matches!(error, AccountDataError::Transport(_)));
    }

    #[test]
    fn query_api_follows_arbitern_nonempty_product_groups() {
        let diagnostics = parse_query_api(&serde_json::json!({
            "result": {
                "userID": "42",
                "readOnly": 0,
                "permissions": {
                    "ContractTrade": ["Order", "Position"],
                    "Derivatives": ["DerivativesTrade"],
                    "Spot": ["SpotTrade"],
                    "Wallet": ["AccountTransfer"]
                }
            }
        }))
        .unwrap();
        assert!(diagnostics.contract_trade);
        assert!(diagnostics.derivatives_trade);
        assert!(diagnostics.spot_trade);
        assert!(!diagnostics.withdraw_enabled);
        assert!(!diagnostics.read_only);
    }

    #[test]
    fn query_api_only_marks_the_optional_exact_withdraw_permission() {
        let diagnostics = parse_query_api(&serde_json::json!({
            "result": {
                "userID": "42",
                "readOnly": 0,
                "permissions": {
                    "ContractTrade": [],
                    "Derivatives": [],
                    "Spot": [],
                    "Wallet": ["AccountTransfer"]
                }
            }
        }))
        .unwrap();
        assert!(!diagnostics.withdraw_enabled);

        let diagnostics = parse_query_api(&serde_json::json!({
            "result": {
                "userID": "42",
                "readOnly": 0,
                "permissions": {
                    "ContractTrade": [],
                    "Derivatives": [],
                    "Spot": [],
                    "Wallet": ["Withdraw"]
                }
            }
        }))
        .unwrap();
        assert!(diagnostics.withdraw_enabled);

        let diagnostics = parse_query_api(&serde_json::json!({
            "result": {
                "userID": "42",
                "readOnly": 0,
                "permissions": {
                    "ContractTrade": ["Order"],
                    "Derivatives": [],
                    "Spot": []
                }
            }
        }))
        .unwrap();
        assert!(diagnostics.contract_trade);
        assert!(!diagnostics.withdraw_enabled);
    }

    #[test]
    fn query_api_read_only_blocks_nonempty_product_groups() {
        let diagnostics = parse_query_api(&serde_json::json!({
            "result": {
                "userID": "42",
                "readOnly": 1,
                "permissions": {
                    "ContractTrade": ["Order"],
                    "Derivatives": ["Other"],
                    "Spot": ["Other"],
                    "Wallet": []
                }
            }
        }))
        .unwrap();
        assert!(diagnostics.read_only);
        assert!(!diagnostics.contract_trade);
        assert!(!diagnostics.derivatives_trade);
        assert!(!diagnostics.spot_trade);
    }

    #[test]
    fn parses_arbitern_unified_wallet_equity() {
        assert_eq!(
            parse_unified_wallet_equity(&serde_json::json!({
                "result": {"list": [{"totalEquity": "123.45"}]}
            }))
            .unwrap(),
            Decimal::new(12_345, 2)
        );
    }
}
