//! 实现 Hyperliquid 账户只读 Info 客户端，把余额、仓位和风险响应归一化为账户快照，并保留
//! 清算账户 `szi` 的原生 `OneWay` 方向。
//! 输入是已解析的账户身份与快照请求，输出统一账户领域模型；私有 WS 消费和交易签名不在本模块处理。

use crate::account::futures::protocol::{account_metrics, observation_time, position_metrics};
use crate::shared::credentials::HyperliquidCredentials;
use arb_domain::{
    AccountBalance, AccountPosition, AccountSnapshot, AccountSnapshotRequest, BalanceKey,
    MarketType, PositionKey, PositionSide, Venue,
};
use arb_ports::AccountDataError;
use futures_util::{StreamExt, TryStreamExt, stream};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};

#[derive(Clone)]
pub(crate) struct HyperliquidPrivateAccountClient {
    client: reqwest::Client,
    base_url: &'static str,
    user: String,
}

impl HyperliquidPrivateAccountClient {
    pub(crate) fn websocket_url(&self) -> &'static str {
        if self.base_url.contains("testnet") {
            "wss://api.hyperliquid-testnet.xyz/ws"
        } else {
            "wss://api.hyperliquid.xyz/ws"
        }
    }

    pub(crate) fn user(&self) -> &str {
        &self.user
    }

    /// Builds a read-only Hyperliquid Info Adapter for the account owner/vault address.
    ///
    /// The query address is deliberately independent from the API-wallet signing key: an API
    /// wallet normally trades for its main account, and deriving the signer address would read
    /// the wrong account state.
    ///
    /// # Errors
    ///
    /// Returns an authentication error for an invalid private key or HTTP client setup failure.
    pub fn new(
        credentials: &HyperliquidCredentials,
        user_address: impl Into<String>,
    ) -> Result<Self, AccountDataError> {
        let user_address = user_address.into();
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| AccountDataError::Authentication(error.to_string()))?,
            base_url: if credentials.is_mainnet() {
                "https://api.hyperliquid.xyz"
            } else {
                "https://api.hyperliquid-testnet.xyz"
            },
            user: normalize_user_address(&user_address)?,
        })
    }

    async fn info(&self, payload: Value) -> Result<Value, AccountDataError> {
        let response = self
            .client
            .post(format!("{}/info", self.base_url))
            .json(&payload)
            .send()
            .await
            .map_err(|error| AccountDataError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| AccountDataError::Transport(format!("invalid JSON: {error}")))?;
        if !(200..300).contains(&status) || value.is_string() {
            return Err(AccountDataError::Rejected {
                status,
                code: "hyperliquid_info_error".into(),
                message: value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned),
            });
        }
        Ok(value)
    }

    pub(crate) async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        let dex_value = self.info(json!({"type": "perpDexs"})).await?;
        let dex_rows = dex_value.as_array().ok_or_else(|| {
            AccountDataError::Transport("Hyperliquid perpDexs is not an array".into())
        })?;
        let mut dexes = vec![None::<String>];
        for row in dex_rows {
            if row.is_null() {
                continue;
            }
            let name = text(row, "name")?;
            if !name.is_empty() && !dexes.iter().any(|dex| dex.as_deref() == Some(name)) {
                dexes.push(Some(name.to_owned()));
            }
        }
        let mut instruments = HashSet::new();
        for dex in dexes {
            let payload = match dex.as_deref() {
                Some(dex) => json!({"type": "clearinghouseState", "user": self.user, "dex": dex}),
                None => json!({"type": "clearinghouseState", "user": self.user}),
            };
            let state = self.info(payload).await?;
            let rows = state
                .get("assetPositions")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    AccountDataError::Transport(
                        "Hyperliquid clearinghouseState has no assetPositions".into(),
                    )
                })?;
            for row in rows {
                let position = row.get("position").ok_or_else(|| {
                    AccountDataError::Transport(
                        "Hyperliquid asset position omitted position".into(),
                    )
                })?;
                let coin = text(position, "coin")?;
                let quantity = required_decimal(position, "szi")?;
                if quantity.is_zero() {
                    continue;
                }
                let instrument = match dex.as_deref() {
                    Some(dex) if !coin.contains(':') => format!("{dex}:{coin}"),
                    _ => coin.to_owned(),
                };
                instruments.insert(instrument);
            }
        }
        let mut instruments = instruments.into_iter().collect::<Vec<_>>();
        instruments.sort_unstable();
        Ok(instruments)
    }
}

#[allow(clippy::too_many_lines)]
impl HyperliquidPrivateAccountClient {
    pub(crate) async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
        product_market_type: MarketType,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request.account.venue != Venue::Hyperliquid {
            return Err(AccountDataError::InvalidRequest(
                "Hyperliquid account Adapter received another venue".into(),
            ));
        }
        let markets = account_snapshot_markets(request, product_market_type);
        let observed_at_ns = unix_nanos()?;
        let mut positions = Vec::new();
        let mut balances = Vec::new();
        // Read each account state once; legacy Formula risk and display facts share the response.
        let (spot, perp_states) = self.fetch_account_states(&markets, request).await?;
        let liquidation_probability = arbitern_account_liquidation_probability(
            &spot,
            &perp_states
                .iter()
                .map(|(_, state)| state.clone())
                .collect::<Vec<_>>(),
        );
        if markets.iter().any(|market| {
            matches!(
                market,
                MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
            )
        }) {
            let value = &perp_states
                .iter()
                .find(|(dex, _)| dex.is_empty())
                .ok_or_else(|| {
                    AccountDataError::Transport("Hyperliquid default clearinghouse missing".into())
                })?
                .1;
            for market_type in markets.iter().copied().filter(|market| {
                matches!(
                    market,
                    MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
                )
            }) {
                balances.push(AccountBalance {
                    key: BalanceKey {
                        account: request.account.clone(),
                        market_type,
                        asset: "USDC".into(),
                    },
                    total: value
                        .pointer("/marginSummary/accountValue")
                        .and_then(Value::as_str)
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(Decimal::ZERO),
                    available: value
                        .get("withdrawable")
                        .and_then(Value::as_str)
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(Decimal::ZERO),
                    source_version: None,
                    observed_at_ns,
                    source: "Info clearinghouseState".into(),
                });
                for instrument in request
                    .instruments
                    .iter()
                    .filter(|instrument| instrument.key.market_type == market_type)
                {
                    let dex = instrument
                        .key
                        .instrument
                        .split_once(':')
                        .map_or("", |(dex, _)| dex);
                    let state = &perp_states
                        .iter()
                        .find(|(name, _)| name == dex)
                        .ok_or_else(|| {
                            AccountDataError::Transport(
                                "Hyperliquid requested DEX clearinghouse missing".into(),
                            )
                        })?
                        .1;
                    let rows = state
                        .get("assetPositions")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            AccountDataError::Transport(
                                "Hyperliquid clearinghouseState has no assetPositions".into(),
                            )
                        })?;
                    let row = rows.iter().find_map(|row| {
                        let position = row.get("position")?;
                        (position.get("coin").and_then(Value::as_str)
                            == Some(&instrument.key.instrument))
                        .then_some(position)
                    });
                    let signed_quantity =
                        row.map_or(Ok(Decimal::ZERO), |row| required_decimal(row, "szi"))?;
                    let mut item = position(
                        request,
                        instrument,
                        signed_quantity.abs(),
                        row.and_then(|row| optional_decimal(row, "entryPx")),
                        row.and_then(|row| optional_decimal(row, "liquidationPx")),
                        row.and_then(|row| {
                            row.pointer("/leverage/value")
                                .and_then(Value::as_u64)
                                .map(Decimal::from)
                        }),
                        observed_at_ns,
                        "Info clearinghouseState",
                    );
                    if let Some(row) = row {
                        item.risk_metrics = position_metrics(
                            row,
                            &instrument.quote_asset,
                            observation_time(state, observed_at_ns),
                        );
                    }
                    positions.push(if signed_quantity.is_zero() {
                        item
                    } else {
                        item.with_net_quantity(signed_quantity)
                    });
                }
            }
        }
        if markets.contains(&MarketType::Spot) {
            let value = &spot;
            let rows = value
                .get("balances")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    AccountDataError::Transport("Hyperliquid spot state has no balances".into())
                })?;
            for row in rows {
                let total = optional_decimal(row, "total").unwrap_or(Decimal::ZERO);
                let hold = optional_decimal(row, "hold").unwrap_or(Decimal::ZERO);
                balances.push(AccountBalance {
                    key: BalanceKey {
                        account: request.account.clone(),
                        market_type: MarketType::Spot,
                        asset: text(row, "coin")?.into(),
                    },
                    total,
                    available: total - hold,
                    source_version: None,
                    observed_at_ns,
                    source: "Info spotClearinghouseState".into(),
                });
            }
            for instrument in request
                .instruments
                .iter()
                .filter(|instrument| instrument.key.market_type == MarketType::Spot)
            {
                let quantity = balances
                    .iter()
                    .find(|balance| {
                        balance.key.market_type == MarketType::Spot
                            && balance
                                .key
                                .asset
                                .eq_ignore_ascii_case(&instrument.base_asset)
                    })
                    .map_or(Decimal::ZERO, |balance| balance.total);
                positions.push(position(
                    request,
                    instrument,
                    quantity,
                    None,
                    None,
                    None,
                    observed_at_ns,
                    "Info spotClearinghouseState",
                ));
            }
        }
        let mut risks = arb_domain::account_risks(
            &request.account,
            markets.iter().copied(),
            liquidation_probability,
            observed_at_ns,
            "Hyperliquid arbitern clearinghouse risk",
        );
        for risk in &mut risks {
            if risk.market_type != MarketType::Spot {
                risk.risk_metrics = account_metrics(&spot, &perp_states, observed_at_ns);
            }
        }
        Ok(AccountSnapshot {
            account: request.account.clone(),
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            covered_balance_markets: markets.into_iter().collect(),
            positions,
            balances,
            risks,
            observed_at_ns,
            source: "Hyperliquid Info account snapshot".into(),
        })
    }

    async fn fetch_account_states(
        &self,
        markets: &HashSet<MarketType>,
        request: &AccountSnapshotRequest,
    ) -> Result<(Value, Vec<(String, Value)>), AccountDataError> {
        let spot = self
            .info(json!({
                "type": "spotClearinghouseState",
                "user": self.user
            }))
            .await?;
        let derivatives = markets.iter().any(|market| {
            matches!(
                market,
                MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
            )
        });
        let unified = spot.get("tokenToAvailableAfterMaintenance").is_some();
        if unified && !derivatives {
            return Ok((spot, Vec::new()));
        }
        let mut dexes = std::collections::BTreeSet::from([String::new()]);
        // Preserve the existing worst-pool Formula input for classic accounts, without duplicate
        // default-DEX fetches. Unified accounts need only the requested position namespaces.
        if derivatives && !unified {
            let value = self.info(json!({"type": "perpDexs"})).await?;
            dexes.extend(value.as_array().into_iter().flatten().filter_map(|row| {
                row.get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            }));
        }
        dexes.extend(
            request
                .instruments
                .iter()
                .filter(|item| item.key.market_type != MarketType::Spot)
                .filter_map(|item| {
                    item.key
                        .instrument
                        .split_once(':')
                        .map(|(dex, _)| dex.to_owned())
                }),
        );
        let states = stream::iter(dexes.into_iter().map(|dex| async move {
            let state = self
                .info(json!({"type": "clearinghouseState", "user": self.user, "dex": dex}))
                .await?;
            Ok::<_, AccountDataError>((dex, state))
        }))
        .buffer_unordered(8)
        .try_collect()
        .await?;
        Ok((spot, states))
    }
}

fn account_snapshot_markets(
    request: &AccountSnapshotRequest,
    product_market_type: MarketType,
) -> HashSet<MarketType> {
    let mut markets = request
        .instruments
        .iter()
        .map(|instrument| instrument.key.market_type)
        .collect::<HashSet<_>>();
    // 钱包型产品允许没有受管 instrument；Adapter 自己的产品身份仍必须进入覆盖声明，
    // 否则成功的空余额响应会被 AccountMirror 正确拒绝为空覆盖快照。
    markets.insert(product_market_type);
    markets
}

pub(crate) fn arbitern_account_liquidation_probability(
    spot: &Value,
    perp_states: &[Value],
) -> Option<Decimal> {
    if let Some(available_rows) = spot
        .get("tokenToAvailableAfterMaintenance")
        .and_then(Value::as_array)
    {
        let totals = spot
            .get("balances")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let token = row.get("token").and_then(Value::as_u64)?;
                let total = decimal_field(row, "total")?;
                Some((token, total))
            })
            .collect::<std::collections::HashMap<_, _>>();
        return available_rows
            .iter()
            .filter_map(|row| {
                let row = row.as_array()?;
                let token = row.first()?.as_u64()?;
                let available = decimal_value(row.get(1)?)?;
                let total = totals.get(&token).copied()?;
                if total <= Decimal::ZERO {
                    return None;
                }
                Decimal::ONE
                    .checked_sub(available.checked_div(total)?)
                    .map(|value| value.clamp(Decimal::ZERO, Decimal::ONE))
            })
            .max();
    }
    perp_states
        .iter()
        .filter_map(|state| {
            let maintenance = decimal_field(state, "crossMaintenanceMarginUsed")?;
            if maintenance.is_zero() {
                return None;
            }
            let account_value = state
                .pointer("/crossMarginSummary/accountValue")
                .and_then(decimal_value)?;
            let native_ratio = account_value.checked_div(maintenance)?;
            arb_domain::reciprocal_probability(Decimal::ONE, Some(native_ratio))
        })
        .max()
}

#[allow(clippy::too_many_arguments)]
fn position(
    request: &AccountSnapshotRequest,
    instrument: &arb_domain::AccountInstrument,
    quantity: Decimal,
    entry_price: Option<Decimal>,
    liquidation_price: Option<Decimal>,
    leverage: Option<Decimal>,
    observed_at_ns: i64,
    source: &str,
) -> AccountPosition {
    AccountPosition {
        key: PositionKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            side: PositionSide::OneWay,
        },
        risk_metrics: Vec::new(),
        net_side: None,
        quantity,
        entry_price,
        liquidation_price,
        leverage,
        source_version: None,
        observed_at_ns,
        source: source.into(),
    }
}

fn normalize_user_address(value: &str) -> Result<String, AccountDataError> {
    let payload = value.strip_prefix("0x").unwrap_or(value);
    if payload.len() != 40 || !payload.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AccountDataError::InvalidRequest(
            "Hyperliquid user address must be 20-byte hex prefixed with 0x".into(),
        ));
    }
    Ok(format!("0x{}", payload.to_ascii_lowercase()))
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| AccountDataError::Transport(format!("missing Hyperliquid field {field}")))
}

fn optional_decimal(value: &Value, field: &str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
        .filter(|value| *value != Decimal::ZERO)
}

fn required_decimal(value: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    text(value, field)?.parse().map_err(|_| {
        AccountDataError::Transport(format!("invalid Hyperliquid decimal field {field}"))
    })
}

fn decimal_field(value: &Value, field: &str) -> Option<Decimal> {
    value.get(field).and_then(decimal_value)
}

fn decimal_value(value: &Value) -> Option<Decimal> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_number().map(ToString::to_string))?
        .parse()
        .ok()
}

fn unix_nanos() -> Result<i64, AccountDataError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AccountDataError::Transport("system clock before Unix epoch".into()))?
        .as_nanos();
    i64::try_from(nanos)
        .map_err(|_| AccountDataError::Transport("system clock is out of range".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_spot_request_still_declares_the_spot_wallet_product() {
        let request = AccountSnapshotRequest {
            account: arb_domain::AccountScope {
                venue: Venue::Hyperliquid,
                account_id: "0x0000000000000000000000000000000000000001".into(),
            },
            instruments: Vec::new(),
        };
        assert_eq!(
            account_snapshot_markets(&request, MarketType::Spot),
            HashSet::from([MarketType::Spot])
        );
    }

    #[test]
    fn position_size_requires_szi_but_preserves_signed_and_zero_values() {
        assert!(required_decimal(&json!({}), "szi").is_err());
        assert!(required_decimal(&json!({"szi": "invalid"}), "szi").is_err());
        assert_eq!(
            required_decimal(&json!({"szi": "-2"}), "szi").unwrap(),
            Decimal::from(-2)
        );
        assert_eq!(
            required_decimal(&json!({"szi": "0"}), "szi").unwrap(),
            Decimal::ZERO
        );
    }

    #[test]
    fn normalizes_explicit_main_account_address() {
        assert_eq!(
            normalize_user_address("0x7E5F4552091A69125D5DFCB7B8C2659029395BDF").unwrap(),
            "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf"
        );
    }

    #[test]
    fn rejects_signing_key_as_query_address() {
        assert!(
            normalize_user_address(
                "0000000000000000000000000000000000000000000000000000000000000001"
            )
            .is_err()
        );
    }

    #[test]
    fn arbitern_legacy_risk_uses_maximum_cross_maintenance_ratio() {
        let risk = arbitern_account_liquidation_probability(
            &json!({"balances": []}),
            &[
                json!({"crossMarginSummary":{"accountValue":"100"},"crossMaintenanceMarginUsed":"25"}),
                json!({"crossMarginSummary":{"accountValue":"100"},"crossMaintenanceMarginUsed":"40"}),
            ],
        );
        assert_eq!(risk, Some(Decimal::new(4, 1)));
    }

    #[test]
    fn arbitern_portfolio_risk_uses_token_available_after_maintenance() {
        let risk = arbitern_account_liquidation_probability(
            &json!({
                "balances":[{"token":7,"total":"100"}],
                "tokenToAvailableAfterMaintenance":[[7,"30"]]
            }),
            &[],
        );
        assert_eq!(risk, Some(Decimal::new(7, 1)));
    }
}
