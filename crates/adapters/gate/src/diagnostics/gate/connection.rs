//! 探测一个 Gate 凭据可用的账户身份、统一账户模式和各产品交易能力。
//! `diagnose` 并发调用签名 REST 端点，输出供账户发现使用的产品开关和交易所账户 ID；
//! 未激活（`USER_NOT_FOUND`）的 USDT 合约账户按已开通处理，权益记为 0。
//! 本模块不启动长期私有流、不生成订单，也不承担账户快照的持续刷新。
//!

use crate::shared::private::{
    BASE_URL, GateCredentials, GatePrivateRestError, futures_account_inactive, private_client,
    signed_request,
};
use arb_ports::AccountDataError;
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;

/// Standard Gate products discovered from the same account endpoints used by arbitern.
#[derive(Debug, Clone, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // arbitern discovery returns five independent product flags.
pub struct GateConnectionDiagnostics {
    pub exchange_account_id: String,
    pub unified_account: bool,
    pub futures_trade: bool,
    pub spot_trade: bool,
    pub stock_trade: bool,
    pub cross_exchange_enabled: bool,
}

/// Gate `CrossEx` account-mode result returned by its independent private API.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct GateCrossExConnectionDiagnostics {
    pub exchange_account_id: String,
    pub cross_exchange_enabled: bool,
}

#[derive(Clone)]
pub struct GateConnectionDiagnosticsAdapter {
    client: reqwest::Client,
    credentials: GateCredentials,
}

impl GateConnectionDiagnosticsAdapter {
    /// Builds the Gate account-discovery Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: GateCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: private_client().map_err(GatePrivateRestError::into_account)?,
            credentials,
        })
    }

    /// Discovers every `arbitern` Gate product under the same logical Gate account.
    ///
    /// # Errors
    ///
    /// Preserves Gate rejection labels unless they explicitly mean that a product is unopened.
    pub async fn diagnose(&self) -> Result<GateConnectionDiagnostics, AccountDataError> {
        // arbitern 先并发读取身份与账户模式；随后四个产品探针也并发执行，避免某个慢
        // 产品把其余钱包能力串行阻塞。
        let (account_id, unified) =
            tokio::try_join!(self.account_id(), self.get("/unified/unified_mode", ""))?;
        let unified_account = unified.get("mode").and_then(Value::as_str) != Some("classic");
        let futures_allowed = unified
            .pointer("/settings/usdt_futures")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let futures = async {
            if futures_allowed {
                match self
                    .probe_with("/futures/usdt/accounts", "", standard_product_unavailable)
                    .await
                {
                    // 未激活的合约账户仍是可交易产品，划入资金后即可使用。
                    Err(error) if futures_account_inactive(&error) => Ok(Some(Value::Null)),
                    other => other,
                }
            } else {
                Ok(None)
            }
        };
        let (futures, spot, stock, cross_ex) = tokio::try_join!(
            futures,
            self.probe_with(
                "/spot/accounts",
                "currency=USDT",
                standard_product_unavailable
            ),
            self.probe_with("/stock/users/assets", "", standard_product_unavailable),
            self.probe_with("/crossex/accounts", "", cross_ex_product_unavailable)
        )?;
        let futures_trade = futures.is_some();
        let spot_trade = spot.is_some();
        let stock_trade = stock
            .and_then(|value| value.get("user_exists").and_then(Value::as_bool))
            .unwrap_or(false);
        let cross_exchange_enabled = cross_ex
            .as_ref()
            .and_then(|value| value.get("account_mode"))
            .and_then(Value::as_str)
            == Some("CROSS_EXCHANGE");
        Ok(GateConnectionDiagnostics {
            exchange_account_id: account_id,
            unified_account,
            futures_trade,
            spot_trade,
            stock_trade,
            cross_exchange_enabled,
        })
    }

    /// Discovers the independent Gate `CrossEx` account mode.
    ///
    /// # Errors
    ///
    /// Returns transport/authentication failures while mapping a documented unopened product to
    /// `cross_exchange_enabled = false`.
    pub async fn diagnose_cross_ex(
        &self,
    ) -> Result<GateCrossExConnectionDiagnostics, AccountDataError> {
        let (account_id, account) = tokio::try_join!(
            self.account_id(),
            self.probe_with("/crossex/accounts", "", cross_ex_product_unavailable)
        )?;
        Ok(GateCrossExConnectionDiagnostics {
            exchange_account_id: account_id,
            cross_exchange_enabled: account
                .as_ref()
                .and_then(|value| value.get("account_mode"))
                .and_then(Value::as_str)
                == Some("CROSS_EXCHANGE"),
        })
    }

    /// Reads `arbitern`'s Gate unified-account total equity.
    ///
    /// # Errors
    ///
    /// Preserves Gate rejection labels and rejects a payload without the documented equity field.
    pub async fn unified_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let value = self.get("/unified/accounts", "").await?;
        decimal_field(
            &value,
            "unified_account_total_equity",
            "Gate unified account",
        )
    }

    /// Reads `arbitern`'s classic USDT Futures wallet equity (`total + unrealised_pnl`).
    ///
    /// # Errors
    ///
    /// Preserves Gate rejection labels and rejects malformed numeric fields.
    pub async fn classic_futures_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let value = match self.get("/futures/usdt/accounts", "").await {
            Err(error) if futures_account_inactive(&error) => return Ok(Decimal::ZERO),
            other => other?,
        };
        Ok(decimal_field(&value, "total", "Gate Futures account")?
            + decimal_field(&value, "unrealised_pnl", "Gate Futures account")?)
    }

    /// Values `arbitern`'s classic Gate Spot wallet in USDT using the public all-ticker snapshot.
    ///
    /// # Errors
    ///
    /// Preserves signed balance failures and rejects malformed balance/ticker payloads.
    pub async fn classic_spot_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let balances = self.get("/spot/accounts", "");
        let tickers = async {
            let response = self
                .client
                .get(format!("{BASE_URL}/spot/tickers"))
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
                    code: "gate_ticker_error".into(),
                    message: "Gate Spot ticker request failed".into(),
                });
            }
            Ok(value)
        };
        let (balances, tickers) = tokio::try_join!(balances, tickers)?;
        parse_classic_spot_equity(&balances, &tickers)
    }

    /// Reads `arbitern`'s Gate stock-wallet equity.
    ///
    /// # Errors
    ///
    /// Preserves Gate rejection labels and rejects a response without `equity`.
    pub async fn stock_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let value = self.get("/stock/users/assets", "").await?;
        decimal_field(&value, "equity", "Gate stock assets")
    }

    /// Reads `arbitern`'s Gate `CrossEx` margin-balance equity.
    ///
    /// # Errors
    ///
    /// Preserves Gate rejection labels and rejects a response without `margin_balance`.
    pub async fn cross_ex_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let value = self.get("/crossex/accounts", "").await?;
        decimal_field(&value, "margin_balance", "Gate CrossEx account")
    }

    /// Reads the Gate UID. `/account/detail` needs the optional "Account" key permission, so a
    /// trading-only key falls back to the same UID exposed by the unified or USDT Futures account.
    async fn account_id(&self) -> Result<String, AccountDataError> {
        let detail = match self.get("/account/detail", "").await {
            Err(AccountDataError::Rejected { status, code, .. })
                if standard_product_unavailable(status, &code) =>
            {
                None
            }
            other => Some(other?),
        };
        if let Some(detail) = detail {
            return field_account_id(&detail, "user_id", "Gate account/detail");
        }
        let unified = self.get("/unified/accounts", "").await;
        if let Ok(value) = &unified
            && let Ok(id) = field_account_id(value, "user_id", "Gate unified account")
        {
            return Ok(id);
        }
        let futures = self.get("/futures/usdt/accounts", "").await?;
        field_account_id(&futures, "user", "Gate Futures account")
    }

    async fn probe_with(
        &self,
        path: &str,
        query: &str,
        unopened: fn(u16, &str) -> bool,
    ) -> Result<Option<Value>, AccountDataError> {
        match self.get(path, query).await {
            Ok(value) => Ok(Some(value)),
            Err(AccountDataError::Rejected { status, code, .. }) if unopened(status, &code) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    async fn get(&self, path: &str, query: &str) -> Result<Value, AccountDataError> {
        let response = signed_request(
            &self.client,
            &self.credentials,
            reqwest::Method::GET,
            path,
            query,
            "",
            &[("X-Gate-Size-Decimal", "1")],
        )
        .await
        .map_err(GatePrivateRestError::into_account)?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| AccountDataError::Transport(format!("invalid JSON: {error}")))?;
        if !(200..300).contains(&status) {
            return Err(AccountDataError::Rejected {
                status,
                code: value
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("gate_error")
                    .into(),
                message: value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown Gate account rejection")
                    .into(),
            });
        }
        Ok(value)
    }
}

fn parse_classic_spot_equity(
    balances: &Value,
    tickers: &Value,
) -> Result<Decimal, AccountDataError> {
    let balances = balances
        .as_array()
        .ok_or_else(|| AccountDataError::Transport("Gate Spot accounts are not an array".into()))?;
    let prices = tickers
        .as_array()
        .ok_or_else(|| AccountDataError::Transport("Gate Spot tickers are not an array".into()))?
        .iter()
        .filter_map(|row| {
            Some((
                row.get("currency_pair")?.as_str()?.to_owned(),
                decimal_field(row, "last", "Gate Spot ticker").ok()?,
            ))
        })
        .collect::<HashMap<_, _>>();
    let mut equity = Decimal::ZERO;
    for row in balances {
        let asset = row.get("currency").and_then(Value::as_str).ok_or_else(|| {
            AccountDataError::Transport("Gate Spot account omitted currency".into())
        })?;
        let amount = decimal_field(row, "available", "Gate Spot account")?
            + decimal_field(row, "locked", "Gate Spot account")?;
        if amount.is_zero() {
            continue;
        }
        if asset == "USDT" {
            equity += amount;
        } else if let Some(price) = prices.get(&format!("{asset}_USDT")) {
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
        .and_then(|value| match value {
            Value::String(value) => value.parse().ok(),
            Value::Number(value) => value.to_string().parse().ok(),
            _ => None,
        })
        .ok_or_else(|| AccountDataError::Transport(format!("{label} omitted {field}")))
}

fn field_account_id(
    value: &Value,
    field: &'static str,
    label: &str,
) -> Result<String, AccountDataError> {
    value
        .get(field)
        .and_then(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_u64().map(|value| value.to_string()))
        })
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AccountDataError::Transport(format!("{label} omitted {field}")))
}

fn standard_product_unavailable(status: u16, code: &str) -> bool {
    status == 403 && code == "FORBIDDEN"
}

fn cross_ex_product_unavailable(status: u16, code: &str) -> bool {
    standard_product_unavailable(status, code) || code == "REQUEST_FORBIDDEN"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numeric_and_string_gate_account_ids() {
        assert_eq!(
            field_account_id(&serde_json::json!({"user_id": 42}), "user_id", "detail").unwrap(),
            "42"
        );
        assert_eq!(
            field_account_id(&serde_json::json!({"user_id": "43"}), "user_id", "detail").unwrap(),
            "43"
        );
        assert_eq!(
            field_account_id(&serde_json::json!({"user": 44}), "user", "futures").unwrap(),
            "44"
        );
    }

    #[test]
    fn only_arbitern_documented_unopened_product_errors_are_soft() {
        assert!(futures_account_inactive(&AccountDataError::Rejected {
            status: 400,
            code: "USER_NOT_FOUND".into(),
            message: "please transfer funds first to create futures account".into(),
        }));
        assert!(!standard_product_unavailable(400, "USER_NOT_FOUND"));
        assert!(standard_product_unavailable(403, "FORBIDDEN"));
        assert!(!standard_product_unavailable(400, "FORBIDDEN"));
        assert!(cross_ex_product_unavailable(400, "REQUEST_FORBIDDEN"));
        assert!(!cross_ex_product_unavailable(401, "INVALID_KEY"));
    }

    #[test]
    fn values_arbitern_classic_spot_wallet_in_usdt() {
        let equity = parse_classic_spot_equity(
            &serde_json::json!([
                {"currency":"USDT","available":"2","locked":"1"},
                {"currency":"BTC","available":"0.5","locked":"0"}
            ]),
            &serde_json::json!([
                {"currency_pair":"BTC_USDT","last":"100"}
            ]),
        )
        .unwrap();
        assert_eq!(equity, Decimal::from(53));
    }
}
