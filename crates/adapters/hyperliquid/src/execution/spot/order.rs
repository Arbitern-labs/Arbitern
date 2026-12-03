//! 实现 Hyperliquid Spot 的资产索引、精度准备以及订单执行、恢复与历史查询端口。
//! 输入是 Spot 订单与账户绑定查询，输出统一执行结果；通用签名传输委托 `shared`，永续杠杆规则不在此处理。

use crate::execution::shared::history::{
    FILL_CAP, fill as history_fill, saturated_rows, text as history_text, validate_history,
};
use crate::execution::shared::order::HyperliquidPrivateOrderClient;
use arb_domain::{
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, MarketType, OrderAcknowledgement,
    OrderLocator, OrderState, PrepareOrder, SubmitOrder, TradeFill,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::RwLock;

const SPOT_ASSET_BASE: u32 = 10_000;
const META_REFRESH_MILLIS: u64 = 300_000;

#[derive(Clone)]
pub struct HyperliquidSpotOrderAdapter {
    inner: HyperliquidPrivateOrderClient,
    client: reqwest::Client,
    credentials: crate::HyperliquidCredentials,
    meta_refreshed_at: Arc<RwLock<u64>>,
}

impl HyperliquidSpotOrderAdapter {
    /// Loads `arbitern`'s `spotMeta` asset index, lot and price precision mapping before registration.
    ///
    /// # Errors
    ///
    /// Preserves Hyperliquid transport, protocol and signing failures.
    pub async fn initialize(
        credentials: crate::HyperliquidCredentials,
    ) -> Result<Self, OrderExecutionError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| OrderExecutionError::Authentication(error.to_string()))?;
        let assets = fetch_spot_assets(&client, &credentials).await?;
        Ok(Self {
            inner: HyperliquidPrivateOrderClient::new(credentials.clone(), assets)?,
            client,
            credentials,
            meta_refreshed_at: Arc::new(RwLock::new(unix_millis()?)),
        })
    }

    async fn refresh_if_due(&self) {
        let Ok(now) = unix_millis() else {
            return;
        };
        if now.saturating_sub(*self.meta_refreshed_at.read().await) < META_REFRESH_MILLIS {
            return;
        }
        let Ok(assets) = fetch_spot_assets(&self.client, &self.credentials).await else {
            return;
        };
        self.inner.replace_assets(assets).await;
        *self.meta_refreshed_at.write().await = now;
    }
}

#[async_trait]
impl OrderExecutionPort for HyperliquidSpotOrderAdapter {
    async fn submit_order(
        &self,
        order: SubmitOrder,
    ) -> Result<OrderAcknowledgement, OrderExecutionError> {
        require_market(order.market_type)?;
        self.refresh_if_due().await;
        self.inner.submit_order(order).await
    }
}

#[async_trait]
impl OrderPreparationPort for HyperliquidSpotOrderAdapter {
    async fn prepare_order(&self, _preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        Ok(())
    }
}

#[async_trait]
impl OrderRecoveryPort for HyperliquidSpotOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.inner
            .list_open_orders(MarketType::Spot, instruments)
            .await
    }

    async fn query_order(&self, locator: &OrderLocator) -> Result<OrderState, OrderExecutionError> {
        require_market(locator.market_type)?;
        self.inner.query_order(locator).await
    }

    async fn cancel_order(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, OrderExecutionError> {
        require_market(locator.market_type)?;
        self.inner.cancel_order(locator).await
    }
}

#[async_trait]
impl ExecutionHistoryPort for HyperliquidSpotOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) =
            validate_history(request, |market| market == MarketType::Spot)?;
        let user = self.credentials.account_address().ok_or_else(|| {
            AccountDataError::Authentication(
                "Hyperliquid history requires the trading account address".into(),
            )
        })?;
        let mut items = Vec::new();
        for row in saturated_rows(
            &self.client,
            &self.credentials,
            user,
            "userFillsByTime",
            start_ms,
            end_ms,
            FILL_CAP,
        )
        .await?
        {
            if history_text(&row, "coin")? != instrument {
                continue;
            }
            let fill = history_fill(&row, request, &instrument, "hyperliquid_spot_history")?;
            if fill.timestamp_ns >= request.window.start_ns
                && fill.timestamp_ns < request.window.end_ns
            {
                items.push(fill);
            }
        }
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }

    async fn fetch_fundings(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<FundingPayment>, AccountDataError> {
        let _ = validate_history(request, |market| market == MarketType::Spot)?;
        Ok(ExecutionHistoryPage {
            items: Vec::new(),
            next_cursor: None,
        })
    }
}

fn require_market(market_type: MarketType) -> Result<(), OrderExecutionError> {
    if market_type == MarketType::Spot {
        Ok(())
    } else {
        Err(OrderExecutionError::UnsupportedMarket {
            venue: "hyperliquid",
            market_type: market_type.as_str(),
            detail: "Hyperliquid Spot adapter accepts only spot orders",
        })
    }
}

async fn fetch_spot_assets(
    client: &reqwest::Client,
    credentials: &crate::HyperliquidCredentials,
) -> Result<Vec<crate::HyperliquidAssetSpec>, OrderExecutionError> {
    let url = if credentials.is_mainnet() {
        "https://api.hyperliquid.xyz/info"
    } else {
        "https://api.hyperliquid-testnet.xyz/info"
    };
    let response = client
        .post(url)
        .json(&json!({"type":"spotMeta"}))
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
            "hyperliquid_spot_meta",
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned),
        ));
    }
    parse_spot_assets(&value)
}

fn parse_spot_assets(
    value: &Value,
) -> Result<Vec<crate::HyperliquidAssetSpec>, OrderExecutionError> {
    let tokens = value
        .get("tokens")
        .and_then(Value::as_array)
        .ok_or_else(|| OrderExecutionError::Protocol("spotMeta omitted tokens".into()))?;
    let universe = value
        .get("universe")
        .and_then(Value::as_array)
        .ok_or_else(|| OrderExecutionError::Protocol("spotMeta omitted universe".into()))?;
    universe
        .iter()
        .map(|pair| {
            let instrument = required_text(pair, "name")?.to_owned();
            let pair_index = required_u32(pair, "index")?;
            let base_token_index = pair
                .get("tokens")
                .and_then(Value::as_array)
                .and_then(|tokens| tokens.first())
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(format!(
                        "Hyperliquid spot {instrument} omitted its base token"
                    ))
                })?;
            let base = tokens
                .iter()
                .find(|token| token.get("index").and_then(Value::as_u64) == Some(base_token_index))
                .ok_or_else(|| {
                    OrderExecutionError::Protocol(format!(
                        "Hyperliquid spot {instrument} base token is missing"
                    ))
                })?;
            let size_decimals = required_u32(base, "szDecimals")?;
            let size_decimals = u8::try_from(size_decimals).map_err(|_| {
                OrderExecutionError::Protocol("Hyperliquid spot szDecimals is out of range".into())
            })?;
            let max_price_decimals = 8_u8.checked_sub(size_decimals).ok_or_else(|| {
                OrderExecutionError::Protocol("Hyperliquid spot szDecimals is out of range".into())
            })?;
            Ok(crate::HyperliquidAssetSpec {
                instrument,
                asset_index: SPOT_ASSET_BASE.checked_add(pair_index).ok_or_else(|| {
                    OrderExecutionError::Protocol("Hyperliquid spot asset index overflow".into())
                })?,
                size_decimals,
                max_price_decimals,
            })
        })
        .collect()
}

fn required_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Hyperliquid spot metadata omitted {field}"))
        })
}

fn required_u32(value: &Value, field: &str) -> Result<u32, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Hyperliquid spot metadata omitted {field}"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_the_futures_plane() {
        assert!(require_market(MarketType::Spot).is_ok());
        assert!(require_market(MarketType::Futures).is_err());
    }

    #[test]
    fn arbitern_spot_asset_index_and_precision_come_from_spot_meta() {
        let assets = parse_spot_assets(&serde_json::json!({
            "tokens":[
                {"name":"PURR","index":1,"szDecimals":2},
                {"name":"USDC","index":0,"szDecimals":8}
            ],
            "universe":[{"name":"PURR/USDC","index":7,"tokens":[1,0]}]
        }))
        .unwrap();
        assert_eq!(assets[0].asset_index, 10_007);
        assert_eq!(assets[0].size_decimals, 2);
        assert_eq!(assets[0].max_price_decimals, 6);
    }
}
