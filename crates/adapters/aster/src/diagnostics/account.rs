//! Aster 账户创建前的身份与产品能力诊断。
//!
//! 本模块使用凭据访问 arbitern 保存前使用的 Futures balance 端点，输出派生账户 ID；它不把
//! canTrade/canWithdraw 当作产品门禁，也不启动持续账户流或执行订单。

use crate::shared::{AsterCredentials, FUTURES_BASE, SPOT_BASE, client, signed_request};
use arb_ports::AccountDataError;
use reqwest::Method;
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;

/// Aster 保存前诊断结果；端点成功即与 arbitern 一样发现 Futures 与 Spot。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AsterConnectionDiagnostics {
    pub exchange_account_id: String,
}

#[derive(Clone)]
pub struct AsterConnectionDiagnosticsAdapter {
    client: reqwest::Client,
    credentials: AsterCredentials,
}

impl AsterConnectionDiagnosticsAdapter {
    /// 创建 `arbitern` Aster 账户发现适配器。
    ///
    /// # Errors
    ///
    /// 当底层 HTTP client 无法初始化时返回账户数据错误。
    pub fn new(credentials: AsterCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: client()?,
            credentials,
        })
    }

    /// 读取 arbitern create 使用的 Futures balance 端点。
    ///
    /// # Errors
    ///
    /// 签名、网络、交易所拒绝或响应解析失败时返回对应账户数据错误。
    pub async fn diagnose(&self) -> Result<AsterConnectionDiagnostics, AccountDataError> {
        signed_request(
            &self.client,
            &self.credentials,
            Method::GET,
            FUTURES_BASE,
            "/fapi/v3/balance",
            &[],
        )
        .await?;
        Ok(AsterConnectionDiagnostics {
            exchange_account_id: self.credentials.address().to_owned(),
        })
    }

    /// Reads `arbitern`'s Aster Futures wallet equity.
    ///
    /// # Errors
    ///
    /// Preserves Aster rejection codes and rejects an account payload without
    /// `totalMarginBalance`.
    pub async fn futures_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let value = signed_request(
            &self.client,
            &self.credentials,
            Method::GET,
            FUTURES_BASE,
            "/fapi/v3/accountWithJoinMargin",
            &[],
        )
        .await?;
        decimal_field(&value, "totalMarginBalance", "Aster Futures account")
    }

    /// Values `arbitern`'s Aster Spot wallet in USDT using the all-symbol ticker-price snapshot.
    ///
    /// # Errors
    ///
    /// Preserves signed balance errors and rejects malformed balance/ticker payloads.
    pub async fn spot_wallet_equity(&self) -> Result<Decimal, AccountDataError> {
        let balances = signed_request(
            &self.client,
            &self.credentials,
            Method::GET,
            SPOT_BASE,
            "/api/v3/account",
            &[],
        );
        let prices = async {
            let response = self
                .client
                .get(format!("{SPOT_BASE}/api/v3/ticker/price"))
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
                    code: "aster_ticker_error".into(),
                    message: "Aster ticker-price request failed".into(),
                });
            }
            Ok(value)
        };
        let (balances, prices) = tokio::try_join!(balances, prices)?;
        parse_spot_wallet_equity(&balances, &prices)
    }
}

fn parse_spot_wallet_equity(
    account: &Value,
    ticker_prices: &Value,
) -> Result<Decimal, AccountDataError> {
    let balances = account
        .get("balances")
        .and_then(Value::as_array)
        .ok_or_else(|| AccountDataError::Transport("Aster Spot account omitted balances".into()))?;
    let prices = ticker_prices
        .as_array()
        .ok_or_else(|| AccountDataError::Transport("Aster ticker prices are not an array".into()))?
        .iter()
        .filter_map(|row| {
            Some((
                row.get("symbol")?.as_str()?.to_owned(),
                decimal_field(row, "price", "Aster ticker").ok()?,
            ))
        })
        .collect::<HashMap<_, _>>();
    let mut equity = Decimal::ZERO;
    for row in balances {
        let asset = row
            .get("asset")
            .and_then(Value::as_str)
            .ok_or_else(|| AccountDataError::Transport("Aster balance omitted asset".into()))?;
        let amount = decimal_field(row, "free", "Aster balance")?
            + decimal_field(row, "locked", "Aster balance")?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_arbitern_spot_wallet_in_usdt() {
        let equity = parse_spot_wallet_equity(
            &serde_json::json!({"balances": [
                {"asset":"USDT","free":"2","locked":"1"},
                {"asset":"BTC","free":"0.5","locked":"0"},
                {"asset":"IGNORED","free":"7","locked":"0"}
            ]}),
            &serde_json::json!([
                {"symbol":"BTCUSDT","price":"100"}
            ]),
        )
        .unwrap();
        assert_eq!(equity, Decimal::from(53));
    }
}
