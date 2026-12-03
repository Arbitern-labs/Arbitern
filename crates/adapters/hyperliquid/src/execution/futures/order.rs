//! 实现 Hyperliquid 永续的资产索引、风险档位、杠杆准备及订单执行、恢复、历史端口。
//! 输入是 Futures 订单与账户绑定查询，输出统一执行结果；通用签名传输委托 `shared`，Spot 规则不在此处理。

use crate::account::futures::protocol::funding_payment_id;
use crate::execution::shared::history::{
    FILL_CAP, FUNDING_CAP, decimal as history_decimal, fill as history_fill, millis_to_nanos,
    saturated_rows, text as history_text, u64_value as history_u64, validate_history,
};
use crate::execution::shared::order::HyperliquidPrivateOrderClient;
use arb_domain::{
    ExecutionHistoryPage, ExecutionHistoryQuery, FundingPayment, LeverageLimits, MarketType,
    OrderAcknowledgement, OrderLocator, OrderState, PrepareOrder, SubmitOrder, TradeFill,
};
use arb_ports::{
    AccountDataError, ExecutionHistoryPort, OrderExecutionError, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use async_trait::async_trait;
use futures_util::future::try_join_all;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::RwLock;

const META_REFRESH_MILLIS: u64 = 300_000;
const OPEN_INTEREST_CAP_REFRESH_MILLIS: u64 = 60_000;
const SECONDARY_DEX_ASSET_BASE: u32 = 110_000;
const SECONDARY_DEX_ASSET_STRIDE: u32 = 10_000;

#[derive(Debug, Clone, Eq, PartialEq)]
struct MarginTier {
    _lower_bound: Decimal,
    max_leverage: u32,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct CurrentLeverage {
    value: u32,
    is_cross: bool,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct HyperliquidPerpSpec {
    pub asset: crate::HyperliquidAssetSpec,
    tiers: Vec<MarginTier>,
    isolated_only: bool,
}

#[derive(Debug)]
struct FuturesRuntime {
    perps: HashMap<String, HyperliquidPerpSpec>,
    open_interest_capped: HashSet<String>,
    current_leverage: HashMap<String, CurrentLeverage>,
    meta_refreshed_at: u64,
    cap_refreshed_at: u64,
}

#[derive(Clone)]
pub struct HyperliquidFuturesOrderAdapter {
    inner: HyperliquidPrivateOrderClient,
    client: reqwest::Client,
    credentials: crate::HyperliquidCredentials,
    runtime: Arc<RwLock<FuturesRuntime>>,
}

impl HyperliquidFuturesOrderAdapter {
    /// Loads the same all-perp metadata, margin tables and open-interest-cap set as `arbitern` before the
    /// product is registered for execution.
    ///
    /// # Errors
    ///
    /// Preserves Hyperliquid protocol, transport and signing failures.
    pub async fn initialize(
        credentials: crate::HyperliquidCredentials,
    ) -> Result<Self, OrderExecutionError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| OrderExecutionError::Authentication(error.to_string()))?;
        let perps = fetch_perps(&client, &credentials).await?;
        let open_interest_capped = fetch_open_interest_caps(&client, &credentials).await?;
        let current_leverage = fetch_current_leverage(&client, &credentials).await?;
        let now = unix_millis()?;
        let inner = HyperliquidPrivateOrderClient::new(
            credentials.clone(),
            perps.values().map(|spec| spec.asset.clone()),
        )?;
        Ok(Self {
            inner,
            client,
            credentials,
            runtime: Arc::new(RwLock::new(FuturesRuntime {
                perps,
                open_interest_capped,
                current_leverage,
                meta_refreshed_at: now,
                cap_refreshed_at: now,
            })),
        })
    }

    async fn refresh_if_due(&self) {
        let Ok(now) = unix_millis() else {
            return;
        };
        let (refresh_meta, refresh_cap) = {
            let runtime = self.runtime.read().await;
            (
                now.saturating_sub(runtime.meta_refreshed_at) >= META_REFRESH_MILLIS,
                now.saturating_sub(runtime.cap_refreshed_at) >= OPEN_INTEREST_CAP_REFRESH_MILLIS,
            )
        };
        let perps = if refresh_meta {
            fetch_perps(&self.client, &self.credentials).await.ok()
        } else {
            None
        };
        let capped = if refresh_cap {
            fetch_open_interest_caps(&self.client, &self.credentials)
                .await
                .ok()
        } else {
            None
        };
        if let Some(perps) = perps {
            self.inner
                .replace_assets(perps.values().map(|spec| spec.asset.clone()))
                .await;
            let mut runtime = self.runtime.write().await;
            runtime.perps = perps;
            runtime.meta_refreshed_at = now;
        }
        if let Some(capped) = capped {
            let mut runtime = self.runtime.write().await;
            runtime.open_interest_capped = capped;
            runtime.cap_refreshed_at = now;
        }
    }

    async fn refresh_metadata_now(&self) -> Result<(), OrderExecutionError> {
        let perps = fetch_perps(&self.client, &self.credentials).await?;
        self.inner
            .replace_assets(perps.values().map(|spec| spec.asset.clone()))
            .await;
        let mut runtime = self.runtime.write().await;
        runtime.perps = perps;
        runtime.meta_refreshed_at = unix_millis()?;
        Ok(())
    }

    fn leverage_limits_from_spec(
        spec: &HyperliquidPerpSpec,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let max = spec
            .tiers
            .iter()
            .map(|tier| Decimal::from(tier.max_leverage))
            .max()
            .ok_or_else(|| {
                OrderExecutionError::Protocol(
                    "Hyperliquid margin metadata returned no leverage tiers".into(),
                )
            })?;
        Ok(LeverageLimits {
            min: Decimal::ONE,
            max,
            step: Decimal::ONE,
        })
    }

    async fn cached_leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        let runtime = self.runtime.read().await;
        let spec = runtime.perps.get(instrument).ok_or_else(|| {
            OrderExecutionError::InvalidOrder(format!(
                "Hyperliquid perpetual metadata has no {instrument}"
            ))
        })?;
        Self::leverage_limits_from_spec(spec)
    }
}

#[async_trait]
impl OrderPreparationPort for HyperliquidFuturesOrderAdapter {
    async fn leverage_limits(
        &self,
        instrument: &str,
    ) -> Result<LeverageLimits, OrderExecutionError> {
        self.refresh_metadata_now().await?;
        let runtime = self.runtime.read().await;
        let spec = runtime.perps.get(instrument).ok_or_else(|| {
            OrderExecutionError::InvalidOrder(format!(
                "Hyperliquid perpetual metadata has no {instrument}"
            ))
        })?;
        Self::leverage_limits_from_spec(spec)
    }

    async fn prepare_order(&self, preparation: &PrepareOrder) -> Result<(), OrderExecutionError> {
        preparation
            .validate()
            .map_err(|error| OrderExecutionError::InvalidOrder(error.to_string()))?;
        require_market(preparation.order.market_type)?;
        self.refresh_if_due().await;
        let instrument = preparation.order.instrument.as_str();
        let (spec, current_leverage, capped) = {
            let runtime = self.runtime.read().await;
            (
                runtime.perps.get(instrument).cloned(),
                runtime.current_leverage.get(instrument).copied(),
                runtime.open_interest_capped.contains(instrument),
            )
        };
        if capped {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Hyperliquid {instrument} is at its open-interest cap"
            )));
        }
        let spec = spec.ok_or_else(|| {
            OrderExecutionError::InvalidOrder(format!(
                "Hyperliquid perpetual metadata has no {instrument}"
            ))
        })?;
        let Some(leverage) = requested_leverage(preparation)? else {
            return Ok(());
        };
        if !self
            .cached_leverage_limits(instrument)
            .await?
            .contains(Decimal::from(leverage))
        {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Hyperliquid requested leverage {leverage} is outside the exchange range"
            )));
        }
        let is_cross = current_leverage.map_or(!spec.isolated_only, |current| current.is_cross);
        if spec.isolated_only && is_cross {
            return Err(OrderExecutionError::InvalidOrder(format!(
                "Hyperliquid {instrument} only supports isolated margin"
            )));
        }
        if current_leverage
            .is_some_and(|current| current.value == leverage && current.is_cross == is_cross)
        {
            return Ok(());
        }
        self.inner
            .update_leverage(spec.asset.asset_index, is_cross, leverage)
            .await
            .map_err(|error| error.during(&format!("设置杠杆 {leverage}x")))?;
        self.runtime.write().await.current_leverage.insert(
            instrument.to_owned(),
            CurrentLeverage {
                value: leverage,
                is_cross,
            },
        );
        Ok(())
    }
}

#[async_trait]
impl OrderExecutionPort for HyperliquidFuturesOrderAdapter {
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
impl OrderRecoveryPort for HyperliquidFuturesOrderAdapter {
    async fn list_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<Vec<OrderLocator>, OrderExecutionError> {
        self.inner
            .list_open_orders(MarketType::Futures, instruments)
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
impl ExecutionHistoryPort for HyperliquidFuturesOrderAdapter {
    async fn fetch_fills(
        &self,
        request: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage<TradeFill>, AccountDataError> {
        let (instrument, start_ms, end_ms) = validate_history(request, |market| {
            matches!(market, MarketType::Swap | MarketType::Futures)
        })?;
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
            let fill = history_fill(&row, request, &instrument, "hyperliquid_futures_history")?;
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
        let (instrument, start_ms, end_ms) = validate_history(request, |market| {
            matches!(market, MarketType::Swap | MarketType::Futures)
        })?;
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
            "userFunding",
            start_ms,
            end_ms,
            FUNDING_CAP,
        )
        .await?
        {
            let Some(delta) = row.get("delta") else {
                continue;
            };
            if history_text(delta, "type")? != "funding"
                || history_text(delta, "coin")? != instrument
            {
                continue;
            }
            let funding_time_ms = history_u64(&row, "time")?;
            let observed_at_ns = millis_to_nanos(funding_time_ms)?;
            if observed_at_ns < request.window.start_ns || observed_at_ns >= request.window.end_ns {
                continue;
            }
            items.push(FundingPayment {
                account: request.account.clone(),
                market_type: request.market_type,
                instrument: instrument.clone(),
                payment_id: funding_payment_id(&instrument, funding_time_ms),
                asset: "USDC".into(),
                amount: history_decimal(delta, "usdc")?,
                timestamp_ns: observed_at_ns,
                source: "hyperliquid_futures_history".into(),
            });
        }
        items.sort_by_key(|item| item.timestamp_ns);
        Ok(ExecutionHistoryPage {
            items,
            next_cursor: None,
        })
    }
}

fn require_market(market_type: MarketType) -> Result<(), OrderExecutionError> {
    if matches!(market_type, MarketType::Swap | MarketType::Futures) {
        Ok(())
    } else {
        Err(OrderExecutionError::UnsupportedMarket {
            venue: "hyperliquid",
            market_type: market_type.as_str(),
            detail: "Hyperliquid Futures adapter accepts only swap/futures orders",
        })
    }
}

async fn fetch_perps(
    client: &reqwest::Client,
    credentials: &crate::HyperliquidCredentials,
) -> Result<HashMap<String, HyperliquidPerpSpec>, OrderExecutionError> {
    let value = info(client, credentials, json!({"type":"allPerpMetas"})).await?;
    let metas = value.as_array().ok_or_else(|| {
        OrderExecutionError::Protocol("Hyperliquid allPerpMetas is not an array".into())
    })?;
    let mut perps = HashMap::new();
    for (dex_index, meta) in metas.iter().enumerate() {
        if meta.is_null() {
            continue;
        }
        let margin_tables = parse_margin_tables(meta)?;
        let universe = meta
            .get("universe")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Hyperliquid perp metadata omitted universe".into())
            })?;
        for (asset_offset, row) in universe.iter().enumerate() {
            let instrument = required_text(row, "name")?.to_owned();
            let size_decimals = required_u32(row, "szDecimals")?;
            let size_decimals_u8 = u8::try_from(size_decimals).map_err(|_| {
                OrderExecutionError::Protocol("Hyperliquid szDecimals is out of range".into())
            })?;
            let max_price_decimals = 6_u8.checked_sub(size_decimals_u8).ok_or_else(|| {
                OrderExecutionError::Protocol("Hyperliquid szDecimals is out of range".into())
            })?;
            let asset_offset = u32::try_from(asset_offset).map_err(|_| {
                OrderExecutionError::Protocol("Hyperliquid asset index overflow".into())
            })?;
            let asset_index = if dex_index == 0 {
                asset_offset
            } else {
                let dex_offset = u32::try_from(dex_index - 1).map_err(|_| {
                    OrderExecutionError::Protocol("Hyperliquid dex index overflow".into())
                })?;
                SECONDARY_DEX_ASSET_BASE
                    .checked_add(
                        dex_offset
                            .checked_mul(SECONDARY_DEX_ASSET_STRIDE)
                            .ok_or_else(|| {
                                OrderExecutionError::Protocol(
                                    "Hyperliquid dex asset index overflow".into(),
                                )
                            })?,
                    )
                    .and_then(|base| base.checked_add(asset_offset))
                    .ok_or_else(|| {
                        OrderExecutionError::Protocol("Hyperliquid dex asset index overflow".into())
                    })?
            };
            let max_leverage = required_u32(row, "maxLeverage")?;
            let margin_table_id = required_u32(row, "marginTableId")?;
            let tiers = margin_tables
                .get(&margin_table_id)
                .cloned()
                .unwrap_or_else(|| {
                    vec![MarginTier {
                        _lower_bound: Decimal::ZERO,
                        max_leverage,
                    }]
                });
            perps.insert(
                instrument.clone(),
                HyperliquidPerpSpec {
                    asset: crate::HyperliquidAssetSpec {
                        instrument,
                        asset_index,
                        size_decimals: size_decimals_u8,
                        max_price_decimals,
                    },
                    tiers,
                    isolated_only: is_isolated_only(row),
                },
            );
        }
    }
    Ok(perps)
}

fn parse_margin_tables(meta: &Value) -> Result<HashMap<u32, Vec<MarginTier>>, OrderExecutionError> {
    let mut tables = HashMap::new();
    let rows = meta
        .get("marginTables")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            OrderExecutionError::Protocol("Hyperliquid metadata omitted marginTables".into())
        })?;
    for row in rows {
        let tuple = row.as_array().filter(|row| row.len() == 2).ok_or_else(|| {
            OrderExecutionError::Protocol("invalid Hyperliquid margin table tuple".into())
        })?;
        let table_id = tuple[0]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| {
                OrderExecutionError::Protocol("invalid Hyperliquid margin table id".into())
            })?;
        let tiers = tuple[1]
            .get("marginTiers")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                OrderExecutionError::Protocol("Hyperliquid margin table omitted tiers".into())
            })?
            .iter()
            .map(|tier| {
                Ok(MarginTier {
                    _lower_bound: required_decimal(tier, "lowerBound")?,
                    max_leverage: required_u32(tier, "maxLeverage")?,
                })
            })
            .collect::<Result<Vec<_>, OrderExecutionError>>()?;
        tables.insert(table_id, tiers);
    }
    Ok(tables)
}

async fn fetch_open_interest_caps(
    client: &reqwest::Client,
    credentials: &crate::HyperliquidCredentials,
) -> Result<HashSet<String>, OrderExecutionError> {
    let dexes = info(client, credentials, json!({"type":"perpDexs"})).await?;
    let mut names = vec![None::<String>];
    if let Some(rows) = dexes.as_array() {
        names.extend(rows.iter().filter_map(|row| {
            row.get("name")
                .and_then(Value::as_str)
                .map(|name| Some(name.to_owned()))
        }));
    }
    let mut capped = HashSet::new();
    for dex in names {
        let payload = dex.as_ref().map_or_else(
            || json!({"type":"perpsAtOpenInterestCap"}),
            |dex| json!({"type":"perpsAtOpenInterestCap", "dex":dex}),
        );
        let rows = info(client, credentials, payload).await?;
        for coin in rows
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            capped.insert(match dex.as_deref() {
                Some(dex) if !coin.contains(':') => format!("{dex}:{coin}"),
                _ => coin.to_owned(),
            });
        }
    }
    Ok(capped)
}

async fn fetch_current_leverage(
    client: &reqwest::Client,
    credentials: &crate::HyperliquidCredentials,
) -> Result<HashMap<String, CurrentLeverage>, OrderExecutionError> {
    let Some(user) = credentials.account_address() else {
        return Ok(HashMap::new());
    };
    let dexes = info(client, credentials, json!({"type":"perpDexs"})).await?;
    let mut names = vec![None::<String>];
    if let Some(rows) = dexes.as_array() {
        names.extend(rows.iter().filter_map(|row| {
            row.get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .map(Some)
        }));
    }
    let states = try_join_all(names.into_iter().map(|dex| async move {
        let payload = dex.as_ref().map_or_else(
            || json!({"type":"clearinghouseState", "user":user}),
            |dex| json!({"type":"clearinghouseState", "user":user, "dex":dex}),
        );
        let state = info(client, credentials, payload).await?;
        Ok::<_, OrderExecutionError>((dex, state))
    }))
    .await?;
    let mut leverage = HashMap::new();
    for (dex, state) in states {
        leverage.extend(parse_current_leverage(&state, dex.as_deref()));
    }
    Ok(leverage)
}

fn parse_current_leverage(state: &Value, dex: Option<&str>) -> HashMap<String, CurrentLeverage> {
    let mut leverage = HashMap::new();
    for row in state
        .get("assetPositions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(position) = row.get("position") else {
            continue;
        };
        let Some(coin) = position.get("coin").and_then(Value::as_str) else {
            continue;
        };
        let Some(value) = position
            .pointer("/leverage/value")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
        else {
            continue;
        };
        let Some(is_cross) = (match position.pointer("/leverage/type").and_then(Value::as_str) {
            Some("cross") => Some(true),
            Some("isolated") => Some(false),
            _ => None,
        }) else {
            continue;
        };
        let instrument = match dex {
            Some(dex) if !coin.contains(':') => format!("{dex}:{coin}"),
            _ => coin.to_owned(),
        };
        leverage.insert(instrument, CurrentLeverage { value, is_cross });
    }
    leverage
}

fn is_isolated_only(row: &Value) -> bool {
    row.get("onlyIsolated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || row
            .get("marginMode")
            .and_then(Value::as_str)
            .is_some_and(|mode| matches!(mode, "noCross" | "strictIsolated"))
}

async fn info(
    client: &reqwest::Client,
    credentials: &crate::HyperliquidCredentials,
    payload: Value,
) -> Result<Value, OrderExecutionError> {
    let base = if credentials.is_mainnet() {
        "https://api.hyperliquid.xyz/info"
    } else {
        "https://api.hyperliquid-testnet.xyz/info"
    };
    let response = client
        .post(base)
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
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned),
        ));
    }
    Ok(value)
}

fn requested_leverage(preparation: &PrepareOrder) -> Result<Option<u32>, OrderExecutionError> {
    preparation
        .leverage
        .map(|value| {
            value.to_u32().ok_or_else(|| {
                OrderExecutionError::InvalidOrder("Hyperliquid leverage is out of range".into())
            })
        })
        .transpose()
}

fn required_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Hyperliquid metadata omitted {field}"))
        })
}

fn required_u32(value: &Value, field: &str) -> Result<u32, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Hyperliquid metadata omitted {field}"))
        })
}

fn required_decimal(value: &Value, field: &str) -> Result<Decimal, OrderExecutionError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            OrderExecutionError::Protocol(format!("Hyperliquid metadata omitted {field}"))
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
    use arb_domain::Venue;

    #[test]
    fn rejects_the_spot_plane() {
        assert!(require_market(MarketType::Futures).is_ok());
        assert!(require_market(MarketType::Spot).is_err());
    }

    #[test]
    fn parses_arbitern_multi_dex_asset_indexes_and_margin_tables() {
        let value = serde_json::json!([
            {
                "universe":[{"name":"BTC","szDecimals":5,"maxLeverage":50,"marginTableId":1}],
                "marginTables":[[1,{"marginTiers":[{"lowerBound":"0","maxLeverage":50}]}]]
            },
            {
                "universe":[{"name":"xyz:ABC","szDecimals":2,"maxLeverage":10,"marginTableId":2}],
                "marginTables":[[2,{"marginTiers":[{"lowerBound":"0","maxLeverage":10}]}]]
            }
        ]);
        let mut perps = HashMap::new();
        for (dex_index, meta) in value.as_array().unwrap().iter().enumerate() {
            let tables = parse_margin_tables(meta).unwrap();
            let row = &meta["universe"][0];
            let name = required_text(row, "name").unwrap().to_owned();
            let offset = 0_u32;
            let asset_index = if dex_index == 0 {
                offset
            } else {
                SECONDARY_DEX_ASSET_BASE
                    + (u32::try_from(dex_index).unwrap() - 1) * SECONDARY_DEX_ASSET_STRIDE
                    + offset
            };
            perps.insert(name, (asset_index, tables));
        }
        assert_eq!(perps["BTC"].0, 0);
        assert_eq!(perps["xyz:ABC"].0, 110_000);
        assert_eq!(perps["BTC"].1[&1][0].max_leverage, 50);
    }

    #[test]
    fn explicit_leverage_is_used_as_is_and_none_preserves_exchange_state() {
        let mut preparation = PrepareOrder {
            order: SubmitOrder {
                order_type: arb_domain::OrderType::Limit,
                quote_quantity: None,
                venue: Venue::Hyperliquid,
                market_type: MarketType::Futures,
                instrument: "BTC".into(),
                side: arb_domain::OrderSide::Buy,
                position_side: arb_domain::PositionSide::OneWay,
                quantity: Decimal::ONE,
                limit_price: Decimal::from(100),
                time_in_force: arb_domain::TimeInForce::Ioc,
                reduce_only: false,
                client_order_id: arb_domain::ClientOrderId::new("hyperliquid-lev-test").unwrap(),
            },
            current_quantity: Decimal::ZERO,
            leverage: Some(Decimal::ONE),
            quantity_step: None,
            min_quantity: None,
            min_notional: None,
        };
        assert_eq!(requested_leverage(&preparation).unwrap(), Some(1));
        preparation.leverage = Some(Decimal::from(7));
        assert_eq!(requested_leverage(&preparation).unwrap(), Some(7));
        preparation.leverage = None;
        assert_eq!(requested_leverage(&preparation).unwrap(), None);
    }

    #[test]
    fn isolated_mode_preserves_exchange_leverage_range_and_position_mode() {
        let current = parse_current_leverage(
            &serde_json::json!({
                "assetPositions": [{
                    "position": {
                        "coin": "BTC",
                        "leverage": {"type": "isolated", "value": 7}
                    }
                }]
            }),
            None,
        );
        assert_eq!(
            current["BTC"],
            CurrentLeverage {
                value: 7,
                is_cross: false,
            }
        );
        let spec = HyperliquidPerpSpec {
            asset: crate::HyperliquidAssetSpec {
                instrument: "BTC".into(),
                asset_index: 0,
                size_decimals: 5,
                max_price_decimals: 1,
            },
            tiers: vec![MarginTier {
                _lower_bound: Decimal::ZERO,
                max_leverage: 50,
            }],
            isolated_only: true,
        };
        assert_eq!(
            HyperliquidFuturesOrderAdapter::leverage_limits_from_spec(&spec)
                .unwrap()
                .max,
            Decimal::from(50)
        );
        let hip3 = parse_current_leverage(
            &serde_json::json!({
                "assetPositions": [{
                    "position": {
                        "coin": "ABC",
                        "leverage": {"type": "isolated", "value": 9}
                    }
                }]
            }),
            Some("xyz"),
        );
        assert!(!hip3["xyz:ABC"].is_cross);
        assert_eq!(hip3["xyz:ABC"].value, 9);
        assert!(is_isolated_only(
            &serde_json::json!({"marginMode": "noCross"})
        ));
        assert!(is_isolated_only(
            &serde_json::json!({"marginMode": "strictIsolated"})
        ));
    }
}
