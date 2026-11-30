//! 通过签名 REST 探测发现 Bitget 账户模式并验证凭据。
//! 将 Classic 或 Unified 账户响应转换为连接诊断、权限和权益事实，供产品初始化使用。
//! 本模块不维护长期账户流，也不直接实现账户快照或订单执行。
use crate::shared::private::{BitgetCredentials, BitgetPrivateRest, BitgetPrivateRestError};
use arb_ports::AccountDataError;
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;

const BASE_URL: &str = "https://api.bitget.com";

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum BitgetAccountMode {
    Classic,
    Unified,
}

/// Mode-specific permission facts returned by Bitget without exposing account identity or secrets.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum BitgetApiPermissions {
    Classic {
        order_write: bool,
        position_write: bool,
        spot_write: bool,
    },
    Unified {
        read_and_write: bool,
        uta_trade: bool,
        uta_management: bool,
    },
}

/// Bitget identity and write-capable products discovered from the key itself.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct BitgetConnectionDiagnostics {
    pub exchange_account_id: String,
    pub account_mode: BitgetAccountMode,
    pub api_permissions: BitgetApiPermissions,
    pub futures_trade: bool,
    pub spot_trade: bool,
    pub withdraw_enabled: bool,
}

#[derive(Clone)]
pub struct BitgetConnectionDiagnosticsAdapter {
    rest: BitgetPrivateRest,
}

impl BitgetConnectionDiagnosticsAdapter {
    /// Builds the Bitget account-discovery Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: BitgetCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            rest: BitgetPrivateRest::new(credentials)
                .map_err(BitgetPrivateRestError::into_account)?,
        })
    }

    /// Detects classic versus UTA mode, then reads the matching permission source.
    ///
    /// # Errors
    ///
    /// Preserves Bitget rejection codes for the control plane.
    pub async fn diagnose(&self) -> Result<BitgetConnectionDiagnostics, AccountDataError> {
        match self.account_mode().await? {
            BitgetAccountMode::Classic => self.diagnose_classic().await,
            BitgetAccountMode::Unified => {
                let settings = self.signed_get("/api/v3/account/settings").await?;
                self.diagnose_unified(&settings).await
            }
        }
    }

    /// Sums `arbitern`'s classic USDT/USDC futures-wallet equities.
    ///
    /// # Errors
    ///
    /// Preserves Bitget rejection codes and rejects either product response when its matching
    /// margin-coin account is absent.
    #[allow(clippy::similar_names)]
    pub async fn classic_futures_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let (usdt_wallet, usdc_wallet) = tokio::try_join!(
            self.signed_get("/api/v2/mix/account/accounts?productType=USDT-FUTURES"),
            self.signed_get("/api/v2/mix/account/accounts?productType=USDC-FUTURES")
        )?;
        Ok(parse_classic_futures_equity(&usdt_wallet, "USDT")?
            + parse_classic_futures_equity(&usdc_wallet, "USDC")?)
    }

    /// Values `arbitern`'s classic Spot wallet in USDT using Bitget's public Spot ticker snapshot.
    ///
    /// # Errors
    ///
    /// Preserves signed asset errors and rejects malformed asset/ticker payloads.
    pub async fn classic_spot_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let assets = self.signed_get("/api/v2/spot/account/assets");
        let tickers = async {
            let response = self
                .rest
                .client()
                .get(format!("{BASE_URL}/api/v3/market/tickers?category=SPOT"))
                .send()
                .await
                .map_err(|error| AccountDataError::Transport(error.to_string()))?;
            let status = response.status().as_u16();
            let value: Value = response
                .json()
                .await
                .map_err(|error| AccountDataError::Transport(format!("invalid JSON: {error}")))?;
            let code = value
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !(200..300).contains(&status) || code != "00000" {
                return Err(AccountDataError::Rejected {
                    status,
                    code: code.into(),
                    message: value
                        .get("msg")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown Bitget ticker rejection")
                        .into(),
                });
            }
            Ok(value)
        };
        let (assets, tickers) = tokio::try_join!(assets, tickers)?;
        parse_classic_spot_equity(&assets, &tickers)
    }

    /// Reads `arbitern`'s unified-account `usdtEquity`.
    ///
    /// # Errors
    ///
    /// Preserves Bitget rejection codes and rejects a UTA asset response without `usdtEquity`.
    pub async fn unified_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let value = self.signed_get("/api/v3/account/assets").await?;
        let data = value.get("data").ok_or_else(|| {
            AccountDataError::Transport("Bitget UTA account/assets omitted data".into())
        })?;
        decimal_field(data, "usdtEquity", "Bitget UTA account/assets")
    }

    /// Resolves classic versus UTA mode using Bitget's documented transition codes.
    ///
    /// # Errors
    ///
    /// Preserves any rejection other than the two codes that mean “classic account”.
    pub async fn account_mode(&self) -> Result<BitgetAccountMode, AccountDataError> {
        match self.signed_get("/api/v3/account/settings").await {
            Ok(value)
                if value.pointer("/data/accountMode").and_then(Value::as_str)
                    == Some("unified") =>
            {
                Ok(BitgetAccountMode::Unified)
            }
            Ok(value) => Err(AccountDataError::Rejected {
                status: 200,
                code: "bitget_account_transition".into(),
                message: format!(
                    "Bitget account mode {} is transitional and cannot be initialized safely",
                    value
                        .pointer("/data/accountMode")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                ),
            }),
            Err(AccountDataError::Rejected { code, .. })
                if matches!(code.as_str(), "25245" | "40084") =>
            {
                Ok(BitgetAccountMode::Classic)
            }
            Err(error) => Err(error),
        }
    }

    async fn diagnose_classic(&self) -> Result<BitgetConnectionDiagnostics, AccountDataError> {
        let value = self.signed_get("/api/v2/spot/account/info").await?;
        parse_classic_diagnostics(&value)
    }

    async fn diagnose_unified(
        &self,
        settings_value: &Value,
    ) -> Result<BitgetConnectionDiagnostics, AccountDataError> {
        let value = self.signed_get("/api/v3/account/info").await?;
        parse_unified_diagnostics(settings_value, &value)
    }

    async fn signed_get(&self, path: &str) -> Result<Value, AccountDataError> {
        self.rest
            .signed_request(Method::GET, path, "", "", &[])
            .await
            .and_then(|response| response.into_value("unknown Bitget account rejection"))
            .map_err(BitgetPrivateRestError::into_account)
    }
}

fn parse_classic_futures_equity(
    value: &Value,
    margin_coin: &str,
) -> Result<Decimal, AccountDataError> {
    let row = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get("marginCoin").and_then(Value::as_str) == Some(margin_coin))
        })
        .ok_or_else(|| {
            AccountDataError::Transport(format!(
                "Bitget classic futures omitted {margin_coin} margin account"
            ))
        })?;
    decimal_field(row, "usdtEquity", "Bitget classic futures account")
}

fn parse_classic_spot_equity(assets: &Value, tickers: &Value) -> Result<Decimal, AccountDataError> {
    let assets = assets
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountDataError::Transport("Bitget Spot assets omitted data".into()))?;
    let prices = tickers
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountDataError::Transport("Bitget Spot tickers omitted data".into()))?
        .iter()
        .filter_map(|row| {
            Some((
                row.get("symbol")?.as_str()?.to_owned(),
                optional_decimal_field(row, "lastPrice")?,
            ))
        })
        .collect::<HashMap<_, _>>();
    let mut equity = Decimal::ZERO;
    for row in assets {
        let asset = row
            .get("coin")
            .and_then(Value::as_str)
            .ok_or_else(|| AccountDataError::Transport("Bitget Spot asset omitted coin".into()))?;
        let amount = decimal_field(row, "available", "Bitget Spot asset")?
            + decimal_field(row, "frozen", "Bitget Spot asset")?
            + decimal_field(row, "locked", "Bitget Spot asset")?;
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

fn optional_decimal_field(value: &Value, field: &'static str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(Value::as_str)
        .and_then(|value| value.parse().ok())
}

fn decimal_field(
    value: &Value,
    field: &'static str,
    label: &str,
) -> Result<Decimal, AccountDataError> {
    optional_decimal_field(value, field)
        .ok_or_else(|| AccountDataError::Transport(format!("{label} omitted {field}")))
}

fn parse_classic_diagnostics(
    value: &Value,
) -> Result<BitgetConnectionDiagnostics, AccountDataError> {
    let data = data_object(value, "Bitget classic account/info")?;
    let authorities = string_array(data, "authorities")?;
    let order_write = authorities.iter().any(|value| value == "coow");
    let position_write = authorities.iter().any(|value| value == "cpow");
    let spot_write = authorities.iter().any(|value| value == "stow");
    Ok(BitgetConnectionDiagnostics {
        exchange_account_id: text(data, "userId")?.to_owned(),
        account_mode: BitgetAccountMode::Classic,
        api_permissions: BitgetApiPermissions::Classic {
            order_write,
            position_write,
            spot_write,
        },
        // arbitern 0.0.80 discovers the Classic Futures wallet from `coow` alone. `cpow` remains
        // observable diagnostics, but must not reject an account arbitern accepts.
        futures_trade: order_write,
        spot_trade: spot_write,
        withdraw_enabled: authorities.iter().any(|value| value == "wwow"),
    })
}

fn parse_unified_diagnostics(
    settings_value: &Value,
    account_value: &Value,
) -> Result<BitgetConnectionDiagnostics, AccountDataError> {
    let settings = data_object(settings_value, "Bitget UTA settings")?;
    let account_mode = text(settings, "accountMode")?;
    if account_mode != "unified" {
        return Err(AccountDataError::Rejected {
            status: 200,
            code: "bitget_account_transition".into(),
            message: format!(
                "Bitget account mode {account_mode} is transitional and cannot be initialized safely"
            ),
        });
    }
    let data = data_object(account_value, "Bitget UTA account/info")?;
    let permissions = string_array(data, "permissions")?;
    let read_and_write = data.get("permType").and_then(Value::as_str) == Some("read-and-write");
    let uta_trade = permissions.iter().any(|value| value == "uta_trade");
    let uta_management = permissions.iter().any(|value| value == "uta_mgt");
    // arbitern 0.0.80 intentionally decodes only userId + permissions for UTA and enables both
    // products from `uta_trade`. `permType` and `uta_mgt` are advisory facts, not product gates.
    let can_trade = uta_trade;
    Ok(BitgetConnectionDiagnostics {
        exchange_account_id: text(data, "userId")?.to_owned(),
        account_mode: BitgetAccountMode::Unified,
        api_permissions: BitgetApiPermissions::Unified {
            read_and_write,
            uta_trade,
            uta_management,
        },
        futures_trade: can_trade,
        spot_trade: can_trade,
        withdraw_enabled: permissions.iter().any(|value| value == "withdraw"),
    })
}

fn data_object<'a>(value: &'a Value, label: &str) -> Result<&'a Value, AccountDataError> {
    value
        .get("data")
        .filter(|value| value.is_object())
        .ok_or_else(|| AccountDataError::Transport(format!("{label} has no data object")))
}

fn text<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AccountDataError::Transport(format!("Bitget response omitted {field}")))
}

fn string_array(value: &Value, field: &'static str) -> Result<Vec<String>, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .ok_or_else(|| AccountDataError::Transport(format!("Bitget response omitted {field}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_permission_arrays_without_guessing_missing_fields() {
        assert_eq!(
            string_array(
                &serde_json::json!({"authorities":["coow","stow"]}),
                "authorities"
            )
            .unwrap(),
            vec!["coow", "stow"]
        );
        assert!(string_array(&serde_json::json!({}), "authorities").is_err());
    }

    #[test]
    fn classic_permissions_match_arbitern_wallet_discovery() {
        let diagnostics = parse_classic_diagnostics(&serde_json::json!({
            "data": {"userId":"42", "authorities":["coow", "cpow", "stow"]}
        }))
        .unwrap();
        assert_eq!(diagnostics.account_mode, BitgetAccountMode::Classic);
        assert!(diagnostics.futures_trade);
        assert!(diagnostics.spot_trade);
        assert!(!diagnostics.withdraw_enabled);
    }

    #[test]
    fn uta_trade_enables_both_arbitern_wallets() {
        let diagnostics = parse_unified_diagnostics(
            &serde_json::json!({"data":{"accountMode":"unified"}}),
            &serde_json::json!({"data":{"userId":"42", "permType":"read-and-write", "permissions":["uta_trade", "uta_mgt"]}}),
        )
        .unwrap();
        assert_eq!(diagnostics.account_mode, BitgetAccountMode::Unified);
        assert!(diagnostics.futures_trade);
        assert!(diagnostics.spot_trade);
        assert!(!diagnostics.withdraw_enabled);
    }

    #[test]
    fn classic_futures_matches_arbitern_and_uses_coow_without_cpow() {
        let diagnostics = parse_classic_diagnostics(&serde_json::json!({
            "data": {"userId":"42", "authorities":["coow", "stow"]}
        }))
        .unwrap();
        assert!(diagnostics.futures_trade);
        assert!(diagnostics.spot_trade);
    }

    #[test]
    fn classic_withdraw_requires_the_exact_write_authority() {
        let diagnostics = parse_classic_diagnostics(&serde_json::json!({
            "data": {"userId":"42", "authorities":["coow", "cpow", "wtow"]}
        }))
        .unwrap();
        assert!(!diagnostics.withdraw_enabled);

        let diagnostics = parse_classic_diagnostics(&serde_json::json!({
            "data": {"userId":"42", "authorities":["coow", "cpow", "wwow"]}
        }))
        .unwrap();
        assert!(diagnostics.withdraw_enabled);
    }

    #[test]
    fn uta_matches_arbitern_and_uses_uta_trade_as_the_only_product_gate() {
        let settings = &serde_json::json!({"data":{"accountMode":"unified"}});
        let read_only = parse_unified_diagnostics(
            settings,
            &serde_json::json!({"data":{"userId":"42", "permType":"read-only", "permissions":["uta_trade", "uta_mgt"]}}),
        )
        .unwrap();
        assert!(read_only.futures_trade);
        assert!(read_only.spot_trade);

        let missing_management = parse_unified_diagnostics(
            settings,
            &serde_json::json!({"data":{"userId":"42", "permType":"read-and-write", "permissions":["uta_trade"]}}),
        )
        .unwrap();
        assert!(missing_management.futures_trade);
        assert!(missing_management.spot_trade);
    }

    #[test]
    fn uta_withdraw_is_independent_of_trade_permissions() {
        let diagnostics = parse_unified_diagnostics(
            &serde_json::json!({"data":{"accountMode":"unified"}}),
            &serde_json::json!({"data":{"userId":"42", "permType":"read-only", "permissions":["withdraw"]}}),
        )
        .unwrap();
        assert!(diagnostics.withdraw_enabled);
        assert!(!diagnostics.futures_trade);
        assert!(!diagnostics.spot_trade);
    }

    #[test]
    fn uta_does_not_require_the_perm_type_arbitern_does_not_decode() {
        let diagnostics = parse_unified_diagnostics(
            &serde_json::json!({"data":{"accountMode":"unified"}}),
            &serde_json::json!({"data":{"userId":"42", "permissions":["uta_trade", "uta_mgt"]}}),
        )
        .unwrap();
        assert!(diagnostics.futures_trade);
        assert!(diagnostics.spot_trade);
    }

    #[test]
    fn classic_futures_equity_requires_the_matching_margin_coin() {
        assert_eq!(
            parse_classic_futures_equity(
                &serde_json::json!({"data":[
                    {"marginCoin":"USDT","usdtEquity":"12.5"}
                ]}),
                "USDT"
            )
            .unwrap(),
            Decimal::new(125, 1)
        );
        assert!(parse_classic_futures_equity(&serde_json::json!({"data":[]}), "USDC").is_err());
    }

    #[test]
    fn values_arbitern_classic_spot_wallet_in_usdt() {
        let equity = parse_classic_spot_equity(
            &serde_json::json!({"data":[
                {"coin":"USDT","available":"1","frozen":"2","locked":"0"},
                {"coin":"BTC","available":"0.5","frozen":"0","locked":"0"}
            ]}),
            &serde_json::json!({"data":[
                {"symbol":"BTCUSDT","lastPrice":"100"}
            ]}),
        )
        .unwrap();
        assert_eq!(equity, Decimal::from(53));
    }
}
