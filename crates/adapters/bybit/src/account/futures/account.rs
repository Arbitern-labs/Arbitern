//! 在 Bybit 账户域实现线性 Futures 账户快照和可取消的私有事件流。
//! 将签名 REST 与 V5 流载荷转换为线性请求对应的统一余额、仓位、订单和成交，并保留
//! `OneWay` 仓位原生方向。
//! Futures 订单执行、公开行情轮询和 Spot/Cross Margin 账户行为不属于本模块。
use crate::account::shared::account_stream::signed_position_quantity;
use crate::account::{futures::protocol, shared::protocol as shared_protocol};
use crate::shared::{
    LINEAR_SETTLE_COINS,
    private::{BybitCredentials, BybitPrivateRest, BybitPrivateRestError},
};
use arb_domain::{
    AccountBalance, AccountPosition, AccountSnapshot, AccountSnapshotRequest, BalanceKey,
    MarketType, PositionKey, PositionSide, Venue,
};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct BybitFuturesAccountAdapter {
    rest: BybitPrivateRest,
}

impl BybitFuturesAccountAdapter {
    /// Builds a Bybit futures account snapshot Adapter.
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

    async fn get(&self, path: &str, query: &str) -> Result<Value, AccountDataError> {
        self.rest
            .signed_get(path, query)
            .await
            .and_then(|response| response.into_value(&[], "unknown Bybit account rejection"))
            .map_err(BybitPrivateRestError::into_account)
    }

    async fn fetch_position_rows(
        &self,
        settle_coin: &str,
    ) -> Result<(Vec<Value>, Option<u64>), AccountDataError> {
        let mut rows = Vec::new();
        let mut source_version = None;
        let mut cursor: Option<String> = None;
        loop {
            let query = position_list_query(settle_coin, cursor.as_deref());
            let page = self.get("/v5/position/list", &query).await?;
            source_version = source_version.max(page.get("time").and_then(Value::as_u64));
            rows.extend(position_page_rows(&page)?.iter().cloned());
            let next = page
                .pointer("/result/nextPageCursor")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            if next.is_none() {
                break;
            }
            if next == cursor {
                return Err(AccountDataError::Transport(
                    "Bybit position pagination cursor stalled".into(),
                ));
            }
            cursor = next;
        }
        Ok((rows, source_version))
    }

    async fn fetch_all_position_rows(&self) -> Result<Vec<Value>, AccountDataError> {
        let mut rows = Vec::new();
        for settle_coin in LINEAR_SETTLE_COINS {
            rows.extend(self.fetch_position_rows(settle_coin).await?.0);
        }
        Ok(rows)
    }
}

#[allow(clippy::too_many_lines)]
#[async_trait]
impl AccountSnapshotPort for BybitFuturesAccountAdapter {
    async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        let rows = self.fetch_all_position_rows().await?;
        let mut symbols = BTreeSet::new();
        for row in rows {
            let symbol = text(&row, "symbol")?;
            let size = required_decimal(&row, "size")?;
            if !size.is_zero() {
                symbols.insert(symbol.to_owned());
            }
        }
        Ok(symbols.into_iter().collect())
    }

    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        validate_request(request)?;
        let markets: HashSet<_> = request
            .instruments
            .iter()
            .map(|instrument| instrument.key.market_type)
            .collect();
        let observed_at_ns = unix_nanos()?;
        let wallet = self
            .get("/v5/account/wallet-balance", "accountType=UNIFIED")
            .await?;
        let coins = wallet
            .pointer("/result/list/0/coin")
            .and_then(Value::as_array)
            .ok_or_else(|| AccountDataError::Transport("Bybit wallet has no coin list".into()))?;
        let mut balances = Vec::new();
        for market_type in markets.iter().copied() {
            for row in coins {
                let total = decimal_or_zero(row, "walletBalance");
                let available = optional_decimal(row, "availableToWithdraw").unwrap_or(total);
                balances.push(AccountBalance {
                    key: BalanceKey {
                        account: request.account.clone(),
                        market_type,
                        asset: text(row, "coin")?.into(),
                    },
                    total,
                    available,
                    source_version: wallet.get("time").and_then(Value::as_u64),
                    observed_at_ns,
                    source: "REST /v5/account/wallet-balance".into(),
                });
            }
        }
        let ((mut rows, primary_version), (secondary_rows, secondary_version)) = tokio::try_join!(
            self.fetch_position_rows("USDT"),
            self.fetch_position_rows("USDC")
        )?;
        rows.extend(secondary_rows);
        let source_version = primary_version.max(secondary_version);
        let mut positions = Vec::new();
        for instrument in &request.instruments {
            let matching = rows
                .iter()
                .filter(|row| {
                    row.get("symbol").and_then(Value::as_str)
                        == Some(instrument.key.instrument.as_str())
                })
                .collect::<Vec<_>>();
            if matching.is_empty() {
                positions.push(position(
                    request,
                    instrument,
                    PositionSide::OneWay,
                    Decimal::ZERO,
                    None,
                    None,
                    None,
                    source_version,
                    observed_at_ns,
                    "REST /v5/position/list bulk",
                ));
                continue;
            }
            for row in matching {
                let side = match row.get("positionIdx").and_then(Value::as_u64) {
                    Some(1) => PositionSide::Long,
                    Some(2) => PositionSide::Short,
                    _ => PositionSide::OneWay,
                };
                let signed_quantity = signed_position_quantity(
                    required_decimal(row, "size")?,
                    side,
                    row.get("side").and_then(Value::as_str),
                );
                let risk_metrics = protocol::position_risk_metrics(
                    row,
                    instrument.settle_asset.as_deref(),
                    observed_at_ns,
                    "Bybit REST /v5/position/list",
                );
                let item = position(
                    request,
                    instrument,
                    side,
                    signed_quantity.abs(),
                    optional_decimal(row, "avgPrice"),
                    optional_decimal(row, "liqPrice"),
                    optional_decimal(row, "leverage"),
                    row.get("updatedTime")
                        .and_then(Value::as_str)
                        .and_then(|value| value.parse().ok())
                        .or(source_version),
                    observed_at_ns,
                    "REST /v5/position/list bulk",
                );
                let item = AccountPosition {
                    risk_metrics,
                    ..item
                };
                positions.push(if signed_quantity.is_zero() {
                    item
                } else {
                    item.with_net_quantity(signed_quantity)
                });
            }
        }
        let liquidation_probability = arb_domain::clamp_probability(
            wallet
                .pointer("/result/list/0")
                .and_then(|row| optional_decimal(row, "accountMMRate")),
        );
        let mut risks = arb_domain::account_risks(
            &request.account,
            markets.iter().copied(),
            liquidation_probability,
            observed_at_ns,
            "Bybit REST accountMMRate",
        );
        let wallet_metrics = shared_protocol::account_risk_metrics(
            wallet.pointer("/result/list/0"),
            observed_at_ns,
            "Bybit REST /v5/account/wallet-balance",
        );
        for risk in &mut risks {
            risk.risk_metrics.clone_from(&wallet_metrics);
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
            source: "Bybit signed REST account snapshot".into(),
        })
    }
}

#[async_trait]
impl AccountEventStreamPort for BybitFuturesAccountAdapter {
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        let market_type = request
            .instruments
            .first()
            .map_or(MarketType::UsdmFutures, |item| item.key.market_type);
        crate::account::shared::account_stream::run(
            self.rest.credentials(),
            market_type,
            request,
            sink,
            shutdown,
        )
        .await
    }
}

fn validate_request(request: &AccountSnapshotRequest) -> Result<(), AccountDataError> {
    if request.account.venue != Venue::Bybit {
        return Err(AccountDataError::InvalidRequest(
            "Bybit account Adapter received another venue".into(),
        ));
    }
    if request
        .instruments
        .iter()
        .any(|instrument| !is_linear_market(instrument.key.market_type))
    {
        return Err(AccountDataError::InvalidRequest(
            "Bybit futures account Adapter only accepts swap and linear-futures instruments".into(),
        ));
    }
    Ok(())
}

const fn is_linear_market(market_type: MarketType) -> bool {
    matches!(
        market_type,
        MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures
    )
}

fn position_page_rows(value: &Value) -> Result<&[Value], AccountDataError> {
    value
        .pointer("/result/list")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| AccountDataError::Transport("Bybit position has no list".into()))
}

fn position_list_query(settle_coin: &str, cursor: Option<&str>) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("category", "linear");
    serializer.append_pair("settleCoin", settle_coin);
    serializer.append_pair("limit", "200");
    if let Some(cursor) = cursor {
        serializer.append_pair("cursor", cursor);
    }
    serializer.finish()
}

#[allow(clippy::too_many_arguments)]
fn position(
    request: &AccountSnapshotRequest,
    instrument: &arb_domain::AccountInstrument,
    side: PositionSide,
    quantity: Decimal,
    entry_price: Option<Decimal>,
    liquidation_price: Option<Decimal>,
    leverage: Option<Decimal>,
    source_version: Option<u64>,
    observed_at_ns: i64,
    source: &str,
) -> AccountPosition {
    AccountPosition {
        key: PositionKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            side,
        },
        risk_metrics: Vec::new(),
        net_side: None,
        quantity,
        entry_price,
        liquidation_price,
        leverage,
        source_version,
        observed_at_ns,
        source: source.into(),
    }
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, AccountDataError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| AccountDataError::Transport(format!("missing Bybit field {field}")))
}

fn decimal_or_zero(value: &Value, field: &str) -> Decimal {
    optional_decimal(value, field).unwrap_or(Decimal::ZERO)
}

fn required_decimal(value: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    text(value, field)?
        .parse()
        .map_err(|_| AccountDataError::Transport(format!("invalid Bybit decimal field {field}")))
}

fn optional_decimal(value: &Value, field: &str) -> Option<Decimal> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse().ok())
        .filter(|value| *value != Decimal::ZERO)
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
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope};

    #[test]
    fn rejects_spot_account_requests_before_network_io() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Bybit,
                account_id: "test".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::Spot,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: None,
            }],
        };
        assert!(matches!(
            validate_request(&request),
            Err(AccountDataError::InvalidRequest(_))
        ));
    }

    #[test]
    fn reads_bulk_position_rows() {
        let value = serde_json::json!({
            "result": {"list": [{"symbol": "BTCUSDT"}]}
        });
        assert_eq!(position_page_rows(&value).unwrap().len(), 1);
        assert!(position_page_rows(&serde_json::json!({})).is_err());
    }

    #[test]
    fn all_linear_position_queries_are_settlement_scoped_and_cursor_paginated() {
        assert_eq!(
            position_list_query("USDT", None),
            "category=linear&settleCoin=USDT&limit=200"
        );
        assert_eq!(
            position_list_query("USDC", Some("next-page")),
            "category=linear&settleCoin=USDC&limit=200&cursor=next-page"
        );
    }

    #[test]
    fn position_size_requires_a_decimal_but_preserves_signed_and_zero_values() {
        assert!(required_decimal(&serde_json::json!({}), "size").is_err());
        assert!(required_decimal(&serde_json::json!({"size": "invalid"}), "size").is_err());
        assert_eq!(
            signed_position_quantity(
                required_decimal(&serde_json::json!({"size": "-2"}), "size").unwrap(),
                PositionSide::OneWay,
                Some("Sell"),
            ),
            Decimal::from(-2)
        );
        assert_eq!(
            required_decimal(&serde_json::json!({"size": "0"}), "size").unwrap(),
            Decimal::ZERO
        );
    }
}
