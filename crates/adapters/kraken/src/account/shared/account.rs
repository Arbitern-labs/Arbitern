//! 提供 Kraken 账户发现与快照共用的签名 REST 客户端。
//! 输入独立的 Spot/Futures 凭据和账户请求，输出连接诊断或统一余额与仓位。
//! Futures `openPositions` 的 `side`/`size` 转为 `OneWay` 净方向；私有 WebSocket 事件流和订单执行由同级模块实现。
use crate::shared::{assets::normalize_asset, credentials::KrakenCredentials};
use arb_domain::{
    AccountBalance, AccountPosition, AccountSnapshot, AccountSnapshotRequest, BalanceKey,
    MarketType, PositionKey, PositionSide, RiskMetric, RiskMetricKind, Venue,
};
use arb_ports::AccountDataError;
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};
use std::{collections::HashSet, time::Duration};

type HmacSha512 = Hmac<Sha512>;

#[derive(Clone)]
pub(crate) struct KrakenPrivateAccountClient {
    client: reqwest::Client,
    credentials: KrakenCredentials,
}

impl KrakenPrivateAccountClient {
    pub(crate) fn credentials(&self) -> &KrakenCredentials {
        &self.credentials
    }

    pub(crate) async fn websocket_token(&self) -> Result<String, AccountDataError> {
        let path = "/0/private/GetWebSocketsToken";
        let value = self.spot_private(path).await?;
        value
            .pointer("/result/token")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| AccountDataError::Transport("Kraken websocket token is missing".into()))
    }

    /// Builds a Kraken Spot/Futures account snapshot Adapter.
    ///
    /// # Errors
    ///
    /// Returns an authentication/configuration error when the HTTP client cannot be built.
    pub fn new(credentials: KrakenCredentials) -> Result<Self, AccountDataError> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| AccountDataError::Authentication(error.to_string()))?,
            credentials,
        })
    }

    pub(crate) async fn spot_balance(&self) -> Result<Value, AccountDataError> {
        self.spot_private("/0/private/Balance").await
    }

    async fn spot_private(&self, path: &str) -> Result<Value, AccountDataError> {
        let nonce = unix_micros()?;
        let body = format!("nonce={nonce}");
        let secret = STANDARD
            .decode(self.credentials.spot_api_secret_base64())
            .map_err(|_| AccountDataError::Authentication("invalid Kraken spot secret".into()))?;
        let mut sha = Sha256::new();
        sha.update(nonce.to_string().as_bytes());
        sha.update(body.as_bytes());
        let mut mac = HmacSha512::new_from_slice(&secret)
            .map_err(|_| AccountDataError::Authentication("invalid Kraken spot secret".into()))?;
        mac.update(path.as_bytes());
        mac.update(&sha.finalize());
        let signature = STANDARD.encode(mac.finalize().into_bytes());
        let response = self
            .client
            .post(format!("https://api.kraken.com{path}"))
            .header("API-Key", self.credentials.spot_api_key())
            .header("API-Sign", signature)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|error| AccountDataError::Transport(error.to_string()))?;
        normalize_spot(response).await
    }

    pub(crate) async fn futures_get(
        &self,
        endpoint_path: &str,
        request_path: &str,
        query: &str,
    ) -> Result<Value, AccountDataError> {
        let nonce = unix_micros()?;
        let secret = STANDARD
            .decode(self.credentials.futures_api_secret_base64())
            .map_err(|_| {
                AccountDataError::Authentication("invalid Kraken futures secret".into())
            })?;
        let signature = futures_signature(&secret, endpoint_path, nonce, query)?;
        let request_path = if query.is_empty() {
            request_path.to_owned()
        } else {
            format!("{request_path}?{query}")
        };
        let response = self
            .client
            .get(format!("https://futures.kraken.com{request_path}"))
            .header("APIKey", self.credentials.futures_api_key())
            .header("Authent", signature)
            .header("Nonce", nonce.to_string())
            .send()
            .await
            .map_err(|error| AccountDataError::Transport(error.to_string()))?;
        normalize_futures(response).await
    }

    pub(crate) async fn position_instruments(&self) -> Result<Vec<String>, AccountDataError> {
        let value = self
            .futures_get(
                "/api/v3/openpositions",
                "/derivatives/api/v3/openpositions",
                "",
            )
            .await?;
        let rows = value
            .get("openPositions")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AccountDataError::Transport("Kraken openpositions has no rows".into())
            })?;
        let mut instruments = HashSet::new();
        for row in rows {
            let instrument = row
                .get("symbol")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    AccountDataError::Transport(
                        "Kraken openpositions omitted a non-empty symbol".into(),
                    )
                })?;
            let quantity = required_decimal(row, "size")?;
            if !quantity.is_zero() {
                instruments.insert(instrument.to_owned());
            }
        }
        let mut instruments = instruments.into_iter().collect::<Vec<_>>();
        instruments.sort_unstable();
        Ok(instruments)
    }
}

#[allow(clippy::too_many_lines)]
impl KrakenPrivateAccountClient {
    pub(crate) async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
        product_market_type: MarketType,
    ) -> Result<AccountSnapshot, AccountDataError> {
        if request.account.venue != Venue::Kraken {
            return Err(AccountDataError::InvalidRequest(
                "Kraken account Adapter received another venue".into(),
            ));
        }
        let markets = snapshot_markets(request, product_market_type);
        let observed_at_ns = unix_nanos()?;
        let mut positions = Vec::new();
        let mut balances = Vec::new();
        let mut futures_liquidation_probability = None;
        let mut account_metric: Option<RiskMetric> = None;
        let mut available_margin = None;
        if markets.contains(&MarketType::Spot) {
            let value = self.spot_balance().await?;
            let rows = value
                .get("result")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    AccountDataError::Transport("Kraken Balance has no result".into())
                })?;
            for (asset, amount) in rows {
                let total = amount
                    .as_str()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(Decimal::ZERO);
                balances.push(AccountBalance {
                    key: BalanceKey {
                        account: request.account.clone(),
                        market_type: MarketType::Spot,
                        asset: normalize_asset(asset),
                    },
                    total,
                    available: total,
                    source_version: None,
                    observed_at_ns,
                    source: "REST /0/private/Balance".into(),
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
                            && normalize_asset(&balance.key.asset)
                                == normalize_asset(&instrument.base_asset)
                    })
                    .map_or(Decimal::ZERO, |balance| balance.total);
                positions.push(position(
                    request,
                    instrument,
                    quantity,
                    observed_at_ns,
                    "REST /0/private/Balance",
                ));
            }
        }
        if markets
            .iter()
            .any(|market| matches!(market, MarketType::Swap | MarketType::Futures))
        {
            let open_positions = self
                .futures_get(
                    "/api/v3/openpositions",
                    "/derivatives/api/v3/openpositions",
                    "",
                )
                .await?;
            let account = self
                .futures_get("/api/v3/accounts", "/derivatives/api/v3/accounts", "")
                .await?;
            let rows = open_positions
                .get("openPositions")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    AccountDataError::Transport("Kraken openpositions has no rows".into())
                })?;
            available_margin = Some(arb_domain::RiskMetric::available_margin(
                account
                    .pointer("/accounts/flex/availableMargin")
                    .and_then(value_decimal),
                "USD",
                observed_at_ns,
                "Kraken /api/v3/accounts flex.availableMargin",
            ));
            let maintenance_margin = account
                .pointer("/accounts/flex/maintenanceMargin")
                .and_then(value_decimal);
            let margin_equity = account
                .pointer("/accounts/flex/marginEquity")
                .and_then(value_decimal);
            let native_ratio = match (margin_equity, maintenance_margin) {
                (Some(equity), Some(maintenance)) if !maintenance.is_zero() => {
                    equity.checked_div(maintenance)
                }
                _ => None,
            };
            account_metric = account_equity_to_maintenance_metric(
                &account,
                native_ratio,
                observed_at_ns,
                "Kraken REST /api/v3/accounts marginEquity / maintenanceMargin",
            );
            futures_liquidation_probability =
                arb_domain::reciprocal_probability(Decimal::ONE, native_ratio);
            for market_type in markets
                .iter()
                .copied()
                .filter(|market| matches!(market, MarketType::Swap | MarketType::Futures))
            {
                let equity = account
                    .pointer("/accounts/flex/marginEquity")
                    .and_then(value_decimal)
                    .unwrap_or(Decimal::ZERO);
                balances.push(AccountBalance {
                    key: BalanceKey {
                        account: request.account.clone(),
                        market_type,
                        asset: "USD".into(),
                    },
                    total: equity,
                    available: equity
                        - account
                            .pointer("/accounts/flex/maintenanceMargin")
                            .and_then(value_decimal)
                            .unwrap_or(Decimal::ZERO),
                    source_version: None,
                    observed_at_ns,
                    source: "REST /api/v3/accounts".into(),
                });
                for instrument in request
                    .instruments
                    .iter()
                    .filter(|instrument| instrument.key.market_type == market_type)
                {
                    let row = rows.iter().find(|row| {
                        row.get("symbol").and_then(Value::as_str)
                            == Some(&instrument.key.instrument)
                    });
                    let raw_size =
                        row.map_or(Ok(Decimal::ZERO), |row| required_decimal(row, "size"))?;
                    let signed_quantity =
                        row.and_then(|row| signed_open_position_size(row, raw_size));
                    let normalized = position(
                        request,
                        instrument,
                        signed_quantity.unwrap_or(raw_size).abs(),
                        observed_at_ns,
                        "REST /api/v3/openpositions",
                    );
                    positions.push(if let Some(signed_quantity) = signed_quantity {
                        normalized.with_net_quantity(signed_quantity)
                    } else {
                        normalized
                    });
                }
            }
        }
        let mut risks: Vec<arb_domain::AccountRisk> = markets
            .iter()
            .copied()
            .flat_map(|market_type| {
                arb_domain::account_risks(
                    &request.account,
                    [market_type],
                    if matches!(market_type, MarketType::Swap | MarketType::Futures) {
                        futures_liquidation_probability
                    } else {
                        None
                    },
                    observed_at_ns,
                    "Kraken arbitern account risk",
                )
            })
            .collect();
        if let Some(account_metric) = account_metric {
            for risk in &mut risks {
                if matches!(risk.market_type, MarketType::Swap | MarketType::Futures) {
                    risk.risk_metrics = vec![account_metric.clone()];
                }
            }
        }
        if let Some(margin) = available_margin {
            for risk in &mut risks {
                if matches!(risk.market_type, MarketType::Swap | MarketType::Futures) {
                    risk.risk_metrics.push(margin.clone());
                }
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
            source: "Kraken signed REST account snapshot".into(),
        })
    }
}

fn snapshot_markets(
    request: &AccountSnapshotRequest,
    product_market_type: MarketType,
) -> HashSet<MarketType> {
    let mut markets: HashSet<_> = request
        .instruments
        .iter()
        .map(|instrument| instrument.key.market_type)
        .collect();
    if markets.is_empty() && product_market_type == MarketType::Spot {
        markets.insert(MarketType::Spot);
    }
    markets
}

async fn normalize_spot(response: reqwest::Response) -> Result<Value, AccountDataError> {
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| AccountDataError::Transport(format!("invalid JSON: {error}")))?;
    if let Some(error) = crate::shared::response::spot_response_error(status, &value) {
        return Err(error.into());
    }
    Ok(value)
}

async fn normalize_futures(response: reqwest::Response) -> Result<Value, AccountDataError> {
    let status = response.status().as_u16();
    let value: Value = response
        .json()
        .await
        .map_err(|error| AccountDataError::Transport(format!("invalid JSON: {error}")))?;
    if !(200..300).contains(&status) || value.get("result").and_then(Value::as_str) == Some("error")
    {
        return Err(AccountDataError::Rejected {
            status,
            code: "kraken_futures".into(),
            message: value
                .get("error")
                .map_or_else(|| value.to_string(), Value::to_string),
        });
    }
    Ok(value)
}

fn futures_signature(
    secret: &[u8],
    endpoint_path: &str,
    nonce: u64,
    query: &str,
) -> Result<String, AccountDataError> {
    let digest = Sha256::digest(format!("{query}{nonce}{endpoint_path}").as_bytes());
    let mut mac = HmacSha512::new_from_slice(secret)
        .map_err(|_| AccountDataError::Authentication("invalid Kraken futures secret".into()))?;
    mac.update(&digest);
    Ok(STANDARD.encode(mac.finalize().into_bytes()))
}

fn position(
    request: &AccountSnapshotRequest,
    instrument: &arb_domain::AccountInstrument,
    quantity: Decimal,
    observed_at_ns: i64,
    source: &str,
) -> AccountPosition {
    AccountPosition {
        risk_metrics: Vec::new(),
        net_side: None,
        key: PositionKey {
            account: request.account.clone(),
            market_type: instrument.key.market_type,
            instrument: instrument.key.instrument.clone(),
            side: PositionSide::OneWay,
        },
        quantity,
        entry_price: None,
        liquidation_price: None,
        leverage: None,
        source_version: None,
        observed_at_ns,
        source: source.into(),
    }
}

fn signed_open_position_size(row: &Value, size: Decimal) -> Option<Decimal> {
    match row.get("side").and_then(Value::as_str) {
        Some("short") => Some(-size.abs()),
        Some("long") => Some(size.abs()),
        _ => None,
    }
}

fn value_decimal(value: &Value) -> Option<Decimal> {
    value
        .as_str()
        .and_then(|value| value.parse().ok())
        .or_else(|| value.as_f64().and_then(Decimal::from_f64_retain))
}

fn account_equity_to_maintenance_metric(
    account: &Value,
    value: Option<Decimal>,
    observed_at_ns: i64,
    source: &str,
) -> Option<RiskMetric> {
    let has_native_fields = account.pointer("/accounts/flex/marginEquity").is_some()
        || account
            .pointer("/accounts/flex/maintenanceMargin")
            .is_some();
    has_native_fields.then(|| {
        RiskMetric::new(
            RiskMetricKind::AccountEquityToMaintenance,
            value,
            observed_at_ns,
            source,
        )
    })
}

fn required_decimal(value: &Value, field: &str) -> Result<Decimal, AccountDataError> {
    value_decimal(
        value
            .get(field)
            .ok_or_else(|| AccountDataError::Transport(format!("missing Kraken field {field}")))?,
    )
    .ok_or_else(|| AccountDataError::Transport(format!("invalid Kraken decimal field {field}")))
}

fn unix_micros() -> Result<u64, AccountDataError> {
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AccountDataError::Authentication("system clock before Unix epoch".into()))?
        .as_micros();
    u64::try_from(micros)
        .map_err(|_| AccountDataError::Authentication("system clock is out of range".into()))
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
    use super::{
        account_equity_to_maintenance_metric, futures_signature, required_decimal,
        signed_open_position_size, snapshot_markets, value_decimal,
    };
    use crate::shared::assets::normalize_asset;
    use arb_domain::{AccountScope, AccountSnapshotRequest, MarketType, RiskMetricKind, Venue};
    use rust_decimal::Decimal;
    use serde_json::json;

    #[test]
    fn futures_history_signature_includes_query_before_nonce_and_endpoint() {
        assert_eq!(
            futures_signature(b"secret", "/api/v3/sendorder", 1, "orderType=ioc").unwrap(),
            "kcYm0WmO5mk6kVRI7+D6I0jkOd6P0wm/fUUmCuwaLmg6IXeJBSSHD7WsoOgEzvhEe+d+ONNiPB75zDVcEm0DzQ=="
        );
    }

    #[test]
    fn account_ratio_preserves_equity_to_maintenance_fixture() {
        let metric = account_equity_to_maintenance_metric(
            &json!({
                "accounts": {
                    "flex": {"marginEquity":"12", "maintenanceMargin":"3"}
                }
            }),
            Some(Decimal::from(4)),
            123,
            "fixture",
        )
        .expect("account fields should produce a metric");
        assert_eq!(metric.kind, RiskMetricKind::AccountEquityToMaintenance);
        assert_eq!(metric.value, Some(Decimal::from(4)));
    }

    #[test]
    fn flex_available_margin_preserves_native_usd_value() {
        let account = json!({
            "accounts": {
                "flex": {"availableMargin": "34122.66"}
            }
        });
        let metric = arb_domain::RiskMetric::available_margin(
            account
                .pointer("/accounts/flex/availableMargin")
                .and_then(value_decimal),
            "USD",
            123,
            "fixture",
        );

        assert_eq!(metric.kind, RiskMetricKind::AvailableMargin);
        assert_eq!(metric.value, Some(Decimal::new(3_412_266, 2)));
        assert_eq!(metric.currency.as_deref(), Some("USD"));
    }

    #[test]
    fn normalizes_kraken_balance_aliases_to_catalog_assets() {
        assert_eq!(normalize_asset("XXBT"), "BTC");
        assert_eq!(normalize_asset("XBT"), "BTC");
        assert_eq!(normalize_asset("XXDG"), "DOGE");
        assert_eq!(normalize_asset("XDG"), "DOGE");
        assert_eq!(normalize_asset("ZUSD"), "USD");
        assert_eq!(normalize_asset("ZEUR"), "EUR");
        assert_eq!(normalize_asset("BTC"), "BTC");
    }

    #[test]
    fn normalizes_spot_balance_fixture_keys_to_catalog_assets() {
        let fixture = serde_json::json!({
            "XXBT": "0.25",
            "ZUSD": "100",
            "ZEUR": "50"
        });
        let mut assets = fixture
            .as_object()
            .unwrap()
            .keys()
            .map(|asset| normalize_asset(asset))
            .collect::<Vec<_>>();
        assets.sort_unstable();
        assert_eq!(assets, ["BTC", "EUR", "USD"]);
    }

    #[test]
    fn empty_spot_snapshot_declares_spot_balance_coverage() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Kraken,
                account_id: "fixture".into(),
            },
            instruments: Vec::new(),
        };
        assert_eq!(
            snapshot_markets(&request, MarketType::Spot),
            std::collections::HashSet::from([MarketType::Spot])
        );
    }

    #[test]
    fn futures_snapshot_coverage_remains_instrument_scoped_when_empty() {
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Kraken,
                account_id: "fixture".into(),
            },
            instruments: Vec::new(),
        };
        assert!(snapshot_markets(&request, MarketType::Futures).is_empty());
    }

    #[test]
    fn maps_open_position_side_to_signed_one_way_quantity() {
        assert_eq!(
            signed_open_position_size(&json!({"side":"short"}), Decimal::from(2)),
            Some(Decimal::from(-2))
        );
        assert_eq!(
            signed_open_position_size(&json!({"side":"long"}), Decimal::from(-2)),
            Some(Decimal::from(2))
        );
        assert_eq!(
            signed_open_position_size(&json!({"side":"unknown"}), Decimal::from(-2)),
            None
        );
    }

    #[test]
    fn position_size_requires_a_decimal_but_preserves_signed_and_zero_values() {
        assert!(required_decimal(&json!({}), "size").is_err());
        assert!(required_decimal(&json!({"size": "invalid"}), "size").is_err());
        assert_eq!(
            required_decimal(&json!({"size": "-2"}), "size").unwrap(),
            Decimal::from(-2)
        );
        assert_eq!(
            required_decimal(&json!({"size": "0"}), "size").unwrap(),
            Decimal::ZERO
        );
    }
}
