//! 封装 Hyperliquid 执行产品共用的 L1/EIP-712 签名、Exchange HTTP 调用及订单状态归一化。
//! 输入是产品包装层校验后的订单操作，输出统一确认或状态；产品专属资产索引、杠杆策略由产品模块决定。

use crate::market_data::shared::public_market::fetch_mid;
use crate::shared::credentials::HyperliquidCredentials;
use arb_domain::data_anomaly::DataParseError;
use arb_domain::{
    MarketType, OrderAcknowledgement, OrderLocator, OrderSide, OrderState, OrderStatus, OrderType,
    PositionSide, SubmitOrder, TimeInForce, Venue,
};
use arb_ports::OrderExecutionError;
use k256::ecdsa::SigningKey;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;
use sha3::{Digest, Keccak256};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::RwLock;

const MAINNET_URL: &str = "https://api.hyperliquid.xyz/exchange";
const TESTNET_URL: &str = "https://api.hyperliquid-testnet.xyz/exchange";
const MAINNET_INFO_URL: &str = "https://api.hyperliquid.xyz/info";
const TESTNET_INFO_URL: &str = "https://api.hyperliquid-testnet.xyz/info";

/// Metadata required to turn a symbol into Hyperliquid's numeric wire asset.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct HyperliquidAssetSpec {
    pub instrument: String,
    /// Perps use the universe index; spot uses `10_000 + spot universe index`.
    pub asset_index: u32,
    pub size_decimals: u8,
    pub max_price_decimals: u8,
}

#[derive(Clone)]
pub(crate) struct HyperliquidPrivateOrderClient {
    client: reqwest::Client,
    credentials: HyperliquidCredentials,
    assets: Arc<RwLock<HashMap<String, HyperliquidAssetSpec>>>,
}

impl HyperliquidPrivateOrderClient {
    /// Builds a Hyperliquid order client and validates signing metadata.
    ///
    /// # Errors
    ///
    /// Returns [`OrderExecutionError::Authentication`] when the private key, vault address, or
    /// HTTP client is invalid.
    pub fn new(
        credentials: HyperliquidCredentials,
        assets: impl IntoIterator<Item = HyperliquidAssetSpec>,
    ) -> Result<Self, OrderExecutionError> {
        validate_private_key(&credentials.private_key_hex)?;
        if let Some(address) = credentials.vault_address.as_deref() {
            address_bytes(address)?;
        }
        if let Some(address) = credentials.account_address.as_deref() {
            address_bytes(address)?;
        }
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| OrderExecutionError::Authentication(error.to_string()))?,
            credentials,
            assets: Arc::new(RwLock::new(
                assets
                    .into_iter()
                    .map(|spec| (spec.instrument.clone(), spec))
                    .collect(),
            )),
        })
    }

    pub(crate) async fn list_open_orders(
        &self,
        market_type: MarketType,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        if instruments.is_empty() {
            return Err(OrderExecutionError::InvalidOrder(
                "Hyperliquid full open-order query requires a complete instrument catalog".into(),
            ));
        }
        let user = self.credentials.account_address.as_deref().ok_or_else(|| {
            OrderExecutionError::Authentication(
                "Hyperliquid order recovery requires the actual account address, not an API agent wallet"
                    .into(),
            )
        })?;
        let mut dexes = vec![None::<String>];
        for instrument in instruments {
            if let Some((dex, _)) = instrument.split_once(':')
                && !dex.is_empty()
                && !dexes.iter().any(|item| item.as_deref() == Some(dex))
            {
                dexes.push(Some(dex.to_owned()));
            }
        }
        let info_url = if self.credentials.is_mainnet {
            MAINNET_INFO_URL
        } else {
            TESTNET_INFO_URL
        };
        let mut output = Vec::new();
        let mut seen = HashSet::new();
        for dex in dexes {
            output.extend(
                self.open_orders_for_dex(info_url, user, market_type, dex.as_deref(), &mut seen)
                    .await?,
            );
        }
        Ok(output)
    }

    async fn open_orders_for_dex(
        &self,
        info_url: &str,
        user: &str,
        market_type: MarketType,
        dex: Option<&str>,
        seen: &mut HashSet<(String, String)>,
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        let payload = match dex {
            Some(dex) => serde_json::json!({"type": "openOrders", "user": user, "dex": dex}),
            None => serde_json::json!({"type": "openOrders", "user": user}),
        };
        let response = self
            .client
            .post(info_url)
            .json(&payload)
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
        if !(200..300).contains(&status) || value.is_string() {
            return Err(OrderExecutionError::rejected(
                status,
                "hyperliquid_info",
                value.to_string(),
            ));
        }
        let rows = value.as_array().ok_or_else(|| {
            OrderExecutionError::Protocol("Hyperliquid openOrders response is not an array".into())
        })?;
        rows.iter()
            .map(|row| {
                let coin = row
                    .get("coin")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        OrderExecutionError::Protocol("Hyperliquid open order omitted coin".into())
                    })?;
                let order_id = row
                    .get("oid")
                    .and_then(value_as_string)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        OrderExecutionError::Protocol("Hyperliquid open order omitted oid".into())
                    })?;
                let instrument = match dex {
                    Some(dex) if !coin.contains(':') => format!("{dex}:{coin}"),
                    _ => coin.to_owned(),
                };
                if !order_belongs_to_market(market_type, dex, coin)
                    || !seen.insert((instrument.clone(), order_id.clone()))
                {
                    return Ok(None);
                }
                let client_order_id = row
                    .get("cloid")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty());
                OrderLocator::existing(
                    Venue::Hyperliquid,
                    market_type,
                    instrument,
                    order_id,
                    client_order_id,
                )
                .map(Some)
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(
                        "Hyperliquid open order could not form a native locator".into(),
                    )
                })
            })
            .filter_map(Result::transpose)
            .collect()
    }
}

fn order_belongs_to_market(market_type: MarketType, dex: Option<&str>, coin: &str) -> bool {
    let spot_coin = coin.starts_with('@') || coin.starts_with('#') || coin.contains('/');
    match market_type {
        MarketType::Spot => dex.is_none() && spot_coin,
        MarketType::Swap | MarketType::UsdmFutures | MarketType::Futures => !spot_coin,
        _ => false,
    }
}

#[derive(Serialize)]
struct Action<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    orders: [OrderWire<'a>; 1],
    grouping: &'static str,
}

#[derive(Serialize)]
struct OrderWire<'a> {
    a: u32,
    b: bool,
    p: &'a str,
    s: &'a str,
    r: bool,
    t: LimitType,
    #[serde(skip_serializing_if = "Option::is_none")]
    c: Option<&'a str>,
}

#[derive(Serialize)]
struct LimitType {
    limit: LimitTif,
}

#[derive(Serialize)]
struct LimitTif {
    tif: &'static str,
}

#[derive(Serialize)]
struct Signature {
    r: String,
    s: String,
    v: u8,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExchangeRequest<'a, T> {
    action: &'a T,
    nonce: u64,
    signature: Signature,
    #[serde(skip_serializing_if = "Option::is_none")]
    vault_address: Option<&'a str>,
}

#[derive(Serialize)]
struct CancelByCloidAction<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    cancels: [CancelByCloidWire<'a>; 1],
}

#[derive(Serialize)]
struct CancelByCloidWire<'a> {
    asset: u32,
    cloid: &'a str,
}

#[derive(Serialize)]
struct CancelByOidAction {
    #[serde(rename = "type")]
    kind: &'static str,
    cancels: [CancelByOidWire; 1],
}

#[derive(Serialize)]
struct CancelByOidWire {
    a: u32,
    o: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateLeverageAction {
    #[serde(rename = "type")]
    kind: &'static str,
    asset: u32,
    is_cross: bool,
    leverage: u32,
}

impl HyperliquidPrivateOrderClient {
    pub(crate) async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        validate(&order)?;
        let asset = self
            .assets
            .read()
            .await
            .get(&order.instrument)
            .cloned()
            .ok_or_else(|| {
                OrderExecutionError::InvalidOrder(format!(
                    "missing Hyperliquid asset metadata for {}",
                    order.instrument
                ))
            })?;
        let market_reference = if order.order_type == OrderType::Market {
            let info_url = if self.credentials.is_mainnet {
                MAINNET_INFO_URL
            } else {
                TESTNET_INFO_URL
            };
            Some(
                fetch_mid(&self.client, info_url, &order.instrument)
                    .await
                    .map_err(|error| OrderExecutionError::Transport(error.to_string()))?,
            )
        } else {
            None
        };
        let (price, tif) = price_and_tif(&order, asset.max_price_decimals, market_reference)?;
        let size = checked_decimal(order.quantity, asset.size_decimals, false, "size")?;
        let cloid = cloid(order.client_order_id.as_str());
        let action = Action {
            kind: "order",
            orders: [OrderWire {
                a: asset.asset_index,
                b: order.side == OrderSide::Buy,
                p: &price,
                s: &size,
                r: order.reduce_only,
                t: LimitType {
                    limit: LimitTif { tif },
                },
                c: Some(&cloid),
            }],
            grouping: "na",
        };
        let nonce = unix_millis()?;
        let signature = sign_l1_action(
            &self.credentials.private_key_hex,
            &action,
            self.credentials.vault_address.as_deref(),
            nonce,
            self.credentials.is_mainnet,
        )?;
        let request = ExchangeRequest {
            action: &action,
            nonce,
            signature,
            vault_address: self.credentials.vault_address.as_deref(),
        };
        let url = if self.credentials.is_mainnet {
            MAINNET_URL
        } else {
            TESTNET_URL
        };
        let response = self
            .client
            .post(url)
            .json(&request)
            .send()
            .await
            .map_err(|error| OrderExecutionError::indeterminate(&order, error.to_string()))?;
        normalize(response, order).await
    }

    pub(crate) async fn replace_assets(
        &self,
        assets: impl IntoIterator<Item = HyperliquidAssetSpec>,
    ) {
        let mut target = self.assets.write().await;
        target.clear();
        target.extend(
            assets
                .into_iter()
                .map(|spec| (spec.instrument.clone(), spec)),
        );
    }

    pub(crate) async fn update_leverage(
        &self,
        asset: u32,
        is_cross: bool,
        leverage: u32,
    ) -> Result<(), OrderExecutionError> {
        let action = UpdateLeverageAction {
            kind: "updateLeverage",
            asset,
            is_cross,
            leverage,
        };
        let nonce = unix_millis()?;
        let signature = sign_l1_action(
            &self.credentials.private_key_hex,
            &action,
            self.credentials.vault_address.as_deref(),
            nonce,
            self.credentials.is_mainnet,
        )?;
        let request = ExchangeRequest {
            action: &action,
            nonce,
            signature,
            vault_address: self.credentials.vault_address.as_deref(),
        };
        let url = if self.credentials.is_mainnet {
            MAINNET_URL
        } else {
            TESTNET_URL
        };
        let response = self
            .client
            .post(url)
            .json(&request)
            .send()
            .await
            .map_err(|error| OrderExecutionError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let value: Value = response
            .json()
            .await
            .map_err(|error| OrderExecutionError::Protocol(error.to_string()))?;
        if !(200..300).contains(&status)
            || value.get("status").and_then(Value::as_str) != Some("ok")
        {
            return Err(OrderExecutionError::rejected(
                status,
                "hyperliquid_update_leverage",
                value
                    .get("response")
                    .and_then(Value::as_str)
                    .map_or_else(|| value.to_string(), str::to_owned),
            ));
        }
        Ok(())
    }
}

impl HyperliquidPrivateOrderClient {
    pub(crate) async fn query_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        let user = self.credentials.account_address.as_deref().ok_or_else(|| {
            OrderExecutionError::Authentication(
                "Hyperliquid order recovery requires the actual account address, not an API agent wallet"
                    .into(),
            )
        })?;
        let oid = locator.venue_order_id.as_deref().map_or_else(
            || Value::String(cloid(locator.client_order_id.as_str())),
            |venue_order_id| {
                venue_order_id.parse::<u64>().map_or_else(
                    |_| Value::String(venue_order_id.to_owned()),
                    |value| Value::Number(value.into()),
                )
            },
        );
        let info_url = if self.credentials.is_mainnet {
            MAINNET_INFO_URL
        } else {
            TESTNET_INFO_URL
        };
        let response = self
            .client
            .post(info_url)
            .json(&serde_json::json!({
                "type": "orderStatus",
                "user": user,
                "oid": oid,
            }))
            .send()
            .await
            .map_err(|error| {
                OrderExecutionError::indeterminate_locator(locator, error.to_string())
            })?;
        let status = response.status().as_u16();
        let value: Value = response.json().await.map_err(|error| {
            OrderExecutionError::indeterminate_locator(
                locator,
                format!("invalid Hyperliquid orderStatus JSON: {error}"),
            )
        })?;
        if !(200..300).contains(&status) {
            return Err(OrderExecutionError::rejected(
                status,
                "hyperliquid_info",
                value.to_string(),
            ));
        }
        order_status_found(&value)?;
        normalize_order_state(locator, &value)
    }

    pub(crate) async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        validate_locator(locator)?;
        if self.credentials.account_address.is_none() {
            return Err(OrderExecutionError::Authentication(
                "Hyperliquid order recovery requires the actual account address, not an API agent wallet"
                    .into(),
            ));
        }
        let asset = self
            .assets
            .read()
            .await
            .get(&locator.instrument)
            .cloned()
            .ok_or_else(|| {
                OrderExecutionError::InvalidOrder(format!(
                    "missing Hyperliquid asset metadata for {}",
                    locator.instrument
                ))
            })?;
        if let Some(venue_order_id) = locator.venue_order_id.as_deref() {
            let order_id = venue_order_id.parse::<u64>().map_err(|_| {
                OrderExecutionError::InvalidOrder(
                    "Hyperliquid native order id must be an unsigned integer".into(),
                )
            })?;
            let action = CancelByOidAction {
                kind: "cancel",
                cancels: [CancelByOidWire {
                    a: asset.asset_index,
                    o: order_id,
                }],
            };
            self.send_cancel_action(locator, &action).await
        } else {
            let cloid = cloid(locator.client_order_id.as_str());
            let action = CancelByCloidAction {
                kind: "cancelByCloid",
                cancels: [CancelByCloidWire {
                    asset: asset.asset_index,
                    cloid: &cloid,
                }],
            };
            self.send_cancel_action(locator, &action).await
        }
    }

    async fn send_cancel_action<T: Serialize + Sync>(
        &self,
        locator: &OrderLocator,
        action: &T,
    ) -> Result<OrderState, OrderExecutionError> {
        let nonce = unix_millis()?;
        let signature = sign_l1_action(
            &self.credentials.private_key_hex,
            action,
            self.credentials.vault_address.as_deref(),
            nonce,
            self.credentials.is_mainnet,
        )?;
        let request = ExchangeRequest {
            action,
            nonce,
            signature,
            vault_address: self.credentials.vault_address.as_deref(),
        };
        let url = if self.credentials.is_mainnet {
            MAINNET_URL
        } else {
            TESTNET_URL
        };
        let response = self
            .client
            .post(url)
            .json(&request)
            .send()
            .await
            .map_err(|error| {
                OrderExecutionError::indeterminate_locator(locator, error.to_string())
            })?;
        let status = response.status().as_u16();
        let value: Value = response.json().await.map_err(|error| {
            OrderExecutionError::indeterminate_locator(
                locator,
                format!("invalid Hyperliquid cancellation JSON: {error}"),
            )
        })?;
        if !(200..300).contains(&status)
            || value.get("status").and_then(Value::as_str) != Some("ok")
        {
            return Err(OrderExecutionError::rejected(
                status,
                "hyperliquid_cancel",
                value.to_string(),
            ));
        }
        self.query_order(locator).await
    }
}

async fn normalize(
    response: reqwest::Response,
    order: SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    let status = response.status().as_u16();
    let value: Value = response.json().await.map_err(|error| {
        OrderExecutionError::indeterminate(&order, format!("invalid JSON response: {error}"))
    })?;
    normalize_submission(status, &value, order)
}

fn normalize_submission(
    status: u16,
    value: &Value,
    order: SubmitOrder,
) -> Result<OrderAcknowledgement, OrderExecutionError> {
    match value.get("status").and_then(Value::as_str) {
        Some("ok") if (200..300).contains(&status) => {}
        Some("err") => {
            let message = value
                .get("response")
                .and_then(Value::as_str)
                .filter(|message| !message.is_empty())
                .ok_or_else(|| {
                    OrderExecutionError::indeterminate(&order, "missing rejection reason")
                })?;
            return Err(order_rejection(status, "hyperliquid", message));
        }
        _ => {
            return Err(OrderExecutionError::indeterminate(
                &order,
                "invalid response status",
            ));
        }
    }
    let first = value.pointer("/response/data/statuses/0").ok_or_else(|| {
        OrderExecutionError::indeterminate(&order, "success response has no order status")
    })?;
    if let Some(message) = first.get("error").and_then(Value::as_str) {
        return Err(order_rejection(status, "order", message));
    }
    let filled = first.get("filled");
    let resting = first.get("resting");
    let venue_order_id = filled
        .and_then(|row| row.get("oid"))
        .or_else(|| resting.and_then(|row| row.get("oid")))
        .and_then(value_as_string)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| OrderExecutionError::indeterminate(&order, "order status has no oid"))?;
    // A resting acknowledgement reports no immediate fill.
    let immediately_filled = filled.map_or(Ok(Decimal::ZERO), |row| {
        required_quantity(row, "totalSz")
            .map_err(|error| OrderExecutionError::indeterminate(&order, error.to_string()))
    })?;
    Ok(OrderAcknowledgement {
        venue: Venue::Hyperliquid,
        market_type: order.market_type,
        instrument: order.instrument,
        venue_order_id,
        client_order_id: order.client_order_id,
        immediately_filled,
    })
}

fn order_rejection(status: u16, code: &str, message: &str) -> OrderExecutionError {
    // https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/error-responses
    if (200..300).contains(&status) {
        let funds_code = match message {
            "Insufficient margin to place order." => Some("PerpMargin"),
            "Order has insufficient spot balance to trade" => Some("InsufficientSpotBalance"),
            _ => None,
        };
        if let Some(funds_code) = funds_code {
            return OrderExecutionError::insufficient_funds(funds_code, message);
        }
        // The venue may append the asset id to this documented text.
        if message.starts_with("Order could not immediately match against any resting orders") {
            return OrderExecutionError::NotFilled {
                code: "IocCancel".into(),
                message: message.into(),
            };
        }
    }
    OrderExecutionError::rejected(status, code, message)
}

fn normalize_order_state(
    locator: &OrderLocator,
    value: &Value,
) -> Result<OrderState, OrderExecutionError> {
    let wrapper = value
        .get("order")
        .ok_or_else(|| order_data_error(value, "order"))?;
    let row = wrapper
        .get("order")
        .ok_or_else(|| order_data_error(wrapper, "order"))?;
    let requested_quantity =
        required_quantity(row, "origSz").map_err(OrderExecutionError::DataParse)?;
    let remaining_quantity =
        required_quantity(row, "sz").map_err(OrderExecutionError::DataParse)?;
    if remaining_quantity > requested_quantity {
        return Err(OrderExecutionError::DataParse(DataParseError::implausible(
            "sz",
        )));
    }
    let filled_quantity = requested_quantity - remaining_quantity;
    let raw_status = wrapper
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| order_data_error(wrapper, "status"))?;
    let order_id = row
        .get("oid")
        .and_then(value_as_string)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| order_data_error(row, "oid"))?;
    let timestamp = wrapper
        .get("statusTimestamp")
        .and_then(Value::as_u64)
        .ok_or_else(|| order_data_error(wrapper, "statusTimestamp"))?;
    let status = match raw_status {
        "open" if filled_quantity.is_zero() => OrderStatus::Open,
        "open" => OrderStatus::PartiallyFilled,
        "filled" => OrderStatus::Filled,
        value
            if value.ends_with("Canceled") || value == "canceled" || value == "scheduledCancel" =>
        {
            OrderStatus::Cancelled
        }
        value if value.ends_with("Rejected") || value == "rejected" => OrderStatus::Rejected,
        "triggered" => OrderStatus::Filled,
        _ => {
            return Err(OrderExecutionError::DataParse(DataParseError::unparseable(
                "status",
            )));
        }
    };
    Ok(OrderState {
        locator: locator.clone(),
        venue_order_id: Some(order_id),
        status,
        requested_quantity,
        filled_quantity,
        average_fill_price: None,
        source_version: Some(timestamp),
        observed_at_ns: unix_nanos(),
    })
}

fn order_data_error(value: &Value, field: &'static str) -> OrderExecutionError {
    OrderExecutionError::DataParse(if value.get(field).is_some() {
        DataParseError::unparseable(field)
    } else {
        DataParseError::missing(field)
    })
}

fn required_quantity(value: &Value, field: &'static str) -> Result<Decimal, DataParseError> {
    let raw = value.get(field).ok_or(DataParseError::missing(field))?;
    let quantity = raw
        .as_str()
        .and_then(|raw| raw.parse::<Decimal>().ok())
        .ok_or(DataParseError::unparseable(field))?;
    if quantity < Decimal::ZERO {
        return Err(DataParseError::implausible(field));
    }
    Ok(quantity)
}

fn validate_locator(locator: &OrderLocator) -> Result<(), OrderExecutionError> {
    if locator.venue != Venue::Hyperliquid || locator.instrument.trim().is_empty() {
        return Err(OrderExecutionError::InvalidOrder(
            "Hyperliquid order locator has another venue or an empty instrument".into(),
        ));
    }
    if !matches!(
        locator.market_type,
        MarketType::Spot | MarketType::Swap | MarketType::Futures
    ) {
        return Err(OrderExecutionError::UnsupportedMarket {
            venue: "hyperliquid",
            market_type: locator.market_type.as_str(),
            detail: "spot and perpetual/futures assets are implemented",
        });
    }
    Ok(())
}

fn validate(order: &SubmitOrder) -> Result<(), OrderExecutionError> {
    order
        .validate()
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    if order.venue != Venue::Hyperliquid {
        return Err(OrderExecutionError::InvalidOrder(
            "Hyperliquid adapter received an order for another venue".into(),
        ));
    }
    if order.quote_quantity.is_some() {
        return Err(OrderExecutionError::InvalidOrder(
            "Hyperliquid orders use base quantity and do not accept quote_quantity".into(),
        ));
    }
    if !matches!(
        order.market_type,
        MarketType::Spot | MarketType::Swap | MarketType::Futures
    ) {
        return Err(OrderExecutionError::UnsupportedMarket {
            venue: "hyperliquid",
            market_type: order.market_type.as_str(),
            detail: "spot and perpetual/futures assets are implemented",
        });
    }
    if order.position_side != PositionSide::OneWay {
        return Err(OrderExecutionError::InvalidOrder(
            "Hyperliquid does not expose hedge-mode position sides".into(),
        ));
    }
    if order.market_type == MarketType::Spot && order.reduce_only {
        return Err(OrderExecutionError::InvalidOrder(
            "Hyperliquid spot does not accept reduce-only semantics".into(),
        ));
    }
    Ok(())
}

fn market_price(reference: Decimal, is_buy: bool) -> Result<Decimal, OrderExecutionError> {
    let factor = if is_buy {
        Decimal::new(11, 0)
    } else {
        Decimal::new(9, 0)
    };
    reference
        .checked_mul(factor)
        .and_then(|value| value.checked_div(Decimal::from(10)))
        .ok_or_else(|| {
            OrderExecutionError::InvalidOrder("Hyperliquid market price overflow".into())
        })
}

fn price_and_tif(
    order: &SubmitOrder,
    max_price_decimals: u8,
    market_reference: Option<Decimal>,
) -> Result<(String, &'static str), OrderExecutionError> {
    let is_buy = order.side == OrderSide::Buy;
    let reference_price = match order.order_type {
        OrderType::Limit => order.limit_price,
        OrderType::Market => market_price(
            market_reference.ok_or_else(|| {
                OrderExecutionError::InvalidOrder(
                    "Hyperliquid market order is missing a fresh mid price".into(),
                )
            })?,
            is_buy,
        )?,
    };
    let price = arbitern_price(reference_price, is_buy, max_price_decimals)?;
    let tif = match order.order_type {
        OrderType::Market => "Ioc",
        OrderType::Limit => match order.time_in_force {
            TimeInForce::Gtc => "Gtc",
            TimeInForce::Ioc => "Ioc",
            TimeInForce::PostOnly => "Alo",
            TimeInForce::Fok => {
                return Err(OrderExecutionError::InvalidOrder(
                    "Hyperliquid does not expose FOK".into(),
                ));
            }
        },
    };
    Ok((price, tif))
}

fn checked_decimal(
    value: Decimal,
    max_decimals: u8,
    enforce_significant_digits: bool,
    field: &str,
) -> Result<String, OrderExecutionError> {
    let normalized = value.normalize();
    if normalized.scale() > u32::from(max_decimals) {
        return Err(OrderExecutionError::InvalidOrder(format!(
            "Hyperliquid {field} {normalized} exceeds {max_decimals} decimal places"
        )));
    }
    let text = normalized.to_string();
    if enforce_significant_digits && text.contains('.') && significant_digits(&text) > 5 {
        return Err(OrderExecutionError::InvalidOrder(format!(
            "Hyperliquid price {text} exceeds five significant figures"
        )));
    }
    Ok(text)
}

fn arbitern_price(
    value: Decimal,
    is_buy: bool,
    max_decimals: u8,
) -> Result<String, OrderExecutionError> {
    if value <= Decimal::ZERO {
        return Err(OrderExecutionError::InvalidOrder(format!(
            "Hyperliquid price {} must be positive",
            value.normalize()
        )));
    }
    let magnitude = decimal_magnitude(value)?;
    let grid_exponent = i32::max(-i32::from(max_decimals), magnitude - 4);
    let grid = decimal_power10(grid_exponent)?;
    let units = value.checked_div(grid).ok_or_else(|| {
        OrderExecutionError::InvalidOrder("invalid Hyperliquid price grid".into())
    })?;
    let snapped = (if is_buy { units.ceil() } else { units.floor() })
        .checked_mul(grid)
        .ok_or_else(|| OrderExecutionError::InvalidOrder("Hyperliquid price overflow".into()))?;
    if snapped <= Decimal::ZERO {
        return Err(OrderExecutionError::InvalidOrder(
            "Hyperliquid price became non-positive after grid snapping".into(),
        ));
    }
    Ok(snapped.normalize().to_string())
}

fn decimal_magnitude(value: Decimal) -> Result<i32, OrderExecutionError> {
    let text = value.normalize().to_string();
    let (integer, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let integer = integer.trim_start_matches('-').trim_start_matches('0');
    if !integer.is_empty() {
        return i32::try_from(integer.len() - 1)
            .map_err(|_| OrderExecutionError::InvalidOrder("price magnitude overflow".into()));
    }
    let leading_zeroes = fraction.bytes().take_while(|byte| *byte == b'0').count();
    let leading_zeroes = i32::try_from(leading_zeroes)
        .map_err(|_| OrderExecutionError::InvalidOrder("price magnitude overflow".into()))?;
    Ok(-leading_zeroes - 1)
}

fn decimal_power10(exponent: i32) -> Result<Decimal, OrderExecutionError> {
    if exponent < 0 {
        let scale = u32::try_from(-exponent)
            .map_err(|_| OrderExecutionError::InvalidOrder("price grid overflow".into()))?;
        if scale > Decimal::MAX_SCALE {
            return Err(OrderExecutionError::InvalidOrder(
                "Hyperliquid price grid exceeds decimal precision".into(),
            ));
        }
        Ok(Decimal::new(1, scale))
    } else {
        let exponent = u32::try_from(exponent)
            .map_err(|_| OrderExecutionError::InvalidOrder("price grid overflow".into()))?;
        10_i64
            .checked_pow(exponent)
            .map(Decimal::from)
            .ok_or_else(|| OrderExecutionError::InvalidOrder("price grid overflow".into()))
    }
}

fn significant_digits(value: &str) -> usize {
    value
        .bytes()
        .filter(u8::is_ascii_digit)
        .skip_while(|digit| *digit == b'0')
        .collect::<Vec<_>>()
        .len()
}

fn cloid(client_order_id: &str) -> String {
    let digest = Keccak256::digest(client_order_id.as_bytes());
    format!("0x{}", hex::encode(&digest[..16]))
}

fn sign_l1_action<T: Serialize>(
    private_key_hex: &str,
    action: &T,
    vault_address: Option<&str>,
    nonce: u64,
    is_mainnet: bool,
) -> Result<Signature, OrderExecutionError> {
    let connection_id = action_hash(action, vault_address, nonce)?;
    let digest = eip712_agent_digest(connection_id, is_mainnet);
    let key_bytes = private_key_bytes(private_key_hex)?;
    let signing_key = SigningKey::from_bytes((&key_bytes).into())
        .map_err(|_| OrderExecutionError::Authentication("invalid secp256k1 key".into()))?;
    let (signature, recovery_id) = signing_key
        .sign_prehash_recoverable(&digest)
        .map_err(|_| OrderExecutionError::Authentication("EIP-712 signing failed".into()))?;
    let bytes = signature.to_bytes();
    Ok(Signature {
        r: hex_quantity(&bytes[..32]),
        s: hex_quantity(&bytes[32..]),
        v: recovery_id.to_byte() + 27,
    })
}

fn hex_quantity(bytes: &[u8]) -> String {
    let encoded = hex::encode(bytes);
    let trimmed = encoded.trim_start_matches('0');
    format!("0x{}", if trimmed.is_empty() { "0" } else { trimmed })
}

fn action_hash<T: Serialize>(
    action: &T,
    vault_address: Option<&str>,
    nonce: u64,
) -> Result<[u8; 32], OrderExecutionError> {
    let mut bytes = rmp_serde::to_vec_named(action)
        .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
    bytes.extend_from_slice(&nonce.to_be_bytes());
    match vault_address {
        None => bytes.push(0),
        Some(address) => {
            bytes.push(1);
            bytes.extend_from_slice(&address_bytes(address)?);
        }
    }
    Ok(Keccak256::digest(bytes).into())
}

fn eip712_agent_digest(connection_id: [u8; 32], is_mainnet: bool) -> [u8; 32] {
    let domain_type = keccak(
        b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
    );
    let name = keccak(b"Exchange");
    let version = keccak(b"1");
    let mut chain_id = [0_u8; 32];
    chain_id[24..].copy_from_slice(&1337_u64.to_be_bytes());
    let zero_address = [0_u8; 32];
    let domain_separator =
        keccak_concat(&[&domain_type, &name, &version, &chain_id, &zero_address]);

    let agent_type = keccak(b"Agent(string source,bytes32 connectionId)");
    let source = keccak(if is_mainnet { b"a" } else { b"b" });
    let agent_hash = keccak_concat(&[&agent_type, &source, &connection_id]);
    keccak_concat(&[b"\x19\x01", &domain_separator, &agent_hash])
}

fn keccak(bytes: &[u8]) -> [u8; 32] {
    Keccak256::digest(bytes).into()
}

fn keccak_concat(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

fn private_key_bytes(value: &str) -> Result<[u8; 32], OrderExecutionError> {
    let value = value.strip_prefix("0x").unwrap_or(value);
    let bytes = hex::decode(value)
        .map_err(|_| OrderExecutionError::Authentication("private key is not hex".into()))?;
    bytes.try_into().map_err(|_| {
        OrderExecutionError::Authentication("private key must contain 32 bytes".into())
    })
}

fn validate_private_key(value: &str) -> Result<(), OrderExecutionError> {
    let bytes = private_key_bytes(value)?;
    SigningKey::from_bytes((&bytes).into())
        .map(|_| ())
        .map_err(|_| OrderExecutionError::Authentication("invalid secp256k1 key".into()))
}

fn address_bytes(value: &str) -> Result<[u8; 20], OrderExecutionError> {
    let value = value.strip_prefix("0x").unwrap_or(value);
    let bytes = hex::decode(value)
        .map_err(|_| OrderExecutionError::Authentication("vault address is not hex".into()))?;
    bytes.try_into().map_err(|_| {
        OrderExecutionError::Authentication("vault address must contain 20 bytes".into())
    })
}

fn unix_millis() -> Result<u64, OrderExecutionError> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| OrderExecutionError::Authentication("system clock before Unix epoch".into()))?
        .as_millis();
    u64::try_from(millis)
        .map_err(|_| OrderExecutionError::Authentication("system clock is out of range".into()))
}

fn unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(i64::MAX)
}

fn value_as_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| value.as_u64().map(|value| value.to_string()))
}

/// The documented `orderStatus` answer when the user holds no order with this oid/cloid is
/// `{"status":"unknownOid"}`; malformed shapes are recovery data anomalies.
fn order_status_found(value: &Value) -> Result<(), OrderExecutionError> {
    match value.get("status").and_then(Value::as_str) {
        Some("order") => Ok(()),
        Some("unknownOid") => Err(OrderExecutionError::order_not_found(
            "unknownOid",
            "Hyperliquid orderStatus returned unknownOid",
        )),
        _ => Err(order_data_error(value, "status")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_filled_acknowledgement_preserves_original_locator() {
        let order = SubmitOrder {
            venue: Venue::Hyperliquid,
            market_type: MarketType::Spot,
            order_type: arb_domain::OrderType::Market,
            quote_quantity: None,
            instrument: "TEST".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::ONE,
            time_in_force: TimeInForce::Ioc,
            reduce_only: false,
            client_order_id: arb_domain::ClientOrderId::new("original").unwrap(),
        };
        for filled in [
            serde_json::json!({"oid": 1}),
            serde_json::json!({"oid": 1, "totalSz": "bad"}),
        ] {
            let value = serde_json::json!({"status":"ok","response":{"data":{"statuses":[{"filled":filled}]}}});
            assert!(matches!(
                normalize_submission(200, &value, order.clone()),
                Err(OrderExecutionError::Indeterminate { client_order_id, .. }) if client_order_id == "original"
            ));
        }
    }

    #[test]
    fn recovery_does_not_infer_fill_from_missing_remaining_size() {
        let locator = OrderLocator {
            venue: Venue::Hyperliquid,
            market_type: MarketType::Futures,
            instrument: "BTC".into(),
            venue_order_id: Some("1".into()),
            client_order_id: arb_domain::ClientOrderId::new("original").unwrap(),
        };
        let value = serde_json::json!({"order":{"order":{"oid":1,"origSz":"2"},"status":"filled","statusTimestamp":10}});
        assert!(matches!(
            normalize_order_state(&locator, &value),
            Err(OrderExecutionError::DataParse(error)) if error == DataParseError::missing("sz")
        ));
    }

    use arb_domain::{ClientOrderId, OrderSide, PositionSide};

    #[derive(Serialize)]
    struct DummyAction {
        #[serde(rename = "type")]
        kind: &'static str,
        num: u64,
    }

    #[test]
    fn official_l1_signing_vector_matches() {
        let signature = sign_l1_action(
            "0123456789012345678901234567890123456789012345678901234567890123",
            &DummyAction {
                kind: "dummy",
                num: 100_000_000_000,
            },
            None,
            0,
            true,
        )
        .unwrap();
        assert_eq!(
            signature.r,
            "0x53749d5b30552aeb2fca34b530185976545bb22d0b3ce6f62e31be961a59298"
        );
        assert_eq!(
            signature.s,
            "0x755c40ba9bf05223521753995abb2f73ab3229be8ec921f350cb447e384d8ed8"
        );
        assert_eq!(signature.v, 27);
    }

    #[test]
    fn cloid_is_stable_and_128_bits() {
        assert_eq!(cloid("arb-1").len(), 34);
        assert_eq!(cloid("arb-1"), cloid("arb-1"));
    }

    #[test]
    fn decimal_rules_reject_extra_precision_without_using_float() {
        assert_eq!(
            checked_decimal(Decimal::new(12_345, 3), 3, true, "price").unwrap(),
            "12.345"
        );
        assert!(checked_decimal(Decimal::new(123_456, 3), 3, true, "price").is_err());
        assert!(checked_decimal(Decimal::new(1, 4), 3, false, "size").is_err());
    }

    #[test]
    fn arbitern_price_snaps_to_five_significant_digits_and_side() {
        let price = Decimal::new(12_345_678, 3);
        assert_eq!(arbitern_price(price, true, 6).unwrap(), "12346");
        assert_eq!(arbitern_price(price, false, 6).unwrap(), "12345");
        assert_eq!(
            arbitern_price(Decimal::new(12_345_678, 8), true, 5).unwrap(),
            "0.12346"
        );
    }

    #[test]
    fn market_price_uses_the_directional_ten_percent_adverse_reference() {
        assert_eq!(
            market_price(Decimal::from(100), true).unwrap(),
            Decimal::from(110)
        );
        assert_eq!(
            market_price(Decimal::from(100), false).unwrap(),
            Decimal::from(90)
        );
        assert_eq!(
            arbitern_price(
                market_price(Decimal::new(12_345, 2), true).unwrap(),
                true,
                6
            )
            .unwrap(),
            "135.8"
        );
    }

    #[test]
    fn market_wire_is_ioc_with_the_rounded_adverse_price() {
        let order = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: None,
            venue: Venue::Hyperliquid,
            market_type: MarketType::Futures,
            instrument: "BTC".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(100),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("market-wire").unwrap(),
        };
        let (price, tif) = price_and_tif(&order, 6, Some(Decimal::from(100))).unwrap();
        let wire = serde_json::to_value(OrderWire {
            a: 0,
            b: true,
            p: &price,
            s: "1",
            r: false,
            t: LimitType {
                limit: LimitTif { tif },
            },
            c: Some("0xclient"),
        })
        .unwrap();
        assert_eq!(wire["p"], "110");
        assert_eq!(wire["t"]["limit"]["tif"], "Ioc");
    }

    #[test]
    fn market_wire_uses_each_submission_mid_instead_of_saved_bbo() {
        let order = SubmitOrder {
            order_type: OrderType::Market,
            quote_quantity: None,
            venue: Venue::Hyperliquid,
            market_type: MarketType::Futures,
            instrument: "BTC".into(),
            side: OrderSide::Buy,
            position_side: PositionSide::OneWay,
            quantity: Decimal::ONE,
            limit_price: Decimal::from(101),
            time_in_force: TimeInForce::Gtc,
            reduce_only: false,
            client_order_id: ClientOrderId::new("market-mid-refresh").unwrap(),
        };
        let first = price_and_tif(&order, 6, Some(Decimal::from(100))).unwrap();
        let second = price_and_tif(&order, 6, Some(Decimal::from(120))).unwrap();
        assert_eq!(first, ("110".into(), "Ioc"));
        assert_eq!(second, ("132".into(), "Ioc"));
    }

    #[test]
    fn normalizes_partially_filled_order_status() {
        let locator = OrderLocator {
            venue: Venue::Hyperliquid,
            market_type: MarketType::Swap,
            instrument: "ETH".into(),
            venue_order_id: Some("1".into()),
            client_order_id: ClientOrderId::new("arb-1").unwrap(),
        };
        let state = normalize_order_state(
            &locator,
            &serde_json::json!({
                "status": "order",
                "order": {
                    "order": {"oid": 1, "origSz": "2.5", "sz": "1.0"},
                    "status": "open",
                    "statusTimestamp": 10
                }
            }),
        )
        .unwrap();
        assert_eq!(state.status, OrderStatus::PartiallyFilled);
        assert_eq!(state.requested_quantity, Decimal::new(25, 1));
        assert_eq!(state.filled_quantity, Decimal::new(15, 1));
        assert_eq!(state.source_version, Some(10));
    }

    #[test]
    fn classifies_outcome_coins_as_spot_for_reset_scope_validation() {
        assert!(order_belongs_to_market(MarketType::Spot, None, "#10"));
        assert!(!order_belongs_to_market(MarketType::Futures, None, "#10"));
    }

    #[test]
    fn classifies_only_the_documented_balance_and_margin_order_errors() {
        assert!(matches!(
            order_rejection(200, "order", "Insufficient margin to place order."),
            OrderExecutionError::InsufficientFunds { code, message }
                if code == "PerpMargin" && message == "Insufficient margin to place order."
        ));
        assert!(matches!(
            order_rejection(200, "order", "Order has insufficient spot balance to trade"),
            OrderExecutionError::InsufficientFunds { code, .. }
                if code == "InsufficientSpotBalance"
        ));
        for suffix in ["", " asset=3"] {
            let message =
                format!("Order could not immediately match against any resting orders.{suffix}");
            let error = order_rejection(200, "order", &message);
            assert!(error.request_not_accepted());
            assert!(matches!(error, OrderExecutionError::NotFilled { .. }));
        }
        assert!(matches!(
            order_rejection(200, "order", "unknown rejection"),
            OrderExecutionError::Rejected { code, .. } if code == "order"
        ));
        assert!(matches!(
            order_rejection(500, "hyperliquid", "Insufficient margin to place order."),
            OrderExecutionError::Rejected { code, .. } if code == "hyperliquid"
        ));
    }

    #[test]
    fn unknown_oid_is_the_documented_not_found_answer() {
        assert!(order_status_found(&serde_json::json!({"status": "order"})).is_ok());
        assert!(matches!(
            order_status_found(&serde_json::json!({"status": "unknownOid"})),
            Err(OrderExecutionError::OrderNotFound { code, .. }) if code == "unknownOid"
        ));
        assert!(matches!(
            order_status_found(&serde_json::json!({"status": "other"})),
            Err(OrderExecutionError::DataParse(_))
        ));
    }
}
