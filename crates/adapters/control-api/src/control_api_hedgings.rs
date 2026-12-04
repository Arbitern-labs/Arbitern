//! Hedging、持仓视图、累计轮次与最近 Episode、Adjustment 的控制面 DTO、校验与持久化 Handler，
//! 复用 Episode 的收益字段投影；Episode 事实仍由 Episode 查询模块负责完整读取。
//! 输入表单配置、账户镜像和订单分账，输出只读投影或原子配置更新；主仓位来自本卡片分账，
//! 账户真实方向与风险另列，未同步时保持未知，其他卡片的账户仓位不替换本卡片数量。
//! 将写入表单解码为 Engine 卡片设置输入，映射受理结果和错误。
//! 下单调度、配对数量与杠杆应用属于运行时和执行 Adapter，不由 HTTP Handler 执行。

use super::episodes_api::EpisodeAccountingWire;
use super::{
    AccountMirror, AccountPosition, AccountScope, AdjustmentCursor, AdjustmentScope, ApiError,
    ArbiternLegWire, ArbiternPairView, AuthenticatedSession, ControlApiState, Decimal, Deserialize,
    DomainAdjustmentQuery, DomainHedgingQuery, EpisodeItemView, Extension, FormulaLegInput,
    FormulaMetricValue, FormulaMetrics, FormulaRuntimeInput, Hedging, HedgingCursor,
    HedgingExecutionSettings, HedgingLeg, HedgingRecord, HedgingStatus, Json, JsonRejection, Path,
    PositionSide, Query, RawQuery, Result, Serialize, State, StatusCode, TickType,
    arbitern_episode_view, arbitern_milliseconds_to_nanoseconds,
    arbitern_nanoseconds_to_milliseconds, arbitern_pair_view, control_json, decode_arbitern_cursor,
    deserialize_arbitern_decimal, deserialize_arbitern_decimal_options,
    deserialize_arbitern_optional_decimal, encode_arbitern_cursor, json, map_control_state_error,
    map_episode_state_error, normalized_decimal_json, parse_query_limit, raw_query_pairs,
    reject_unknown_query_fields, take_array_query_values, take_single_query_value,
    unix_timestamp_ns,
};
use arb_domain::{
    EpisodeLeg, FuturesRatioConfig, InstrumentTradingStatus, OrderSide, RiskMetric, RiskMetricKind,
    TradingMode, is_ratio_strategy, market_pair,
};
use arb_engine_core::hedging_runtime::card_commands::settings::{
    CardSettingsError, CardSettingsQueries, CreateCardSettings, UpdateCardSettings,
};

/// A stopped product explains every other symptom (no quotes, no orders), so it takes precedence.
/// Read from `MarketStore` because a halted product may no longer produce Ticks.
async fn halted_leg_diagnostic(
    state: &ControlApiState,
    record: &HedgingRecord,
) -> Option<arb_engine_core::hedging_runtime::HedgingExecutionDiagnostic> {
    for (role, leg) in [
        ("long", &record.state.hedging.long),
        ("short", &record.state.hedging.short),
    ] {
        if let Some(metadata) = state
            .market_store
            .instrument(&market_pair(leg.venue, leg.market_type, &leg.instrument))
            .await
            && metadata.trading_status == InstrumentTradingStatus::Halted
        {
            return Some(
                arb_engine_core::hedging_runtime::halted_instrument_diagnostic(
                    role,
                    &metadata.status,
                ),
            );
        }
    }
    None
}

/// 读视图专用：腿所在账户的 REST 快照持续失败时，卡片上的仓位/下单诊断都基于过期镜像，
/// 先给出账户同步根因，避免“可平仓位不足”等派生提示误导排查。不进入 Tick→place 热路径。
async fn degraded_account_diagnostic(
    state: &ControlApiState,
    record: &HedgingRecord,
) -> Option<arb_engine_core::hedging_runtime::HedgingExecutionDiagnostic> {
    for (role, leg) in [
        ("long", &record.state.hedging.long),
        ("short", &record.state.hedging.short),
    ] {
        let Some(store_id) =
            super::accounts_api::resolve_store_account_id(state, &leg.account_id, leg.venue).await
        else {
            continue;
        };
        if let Some(message) = state
            .account_runtimes
            .status(&store_id)
            .await
            .and_then(|status| status.degraded_message().map(str::to_owned))
        {
            return Some(
                arb_engine_core::hedging_runtime::degraded_account_diagnostic(role, &message),
            );
        }
    }
    None
}

pub(super) struct HedgingListQuery {
    search: String,
    strategy: Option<String>,
    statuses: Vec<HedgingStatus>,
    cursor: Option<HedgingCursor>,
    limit: usize,
    metrics: Vec<String>,
}

impl HedgingListQuery {
    pub(super) fn from_raw(raw: Option<&str>) -> Result<Self, ApiError> {
        let pairs = raw_query_pairs(raw);
        reject_unknown_query_fields(
            &pairs,
            &[
                "search", "strategy", "statuses", "cursor", "limit", "metrics",
            ],
        )?;
        let statuses = take_array_query_values(&pairs, "statuses")?
            .iter()
            .map(|value| parse_hedging_status(value))
            .collect::<Result<Vec<_>, _>>()?;
        let metrics = take_array_query_values(&pairs, "metrics")?;
        validate_hedging_metrics(&metrics)?;
        let cursor = decode_arbitern_cursor::<HedgingCursorWire>(
            take_single_query_value(&pairs, "cursor")?,
            "Hedging",
        )?
        .map(HedgingCursor::try_from)
        .transpose()?;
        Ok(Self {
            search: take_single_query_value(&pairs, "search")?.unwrap_or_default(),
            strategy: take_single_query_value(&pairs, "strategy")?
                .filter(|value| !value.is_empty()),
            statuses,
            cursor,
            limit: parse_query_limit(take_single_query_value(&pairs, "limit")?, 20)?,
            metrics,
        })
    }

    pub(super) fn into_domain(self) -> Result<DomainHedgingQuery, ApiError> {
        let query = DomainHedgingQuery {
            search: self.search,
            strategy: self.strategy,
            statuses: self.statuses,
            cursor: self.cursor,
            limit: self.limit,
        };
        if !query.is_valid() {
            return Err(ApiError::bad_request(
                "invalid_hedging_query",
                "对冲筛选或游标无效。",
            ));
        }
        Ok(query)
    }
}

pub(super) fn parse_hedging_status(value: &str) -> Result<HedgingStatus, ApiError> {
    match value {
        "disabled" => Ok(HedgingStatus::Disabled),
        "reduce-only" => Ok(HedgingStatus::ReduceOnly),
        "running" => Ok(HedgingStatus::Running),
        _ => Err(ApiError::bad_request(
            "invalid_hedging_query",
            format!("未知对冲状态：{value}"),
        )),
    }
}

pub(super) async fn list_hedgings(
    State(state): State<ControlApiState>,
    RawQuery(raw): RawQuery,
) -> Result<Json<HedgingViewPage>, ApiError> {
    let query = HedgingListQuery::from_raw(raw.as_deref())?;
    let metrics = FormulaMetrics::parse(&query.metrics)
        .map_err(|error| ApiError::bad_request("invalid_formula", error.to_string()))?;
    let page = state
        .control_state
        .query_hedgings(query.into_domain()?)
        .await
        .map_err(map_control_state_error)?;
    let mut items = Vec::with_capacity(page.items.len());
    for record in page.items {
        let record = state
            .hedging_runtime
            .current_record(&record.state.hedging.id)
            .await
            .unwrap_or(record);
        items.push(project_hedging_view(&state, record, &metrics).await?);
    }
    Ok(Json(HedgingViewPage {
        items,
        cursor: page
            .cursor
            .map(|cursor| encode_arbitern_cursor(&HedgingCursorWire::from(cursor)))
            .transpose()?,
    }))
}

pub(super) async fn get_hedging(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<HedgingGetResponse>, ApiError> {
    let pairs = raw_query_pairs(raw.as_deref());
    reject_unknown_query_fields(&pairs, &["metrics"])?;
    let metric_expressions = take_array_query_values(&pairs, "metrics")?;
    validate_hedging_metrics(&metric_expressions)?;
    let record = state
        .control_state
        .load_hedging(&id)
        .await
        .map_err(map_control_state_error)?;
    let metrics = FormulaMetrics::parse(&metric_expressions)
        .map_err(|error| ApiError::bad_request("invalid_formula", error.to_string()))?;
    let item = match record {
        Some(record) => {
            let record = state
                .hedging_runtime
                .current_record(&record.state.hedging.id)
                .await
                .unwrap_or(record);
            Some(project_hedging_view(&state, record, &metrics).await?)
        }
        None => None,
    };
    Ok(Json(HedgingGetResponse { item }))
}

/// 工作台卡片与详情一次读取的公式指标上限（含两腿双侧盘口、资金费与结算时间）。
const MAX_HEDGING_METRICS: usize = 24;

pub(super) fn validate_hedging_metrics(metrics: &[String]) -> Result<(), ApiError> {
    if metrics.len() > MAX_HEDGING_METRICS {
        return Err(ApiError::bad_request(
            "invalid_hedging_query",
            "metrics 最多 24 个。",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_lines)] // Keep the complete read-only Hedging DTO projection together.
pub(super) async fn project_hedging_view(
    state: &ControlApiState,
    record: HedgingRecord,
    metrics: &FormulaMetrics,
) -> Result<HedgingReadView, ApiError> {
    // ponytail: 每卡查询本地累计轮次与 latest；页规模增长后再做批量投影，不增加逐卡 REST。
    let episode_count = state
        .episode_state
        .count_episodes(&record.state.hedging.id)
        .await
        .map_err(map_episode_state_error)?;
    let latest_episode = state
        .episode_state
        .latest_episode(&record.state.hedging.id)
        .await
        .map_err(map_episode_state_error)?
        .and_then(|episode| {
            hedging_episode_summary(
                episode,
                &record.state.hedging.long,
                &record.state.hedging.short,
            )
        });
    let now_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    let long_pair = state
        .pair_catalog
        .get(
            record.state.hedging.long.venue,
            record.state.hedging.long.market_type,
            &record.state.hedging.long.instrument,
        )
        .await;
    let short_pair = state
        .pair_catalog
        .get(
            record.state.hedging.short.venue,
            record.state.hedging.short.market_type,
            &record.state.hedging.short.instrument,
        )
        .await;
    let long_snapshot = state
        .tick_store
        .market_snapshot(arb_domain::market_pair_id(
            record.state.hedging.long.venue,
            record.state.hedging.long.market_type,
            &record.state.hedging.long.instrument,
        ))
        .await;
    let short_snapshot = state
        .tick_store
        .market_snapshot(arb_domain::market_pair_id(
            record.state.hedging.short.venue,
            record.state.hedging.short.market_type,
            &record.state.hedging.short.instrument,
        ))
        .await;
    let long_account = AccountScope {
        venue: record.state.hedging.long.venue,
        account_id: record.state.hedging.long.account_id.clone(),
    };
    let short_account = AccountScope {
        venue: record.state.hedging.short.venue,
        account_id: record.state.hedging.short.account_id.clone(),
    };
    let long_position = state
        .account_mirror
        .strategy_position(
            &record.state.hedging.id,
            &record.state.hedging.long,
            PositionSide::Long,
        )
        .await;
    let short_position = state
        .account_mirror
        .strategy_position(
            &record.state.hedging.id,
            &record.state.hedging.short,
            PositionSide::Short,
        )
        .await;
    let (long_authoritative_positions, short_authoritative_positions) = tokio::join!(
        state.account_mirror.authoritative_positions(&long_account),
        state.account_mirror.authoritative_positions(&short_account),
    );
    // Risk is exchange-authoritative, not the optimistic quantity including pending order Intents.
    let (long_risk_position, short_risk_position) = tokio::join!(
        hedging_risk_position(state, long_position.as_ref()),
        hedging_risk_position(state, short_position.as_ref()),
    );
    let (long_account_risk, short_account_risk) = tokio::join!(
        state
            .account_mirror
            .account_risk(&long_account, record.state.hedging.long.market_type),
        state
            .account_mirror
            .account_risk(&short_account, record.state.hedging.short.market_type),
    );
    let long_risk = long_account_risk
        .as_ref()
        .and_then(|risk| risk.liquidation_probability);
    let short_risk = short_account_risk
        .as_ref()
        .and_then(|risk| risk.liquidation_probability);
    let (long_observed_positions, short_observed_positions) = tokio::join!(
        hedging_observed_positions(
            state,
            &record.state.hedging.long,
            long_authoritative_positions,
            long_account_risk.as_ref(),
            long_snapshot.as_ref(),
            now_ns,
        ),
        hedging_observed_positions(
            state,
            &record.state.hedging.short,
            short_authoritative_positions,
            short_account_risk.as_ref(),
            short_snapshot.as_ref(),
            now_ns,
        ),
    );
    // 卡片价差与下单信号同一口径：B 腿价格按实时汇率换算到 A 腿计价币。
    let price_fx = state
        .hedging_runtime
        .quote_fx(
            &record.state.hedging.long,
            &record.state.hedging.short,
            now_ns,
        )
        .await
        .rate;
    let values = metrics.evaluate(FormulaRuntimeInput {
        now_ns,
        now_ms: Decimal::from(now_ns / 1_000_000),
        scale: record.state.hedging.scale,
        price_fx,
        params: &record.state.hedging.params,
        long: FormulaLegInput {
            market: long_snapshot.as_ref(),
            position_quantity: long_position.as_ref().map(|position| position.quantity),
            liquidation_price: long_position
                .as_ref()
                .and_then(|position| position.liquidation_price),
            account_liquidation_probability: long_risk,
        },
        short: FormulaLegInput {
            market: short_snapshot.as_ref(),
            position_quantity: short_position.as_ref().map(|position| position.quantity),
            liquidation_price: short_position
                .as_ref()
                .and_then(|position| position.liquidation_price),
            account_liquidation_probability: short_risk,
        },
    });
    let long_allocation = hedging_allocation_view(
        &state.account_mirror,
        &record.state.hedging.long,
        PositionSide::Long,
        long_pair.as_ref().map(|pair| pair.base_asset.as_str()),
    )
    .await;
    let short_allocation = hedging_allocation_view(
        &state.account_mirror,
        &record.state.hedging.short,
        PositionSide::Short,
        short_pair.as_ref().map(|pair| pair.base_asset.as_str()),
    )
    .await;
    let long_pair = match long_pair {
        Some(pair) => arbitern_pair_view(state, pair).await?,
        None => None,
    };
    let short_pair = match short_pair {
        Some(pair) => arbitern_pair_view(state, pair).await?,
        None => None,
    };
    let futures_ratio = if is_ratio_strategy(&record.state.hedging.strategy) {
        let config = FuturesRatioConfig::from_params(&record.state.hedging.params);
        let quotes = long_snapshot
            .as_ref()
            .zip(short_snapshot.as_ref())
            .and_then(|(long, short)| {
                arb_engine_core::futures_ratio_quotes(
                    long.latest(TickType::BidPrice)?.value.value(),
                    long.latest(TickType::AskPrice)?.value.value(),
                    short.latest(TickType::BidPrice)?.value.value() * price_fx,
                    short.latest(TickType::AskPrice)?.value.value() * price_fx,
                    config.and_then(|config| config.regression_ratio),
                )
            });
        Some(FuturesRatioReadView {
            open_ratio: quotes.map(|quotes| normalized_decimal_json(quotes.open_ratio)),
            close_ratio: quotes.map(|quotes| normalized_decimal_json(quotes.close_ratio)),
            open_spread_bps: quotes
                .and_then(|quotes| quotes.open_spread_bps)
                .map(normalized_decimal_json),
            close_spread_bps: quotes
                .and_then(|quotes| quotes.close_spread_bps)
                .map(normalized_decimal_json),
        })
    } else {
        None
    };
    Ok(HedgingReadView {
        futures_ratio,
        runtime_state: state
            .hedging_runtime
            .runtime_state(&record.state.hedging.id)
            .await,
        name: record.state.display_name.clone(),
        execution_diagnostic: if let Some(diagnostic) = halted_leg_diagnostic(state, &record).await
        {
            Some(diagnostic)
        } else if let Some(diagnostic) = degraded_account_diagnostic(state, &record).await {
            Some(diagnostic)
        } else {
            state
                .hedging_runtime
                .execution_diagnostic(&record.state.hedging.id)
                .await
        },
        hedging: ArbiternHedgingWire::try_from(record.state.hedging.clone())?,
        execution: hedging_execution_view(&record),
        episode_count,
        latest_episode,
        long: HedgingSideView {
            leg: record.state.hedging.long.clone().try_into()?,
            pair: long_pair,
            risk: hedging_risk_view(
                long_risk_position.as_ref(),
                long_account_risk.as_ref(),
                long_snapshot.as_ref(),
                record.state.hedging.long.market_type,
                now_ns,
            ),
            position: hedging_position_view(long_position, long_snapshot.as_ref(), now_ns),
            observed_positions: long_observed_positions,
            allocation: long_allocation,
        },
        short: HedgingSideView {
            leg: record.state.hedging.short.clone().try_into()?,
            pair: short_pair,
            risk: hedging_risk_view(
                short_risk_position.as_ref(),
                short_account_risk.as_ref(),
                short_snapshot.as_ref(),
                record.state.hedging.short.market_type,
                now_ns,
            ),
            position: hedging_position_view(short_position, short_snapshot.as_ref(), now_ns),
            observed_positions: short_observed_positions,
            allocation: short_allocation,
        },
        metrics: values.into_iter().map(metric_view).collect(),
    })
}

fn hedging_execution_view(record: &HedgingRecord) -> HedgingExecutionView {
    HedgingExecutionView {
        card_options: record.execution.card_options,
        disable_open: record.execution.disable_open,
        disable_close: record.execution.disable_close,
        stop_loss: record.execution.stop_loss.map(normalized_decimal_json),
        full_to_disable_open: record.execution.full_to_disable_open,
        stop_after_round: record.execution.stop_after_round,
        ab_first: record.execution.ab_first,
        mode: record.execution.mode,
        max_position_notional: record
            .execution
            .notional
            .map(|settings| normalized_decimal_json(settings.max_position_notional)),
        min_order_notional: normalized_decimal_json(record.execution.min_order_notional),
        max_order_notional: normalized_decimal_json(record.execution.max_order_notional),
        slippage_ticks: record.execution.long_slippage_ticks,
        long_leverage: record.execution.long_leverage.map(normalized_decimal_json),
        short_leverage: record.execution.short_leverage.map(normalized_decimal_json),
        mmr_forbid_open: normalized_decimal_json(record.execution.mmr_forbid_open),
        mmr_force_reduce: normalized_decimal_json(record.execution.mmr_force_reduce),
        liq_forbid_open: normalized_decimal_json(record.execution.liq_forbid_open),
        liq_force_reduce: normalized_decimal_json(record.execution.liq_force_reduce),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_field_names)] // Public DTO spells out the quantity unit for all three scopes.
struct HedgingAllocationView {
    account_quantity: serde_json::Value,
    allocated_quantity: serde_json::Value,
    unallocated_quantity: serde_json::Value,
}

async fn hedging_allocation_view(
    accounts: &AccountMirror,
    leg: &HedgingLeg,
    side: PositionSide,
    base_asset: Option<&str>,
) -> Option<HedgingAllocationView> {
    let account = AccountScope {
        venue: leg.venue,
        account_id: leg.account_id.clone(),
    };
    let spot = arb_domain::PairMarketKind::from_market_type(leg.market_type)
        == arb_domain::PairMarketKind::Spot;
    if accounts.account_fact_revision(&account).await == 0 || (spot && side == PositionSide::Short)
    {
        return None;
    }
    let account_quantity = if spot {
        let asset = base_asset?;
        accounts
            .balances(&account)
            .await
            .into_iter()
            .find(|balance| {
                balance.key.market_type == leg.market_type
                    && balance.key.asset.eq_ignore_ascii_case(asset)
            })?
            .total
    } else {
        accounts
            .authoritative_positions(&account)
            .await
            .into_iter()
            .filter(|position| {
                position.key.market_type == leg.market_type
                    && position.key.instrument == leg.instrument
                    && (position.key.side == side || position.key.side == PositionSide::OneWay)
                    && position.matches_direction(side)
            })
            .map(|position| position.quantity)
            .sum()
    };
    let allocated = accounts
        .strategy_positions
        .allocated_quantity(
            leg,
            if side == PositionSide::Long {
                arb_domain::EpisodeLeg::Long
            } else {
                arb_domain::EpisodeLeg::Short
            },
        )
        .await;
    Some(HedgingAllocationView {
        account_quantity: normalized_decimal_json(account_quantity),
        allocated_quantity: normalized_decimal_json(allocated),
        unallocated_quantity: normalized_decimal_json(account_quantity - allocated),
    })
}

pub(super) async fn hedging_leg_risk(
    accounts: &AccountMirror,
    leg: &HedgingLeg,
) -> Option<Decimal> {
    accounts
        .account_liquidation_probability(
            &AccountScope {
                venue: leg.venue,
                account_id: leg.account_id.clone(),
            },
            leg.market_type,
        )
        .await
}

pub(super) async fn hedging_leg_position(
    accounts: &AccountMirror,
    leg: &HedgingLeg,
    preferred_side: PositionSide,
) -> Option<AccountPosition> {
    if preferred_side == PositionSide::Short
        && arb_domain::PairMarketKind::from_market_type(leg.market_type)
            == arb_domain::PairMarketKind::Spot
    {
        return accounts.spot_sold_position(leg).await;
    }
    let scope = AccountScope {
        venue: leg.venue,
        account_id: leg.account_id.clone(),
    };
    if accounts.account_revision(&scope).await == 0 {
        return None;
    }
    let positions = accounts.positions(&scope).await;
    positions
        .iter()
        .find(|position| {
            position.key.market_type == leg.market_type
                && position.key.instrument == leg.instrument
                && position.key.side == preferred_side
        })
        .or_else(|| {
            positions.iter().find(|position| {
                position.key.market_type == leg.market_type
                    && position.key.instrument == leg.instrument
                    && position.key.side == PositionSide::OneWay
            })
        })
        .cloned()
}

pub(super) fn hedging_position_view(
    position: Option<AccountPosition>,
    snapshot: Option<&arb_engine_core::MarketSnapshot>,
    now_ns: i64,
) -> Option<HedgingPositionView> {
    let position = position?;
    let direction = match (position.key.side, position.net_side) {
        (PositionSide::Long, _) | (PositionSide::OneWay, Some(OrderSide::Buy)) => {
            Some(Decimal::ONE)
        }
        (PositionSide::Short, _) | (PositionSide::OneWay, Some(OrderSide::Sell)) => {
            Some(Decimal::NEGATIVE_ONE)
        }
        (PositionSide::OneWay, None) => None,
    };
    // 优先平仓可成交价：多头按买一、空头按卖一；盘口缺失时退回最新成交价，
    // 再退回标记价（Hyperliquid 合约行情不含成交价）。
    let executable = match direction {
        Some(direction) if direction > Decimal::ZERO => Some((TickType::BidPrice, "bid")),
        Some(_) => Some((TickType::AskPrice, "ask")),
        None => None,
    };
    let fresh_market = executable
        .into_iter()
        .chain([(TickType::LastPrice, "last"), (TickType::MarkPrice, "mark")])
        .find_map(|(kind, source)| {
            snapshot
                .and_then(|snapshot| snapshot.fresh_latest(kind, now_ns))
                .map(|tick| (tick.value.value(), source))
        });
    let fresh_last = fresh_market.map(|(price, _)| price);
    let entry_price = position.entry_price;
    let valuation_price = fresh_last.or(entry_price);
    let valuation_source = match (fresh_market, entry_price) {
        (Some((_, source)), _) => Some(source),
        (None, Some(_)) => Some("entry"),
        (None, None) => None,
    };
    let price_change_rate = fresh_last
        .zip(entry_price.filter(|price| *price > Decimal::ZERO))
        .and_then(|(last, entry)| last.checked_sub(entry)?.checked_div(entry))
        .map(normalized_decimal_json);
    let unrealized_pnl = fresh_last
        .zip(entry_price.filter(|price| *price > Decimal::ZERO))
        .zip(direction)
        .and_then(|((last, entry), direction)| {
            position
                .quantity
                .checked_mul(last.checked_sub(entry)?)?
                .checked_mul(direction)
        })
        .map(normalized_decimal_json);
    Some(HedgingPositionView {
        pair: position.key.instrument,
        direction: match position.key.side {
            PositionSide::Long => Some(OrderSide::Buy),
            PositionSide::Short => Some(OrderSide::Sell),
            PositionSide::OneWay => position.net_side,
        },
        quantity: normalized_decimal_json(position.quantity),
        entry_price: entry_price.map(normalized_decimal_json),
        valuation_price: valuation_price.map(normalized_decimal_json),
        valuation_source,
        price_change_rate,
        unrealized_pnl,
        liq_price: position.liquidation_price.map(normalized_decimal_json),
        notional: normalized_decimal_json(
            position
                .quantity
                .checked_mul(valuation_price.unwrap_or(Decimal::ZERO))
                .unwrap_or(Decimal::ZERO),
        ),
    })
}

async fn hedging_risk_position(
    state: &ControlApiState,
    position: Option<&AccountPosition>,
) -> Option<AccountPosition> {
    let position = state
        .account_mirror
        .authoritative_position(&position?.key)
        .await?;
    Some(enrich_risk_position(state, position).await)
}

async fn enrich_risk_position(
    state: &ControlApiState,
    mut position: AccountPosition,
) -> AccountPosition {
    if position.risk_metrics.iter().any(|metric| {
        matches!(
            metric.kind,
            RiskMetricKind::MaintenanceMarginTierId | RiskMetricKind::PositionNotional
        )
    }) && !position
        .risk_metrics
        .iter()
        .any(|metric| metric.kind == RiskMetricKind::MaintenanceMarginRate)
    {
        let pair = arb_domain::market_pair(
            position.key.account.venue,
            position.key.market_type,
            &position.key.instrument,
        );
        if let Some(metadata) = state.market_store.instrument(&pair).await
            && let Some(rate) = arb_engine_core::maintenance_margin_rate(&position, &metadata)
        {
            position.risk_metrics.push(rate);
        }
    }
    position
}

async fn hedging_observed_positions(
    state: &ControlApiState,
    leg: &HedgingLeg,
    positions: Vec<AccountPosition>,
    account: Option<&arb_domain::AccountRisk>,
    market: Option<&arb_engine_core::MarketSnapshot>,
    now_ns: i64,
) -> Vec<HedgingObservedPositionView> {
    let positions = observed_position_candidates(positions, leg);
    let mut views = Vec::with_capacity(positions.len());
    for position in positions {
        let position = enrich_risk_position(state, position).await;
        let risk = hedging_risk_view(Some(&position), account, market, leg.market_type, now_ns);
        let position = hedging_position_view(Some(position), market, now_ns)
            .expect("observed positions always contain an account position");
        views.push(HedgingObservedPositionView { position, risk });
    }
    views
}

fn observed_position_candidates(
    positions: Vec<AccountPosition>,
    leg: &HedgingLeg,
) -> Vec<AccountPosition> {
    let account = AccountScope {
        venue: leg.venue,
        account_id: leg.account_id.clone(),
    };
    let mut positions = positions
        .into_iter()
        .filter(|position| {
            position.key.account == account
                && position.key.market_type == leg.market_type
                && position.key.instrument == leg.instrument
        })
        .collect::<Vec<_>>();
    positions.sort_by_key(|position| match position.key.side {
        PositionSide::Long => 0,
        PositionSide::Short => 1,
        PositionSide::OneWay => 2,
    });
    positions
}

/// A read-only projection: expired observations retain provenance but never a current value.
fn hedging_risk_view(
    position: Option<&AccountPosition>,
    account: Option<&arb_domain::AccountRisk>,
    market: Option<&arb_engine_core::MarketSnapshot>,
    market_type: arb_domain::MarketType,
    now_ns: i64,
) -> HedgingRiskView {
    let position_state = if matches!(
        market_type,
        arb_domain::MarketType::Spot | arb_domain::MarketType::CrossMargin
    ) {
        "not_applicable"
    } else if let Some(position) = position {
        if position.quantity.is_zero() {
            "flat"
        } else {
            "active"
        }
    } else {
        "unavailable"
    };
    let mut metrics = if position_state == "active" {
        position.map_or_else(Vec::new, |position| position.risk_metrics.clone())
    } else {
        Vec::new()
    };
    let distance = if let Some(position) = position.filter(|_| position_state == "active") {
        if let Some(mark) =
            market.and_then(|market| market.fresh_latest(TickType::MarkPrice, now_ns))
        {
            metrics.retain(|metric| metric.kind != RiskMetricKind::MarkPrice);
            metrics.push(RiskMetric::new(
                RiskMetricKind::MarkPrice,
                Some(mark.value.value()),
                mark.time_ns.saturating_add(mark.timeliness_ns),
                "TickStore mark price",
            ));
        }
        metrics
            .iter()
            .find(|metric| metric.kind == RiskMetricKind::LiquidationPrice)
            .zip(
                metrics
                    .iter()
                    .find(|metric| metric.kind == RiskMetricKind::MarkPrice),
            )
            .and_then(|(liquidation, mark)| {
                arb_engine_core::liquidation_distance(position, liquidation, mark, now_ns)
            })
            .map(|metric| risk_metric_view(metric, now_ns))
    } else {
        None
    };
    HedgingRiskView {
        position_state,
        position_metrics: metrics
            .into_iter()
            .map(|metric| risk_metric_view(metric, now_ns))
            .collect(),
        account_metrics: account.map_or_else(Vec::new, |account| {
            account
                .risk_metrics
                .iter()
                .cloned()
                .map(|metric| risk_metric_view(metric, now_ns))
                .collect()
        }),
        liquidation_distance: distance,
    }
}

fn risk_metric_view(mut metric: RiskMetric, now_ns: i64) -> RiskMetricView {
    let status = if !arb_engine_core::risk_metric_is_fresh(&metric, now_ns) {
        "stale"
    } else if metric.value.is_none() {
        "unavailable"
    } else {
        "fresh"
    };
    if status != "fresh" {
        metric.value = None;
    }
    RiskMetricView { status, metric }
}

fn hedging_episode_summary(
    episode: arb_domain::Episode,
    long: &HedgingLeg,
    short: &HedgingLeg,
) -> Option<HedgingEpisodeSummary> {
    if &episode.long != long || &episode.short != short {
        return None;
    }
    let accounting = EpisodeAccountingWire::from(&episode);
    // 短腿使用成交时记录的 scale 归一化数量，与 Formula 的短腿价格口径一致；
    // 旧账本缺少历史 scale 时不能拿当前配置补算历史价差。
    Some(HedgingEpisodeSummary {
        accounting,
        id: episode.id,
        status: episode.status,
        open_ratio: executed_price_ratio(
            episode.long_open_notional,
            episode.long_open_quantity,
            episode.short_open_notional,
            episode.short_open_quantity,
        ),
        close_ratio: executed_price_ratio(
            episode.long_close_notional,
            episode.long_close_quantity,
            episode.short_close_notional,
            episode.short_close_quantity,
        ),
        open_spread_bps: episode.short_open_scaled_quantity.and_then(|quantity| {
            executed_spread_bps(
                episode.long_open_notional,
                episode.long_open_quantity,
                episode.short_open_notional,
                quantity,
            )
        }),
        close_spread_bps: episode.short_close_scaled_quantity.and_then(|quantity| {
            executed_spread_bps(
                episode.long_close_notional,
                episode.long_close_quantity,
                episode.short_close_notional,
                quantity,
            )
        }),
    })
}

fn executed_price_ratio(
    long_notional: Decimal,
    long_quantity: Decimal,
    short_notional: Decimal,
    short_quantity: Decimal,
) -> Option<serde_json::Value> {
    if long_quantity <= Decimal::ZERO || short_quantity <= Decimal::ZERO {
        return None;
    }
    let long = long_notional.checked_div(long_quantity)?;
    let short = short_notional.checked_div(short_quantity)?;
    long.checked_div(short).map(normalized_decimal_json)
}

fn executed_spread_bps(
    long_notional: Decimal,
    long_quantity: Decimal,
    short_notional: Decimal,
    short_quantity: Decimal,
) -> Option<serde_json::Value> {
    if long_quantity <= Decimal::ZERO || short_quantity <= Decimal::ZERO {
        return None;
    }
    let long_average = long_notional.checked_div(long_quantity)?;
    let short_average = short_notional.checked_div(short_quantity)?;
    if long_average <= Decimal::ZERO || short_average <= Decimal::ZERO {
        return None;
    }
    let numerator = short_average
        .checked_sub(long_average)?
        .checked_mul(Decimal::from(20_000u32))?;
    let denominator = long_average.checked_add(short_average)?;
    numerator
        .checked_div(denominator)
        .map(normalized_decimal_json)
}

pub(super) fn metric_view(value: FormulaMetricValue) -> serde_json::Value {
    match value {
        FormulaMetricValue::Number(value) => normalized_decimal_json(value),
        FormulaMetricValue::Null => serde_json::Value::Null,
        FormulaMetricValue::Error(reason) => json!(reason),
    }
}

pub(super) async fn get_latest_episode(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<Json<EpisodeItemView>, ApiError> {
    let episode = state
        .episode_state
        .latest_episode(&id)
        .await
        .map_err(map_episode_state_error)?;
    let item = match episode {
        Some(episode) => Some(arbitern_episode_view(&state, episode).await?),
        None => None,
    };
    Ok(Json(EpisodeItemView { item }))
}

#[allow(clippy::too_many_lines)] // Keep the complete two-leg validation and atomic persistence path visible together.
/// Defers an unknown market until the lifecycle reaches leg validation.
fn decode_leg(wire: ArbiternLegWire) -> Result<HedgingLeg, String> {
    let market = wire.market.clone();
    wire.try_into().map_err(|_| market)
}

pub(super) async fn create_hedging(
    State(state): State<ControlApiState>,
    actor: Option<Extension<AuthenticatedSession>>,
    payload: Result<Json<CreateHedgingRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "对冲")?;
    let wires = (request.long.clone(), request.short.clone());
    state
        .hedging_runtime
        .create_card(
            &state.pair_catalog,
            &state,
            actor_name(actor.as_ref()),
            request.into(),
        )
        .await
        .map_err(|error| map_card_settings_error(error, Some(&wires)))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn update_hedging(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    actor: Option<Extension<AuthenticatedSession>>,
    payload: Result<Json<UpdateHedgingRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "对冲")?;
    state
        .hedging_runtime
        .update_card(
            &state.pair_catalog,
            &state,
            &id,
            actor_name(actor.as_ref()),
            &request.into(),
        )
        .await
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn swap_hedging_legs(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    actor: Option<Extension<AuthenticatedSession>>,
) -> Result<StatusCode, ApiError> {
    state
        .hedging_runtime
        .swap_card_legs(&state.pair_catalog, &id, actor_name(actor.as_ref()))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn delete_hedging(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.hedging_runtime.delete_card(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn actor_name(actor: Option<&Extension<AuthenticatedSession>>) -> &str {
    actor.map_or("auth-disabled", |Extension(session)| session.actor)
}

impl From<CardSettingsError> for ApiError {
    fn from(error: CardSettingsError) -> Self {
        map_card_settings_error(error, None)
    }
}

fn map_card_settings_error(
    error: CardSettingsError,
    create_legs: Option<&(ArbiternLegWire, ArbiternLegWire)>,
) -> ApiError {
    match error {
        CardSettingsError::Invalid { code, message } => ApiError::bad_request(code, message),
        CardSettingsError::Missing(id) => ApiError::not_found("hedging_not_found", "对冲不存在。")
            .with_details(json!({"id": id})),
        CardSettingsError::Duplicate { message, legs } => {
            let error = ApiError::conflict("hedging_duplicate", message);
            if let Some((long, short)) = create_legs {
                error.with_details(json!({"long": long, "short": short}))
            } else if let Some(legs) = legs {
                let (long, short) = *legs;
                match (ArbiternLegWire::try_from(long), ArbiternLegWire::try_from(short)) {
                    (Ok(long), Ok(short)) => error.with_details(json!({"long": long, "short": short})),
                    (Err(error), _) | (_, Err(error)) => error,
                }
            } else {
                error
            }
        }
        CardSettingsError::DuplicateLegs => {
            let error = ApiError::bad_request(
                "hedging_combination_invalid",
                "两腿不能指向同一个账户、市场和交易品种。",
            );
            match create_legs {
                Some((long, short)) => error.with_details(
                    json!({"long": long, "short": short, "reason": "same-position-surface"}),
                ),
                None => error,
            }
        }
        CardSettingsError::PairNotFlat { long_pending, short_pending, long_quantity, short_quantity } =>
            ApiError::conflict(
                "hedging_swap_requires_flat_pair",
                "只有两腿账户状态已就绪、仓位均为 0 且没有未决订单时才能互换或更换币种、市场类型、账户。",
            ).with_details(json!({
                "long_pending": long_pending,
                "short_pending": short_pending,
                "long_quantity": long_quantity.map(normalized_decimal_json),
                "short_quantity": short_quantity.map(normalized_decimal_json),
            })),
        CardSettingsError::UnknownWireMarket(market) => ApiError::bad_request(
            "invalid_formula_evaluation",
            format!("arbitern 市场不存在：{market}。"),
        ),
        CardSettingsError::LeverageUnavailable(message) => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE, "leverage_limits_unavailable", message
        ),
        CardSettingsError::InvalidProjection => ApiError::internal(anyhow::anyhow!("card references a non-arbitern market route")),
        CardSettingsError::Storage(error) => map_control_state_error(error),
        CardSettingsError::Internal(error) => ApiError::internal(error),
        CardSettingsError::InvalidGlobalSettings => ApiError::bad_request(
            "card_settings_invalid", "总成本上限必须非负，风险阈值须在 0–100%。"
        ),
    }
}

#[async_trait::async_trait]
impl CardSettingsQueries for ControlApiState {
    async fn leverage_limits(
        &self,
        leg: &HedgingLeg,
    ) -> Result<arb_domain::LeverageLimits, CardSettingsError> {
        super::leverage_api::leverage_limits(self, leg)
            .await
            .map_err(|error| match error.status {
                StatusCode::SERVICE_UNAVAILABLE => {
                    CardSettingsError::LeverageUnavailable(error.message)
                }
                StatusCode::INTERNAL_SERVER_ERROR => CardSettingsError::InvalidProjection,
                _ => CardSettingsError::invalid(error.code, error.message),
            })
    }

    fn check_leg_projection(&self, leg: &HedgingLeg) -> Result<(), CardSettingsError> {
        ArbiternLegWire::try_from(leg.clone())
            .map(|_| ())
            .map_err(|_| CardSettingsError::InvalidProjection)
    }
}

pub(super) async fn list_adjustments(
    State(state): State<ControlApiState>,
    Query(query): Query<LegacyAdjustmentQuery>,
) -> Result<Json<AdjustmentPageView>, ApiError> {
    adjustment_page(&state, query.into_domain()?).await
}

pub(super) async fn list_hedging_adjustments(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Query(query): Query<AdjustmentCursorQuery>,
) -> Result<Json<AdjustmentPageView>, ApiError> {
    adjustment_page(&state, query.into_domain(AdjustmentScope::Hedging(id))?).await
}

pub(super) async fn list_episode_adjustments(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Query(query): Query<AdjustmentCursorQuery>,
) -> Result<Json<AdjustmentPageView>, ApiError> {
    adjustment_page(&state, query.into_domain(AdjustmentScope::Episode(id))?).await
}

pub(super) async fn adjustment_page(
    state: &ControlApiState,
    query: DomainAdjustmentQuery,
) -> Result<Json<AdjustmentPageView>, ApiError> {
    let page = state
        .control_state
        .query_adjustments(query)
        .await
        .map_err(map_control_state_error)?;
    Ok(Json(AdjustmentPageView {
        items: page.items.into_iter().map(AdjustmentView::from).collect(),
        cursor: page
            .cursor
            .map(|cursor| encode_arbitern_cursor(&AdjustmentCursorWire::from(cursor)))
            .transpose()?,
    }))
}

fn default_min_order_notional() -> Decimal {
    HedgingExecutionSettings::default().min_order_notional
}

fn default_max_order_notional() -> Decimal {
    HedgingExecutionSettings::default().max_order_notional
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // Independent card controls preserve their wire representation.
pub(super) struct CreateHedgingRequest {
    #[serde(default)]
    pub(super) card_options: arb_domain::CardOptions,
    pub(super) name: String,
    long: ArbiternLegWire,
    short: ArbiternLegWire,
    #[serde(deserialize_with = "deserialize_arbitern_decimal")]
    pub(super) max_position_notional: Decimal,
    #[serde(
        default = "default_min_order_notional",
        deserialize_with = "deserialize_arbitern_decimal"
    )]
    pub(super) min_order_notional: Decimal,
    #[serde(
        default = "default_max_order_notional",
        deserialize_with = "deserialize_arbitern_decimal"
    )]
    pub(super) max_order_notional: Decimal,
    #[serde(default, deserialize_with = "deserialize_arbitern_decimal")]
    pub(super) entry_spread_bps: Decimal,
    #[serde(default, deserialize_with = "deserialize_arbitern_decimal")]
    pub(super) exit_spread_bps: Decimal,
    #[serde(default)]
    pub(super) futures_ratio: Option<FuturesRatioConfig>,
    #[serde(default)]
    pub(super) position_ladder: Option<arb_domain::PositionLadder>,
    #[serde(default)]
    pub(super) execution_mode: TradingMode,
    // Kept solely so clients from the retired single-round API remain readable. The value is
    // deliberately ignored when building execution settings.
    #[serde(default, rename = "single_round")]
    _legacy_single_round: Option<bool>,
    #[serde(default)]
    pub(super) disable_open: bool,
    #[serde(default)]
    pub(super) disable_close: bool,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    pub(super) stop_loss: Option<Decimal>,
    #[serde(default)]
    pub(super) full_to_disable_open: bool,
    /// 单回合：一次建仓并全部平仓后自动停用。
    #[serde(default)]
    pub(super) stop_after_round: bool,
    #[serde(default)]
    pub(super) ab_first: Option<EpisodeLeg>,
    #[serde(default, deserialize_with = "deserialize_arbitern_decimal")]
    pub(super) mmr_forbid_open: Decimal,
    #[serde(default, deserialize_with = "deserialize_arbitern_decimal")]
    pub(super) mmr_force_reduce: Decimal,
    #[serde(default, deserialize_with = "deserialize_arbitern_decimal")]
    pub(super) liq_forbid_open: Decimal,
    #[serde(default, deserialize_with = "deserialize_arbitern_decimal")]
    pub(super) liq_force_reduce: Decimal,
    pub(super) enabled: bool,
    pub(super) slippage_ticks: u32,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    long_leverage: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    short_leverage: Option<Decimal>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
// Hedging 更新仅修改显示名称与可变策略字段，id/long/short/created_at 由存量记录保留。
pub(super) struct UpdateHedgingRequest {
    #[serde(default)]
    card_options: Option<arb_domain::CardOptions>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    swap_legs: bool,
    #[serde(default)]
    long: Option<ArbiternLegWire>,
    #[serde(default)]
    short: Option<ArbiternLegWire>,
    #[serde(deserialize_with = "deserialize_arbitern_decimal")]
    scale: Decimal,
    #[serde(deserialize_with = "deserialize_arbitern_decimal")]
    quantity: Decimal,
    status: HedgingStatus,
    strategy: String,
    #[serde(deserialize_with = "deserialize_arbitern_decimal_options")]
    params: Vec<Option<Decimal>>,
    // Omission keeps the current ladder; explicit null disables it.
    #[serde(default, deserialize_with = "deserialize_nullable_update")]
    #[allow(clippy::option_option)] // Omitted preserves; null clears; an object replaces.
    position_ladder: Option<Option<arb_domain::PositionLadder>>,
    #[serde(default)]
    execution_mode: Option<TradingMode>,
    // Legacy clients may still send this field; it no longer changes runtime behavior.
    #[serde(default, rename = "single_round")]
    _legacy_single_round: Option<bool>,
    #[serde(default)]
    disable_open: Option<bool>,
    #[serde(default)]
    disable_close: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal_update")]
    #[allow(clippy::option_option)] // Omitted preserves; null clears.
    stop_loss: Option<Option<Decimal>>,
    #[serde(default)]
    full_to_disable_open: Option<bool>,
    #[serde(default)]
    stop_after_round: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_nullable_update")]
    #[allow(clippy::option_option)] // Omitted preserves; null clears.
    ab_first: Option<Option<EpisodeLeg>>,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    mmr_forbid_open: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    mmr_force_reduce: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    liq_forbid_open: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    liq_force_reduce: Option<Decimal>,
    #[serde(deserialize_with = "deserialize_arbitern_decimal")]
    max_position_notional: Decimal,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    min_order_notional: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    max_order_notional: Option<Decimal>,
    slippage_ticks: u32,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    long_leverage: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    short_leverage: Option<Decimal>,
}

impl From<CreateHedgingRequest> for CreateCardSettings {
    fn from(request: CreateHedgingRequest) -> Self {
        Self {
            card_options: request.card_options,
            name: request.name,
            long: decode_leg(request.long),
            short: decode_leg(request.short),
            max_position_notional: request.max_position_notional,
            min_order_notional: request.min_order_notional,
            max_order_notional: request.max_order_notional,
            entry_spread_bps: request.entry_spread_bps,
            exit_spread_bps: request.exit_spread_bps,
            futures_ratio: request.futures_ratio,
            position_ladder: request.position_ladder,
            execution_mode: request.execution_mode,
            disable_open: request.disable_open,
            disable_close: request.disable_close,
            stop_loss: request.stop_loss,
            full_to_disable_open: request.full_to_disable_open,
            stop_after_round: request.stop_after_round,
            ab_first: request.ab_first,
            mmr_forbid_open: request.mmr_forbid_open,
            mmr_force_reduce: request.mmr_force_reduce,
            liq_forbid_open: request.liq_forbid_open,
            liq_force_reduce: request.liq_force_reduce,
            enabled: request.enabled,
            slippage_ticks: request.slippage_ticks,
            long_leverage: request.long_leverage,
            short_leverage: request.short_leverage,
        }
    }
}

impl From<UpdateHedgingRequest> for UpdateCardSettings {
    fn from(request: UpdateHedgingRequest) -> Self {
        Self {
            card_options: request.card_options,
            name: request.name,
            swap_legs: request.swap_legs,
            long: request.long.map(decode_leg),
            short: request.short.map(decode_leg),
            scale: request.scale,
            quantity: request.quantity,
            status: request.status,
            strategy: request.strategy,
            params: request.params,
            position_ladder: request.position_ladder,
            execution_mode: request.execution_mode,
            disable_open: request.disable_open,
            disable_close: request.disable_close,
            stop_loss: request.stop_loss,
            full_to_disable_open: request.full_to_disable_open,
            stop_after_round: request.stop_after_round,
            ab_first: request.ab_first,
            mmr_forbid_open: request.mmr_forbid_open,
            mmr_force_reduce: request.mmr_force_reduce,
            liq_forbid_open: request.liq_forbid_open,
            liq_force_reduce: request.liq_force_reduce,
            max_position_notional: request.max_position_notional,
            min_order_notional: request.min_order_notional,
            max_order_notional: request.max_order_notional,
            slippage_ticks: request.slippage_ticks,
            long_leverage: request.long_leverage,
            short_leverage: request.short_leverage,
        }
    }
}

#[allow(clippy::option_option)] // Preserve all three PATCH states without another wire type.
fn deserialize_nullable_update<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[allow(clippy::option_option)] // Omitted preserves; null clears; numbers and strings are accepted.
fn deserialize_optional_decimal_update<'de, D>(
    deserializer: D,
) -> Result<Option<Option<Decimal>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_arbitern_optional_decimal(deserializer).map(Some)
}

#[derive(Debug, Serialize)]
pub(super) struct HedgingViewPage {
    items: Vec<HedgingReadView>,
    cursor: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HedgingCursorWire {
    pub(super) created_at: i64,
    pub(super) id: String,
}

impl From<HedgingCursor> for HedgingCursorWire {
    fn from(cursor: HedgingCursor) -> Self {
        Self {
            created_at: arbitern_nanoseconds_to_milliseconds(cursor.created_at_ns),
            id: cursor.id,
        }
    }
}

impl TryFrom<HedgingCursorWire> for HedgingCursor {
    type Error = ApiError;

    fn try_from(cursor: HedgingCursorWire) -> Result<Self, Self::Error> {
        Ok(Self {
            created_at_ns: arbitern_milliseconds_to_nanoseconds(cursor.created_at, "createdAt")?,
            id: cursor.id,
        })
    }
}

#[derive(Debug, Serialize)]
pub(super) struct HedgingGetResponse {
    item: Option<HedgingReadView>,
}

#[derive(Debug, Serialize)]
pub(super) struct HedgingReadView {
    runtime_state: serde_json::Value,
    futures_ratio: Option<FuturesRatioReadView>,
    name: String,
    execution_diagnostic: Option<arb_engine_core::hedging_runtime::HedgingExecutionDiagnostic>,
    hedging: ArbiternHedgingWire,
    execution: HedgingExecutionView,
    episode_count: u64,
    latest_episode: Option<HedgingEpisodeSummary>,
    long: HedgingSideView,
    short: HedgingSideView,
    metrics: Vec<serde_json::Value>,
}

#[derive(Debug, Serialize)]
struct FuturesRatioReadView {
    open_ratio: Option<serde_json::Value>,
    close_ratio: Option<serde_json::Value>,
    open_spread_bps: Option<serde_json::Value>,
    close_spread_bps: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub(super) struct HedgingEpisodeSummary {
    accounting: EpisodeAccountingWire,
    open_ratio: Option<serde_json::Value>,
    close_ratio: Option<serde_json::Value>,
    id: String,
    status: arb_domain::EpisodeStatus,
    open_spread_bps: Option<serde_json::Value>,
    close_spread_bps: Option<serde_json::Value>,
}

// 与持久化的执行设置一一对应的独立卡片开关。
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Serialize)]
pub(super) struct HedgingExecutionView {
    card_options: arb_domain::CardOptions,
    disable_open: bool,
    disable_close: bool,
    stop_loss: Option<serde_json::Value>,
    full_to_disable_open: bool,
    stop_after_round: bool,
    ab_first: Option<EpisodeLeg>,
    mode: TradingMode,
    max_position_notional: Option<serde_json::Value>,
    min_order_notional: serde_json::Value,
    max_order_notional: serde_json::Value,
    slippage_ticks: u32,
    long_leverage: Option<serde_json::Value>,
    short_leverage: Option<serde_json::Value>,
    mmr_forbid_open: serde_json::Value,
    mmr_force_reduce: serde_json::Value,
    liq_forbid_open: serde_json::Value,
    liq_force_reduce: serde_json::Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ArbiternHedgingWire {
    pub(super) id: String,
    pub(super) long: ArbiternLegWire,
    pub(super) short: ArbiternLegWire,
    pub(super) scale: serde_json::Value,
    pub(super) quantity: serde_json::Value,
    pub(super) status: HedgingStatus,
    pub(super) strategy: String,
    pub(super) params: Vec<Option<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) position_ladder: Option<arb_domain::PositionLadder>,
    pub(super) created_at: i64,
}

impl TryFrom<Hedging> for ArbiternHedgingWire {
    type Error = ApiError;

    fn try_from(hedging: Hedging) -> Result<Self, Self::Error> {
        Ok(Self {
            id: hedging.id,
            long: hedging.long.try_into()?,
            short: hedging.short.try_into()?,
            scale: normalized_decimal_json(hedging.scale),
            quantity: normalized_decimal_json(hedging.quantity),
            status: hedging.status,
            strategy: hedging.strategy,
            params: hedging
                .params
                .into_iter()
                .map(|value| value.map(normalized_decimal_json))
                .collect(),
            position_ladder: hedging.position_ladder,
            created_at: arbitern_nanoseconds_to_milliseconds(hedging.created_at_ns),
        })
    }
}

#[derive(Debug, Serialize)]
pub(super) struct HedgingSideView {
    leg: ArbiternLegWire,
    pair: Option<ArbiternPairView>,
    position: Option<HedgingPositionView>,
    risk: HedgingRiskView,
    #[serde(rename = "observedPositions")]
    observed_positions: Vec<HedgingObservedPositionView>,
    allocation: Option<HedgingAllocationView>,
}

#[derive(Debug, Serialize)]
struct HedgingObservedPositionView {
    position: HedgingPositionView,
    risk: HedgingRiskView,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HedgingRiskView {
    position_state: &'static str,
    position_metrics: Vec<RiskMetricView>,
    account_metrics: Vec<RiskMetricView>,
    liquidation_distance: Option<RiskMetricView>,
}

#[derive(Debug, Serialize)]
struct RiskMetricView {
    status: &'static str,
    #[serde(flatten)]
    metric: RiskMetric,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HedgingPositionView {
    pair: String,
    direction: Option<OrderSide>,
    quantity: serde_json::Value,
    entry_price: Option<serde_json::Value>,
    valuation_price: Option<serde_json::Value>,
    valuation_source: Option<&'static str>,
    price_change_rate: Option<serde_json::Value>,
    unrealized_pnl: Option<serde_json::Value>,
    liq_price: Option<serde_json::Value>,
    notional: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LegacyAdjustmentQuery {
    hedging: Option<String>,
    episode: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
}

impl LegacyAdjustmentQuery {
    pub(super) fn into_domain(self) -> Result<DomainAdjustmentQuery, ApiError> {
        let scope = match (self.hedging, self.episode) {
            (Some(id), None) => AdjustmentScope::Hedging(id),
            (None, Some(id)) => AdjustmentScope::Episode(id),
            _ => {
                return Err(ApiError::bad_request(
                    "invalid_adjustment_query",
                    "必须且只能提供 hedging 或 episode。",
                ));
            }
        };
        AdjustmentCursorQuery {
            cursor: self.cursor,
            limit: self.limit,
        }
        .into_domain(scope)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AdjustmentCursorQuery {
    pub(super) cursor: Option<String>,
    pub(super) limit: Option<usize>,
}

impl AdjustmentCursorQuery {
    pub(super) fn into_domain(
        self,
        scope: AdjustmentScope,
    ) -> Result<DomainAdjustmentQuery, ApiError> {
        let cursor = decode_arbitern_cursor::<AdjustmentCursorWire>(self.cursor, "Adjustment")?
            .map(AdjustmentCursor::try_from)
            .transpose()?;
        let query = DomainAdjustmentQuery {
            scope,
            cursor,
            limit: self.limit.unwrap_or(20),
        };
        if !query.is_valid() {
            return Err(ApiError::bad_request(
                "invalid_adjustment_query",
                "Adjustment 范围、游标或分页大小无效。",
            ));
        }
        Ok(query)
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct AdjustmentCursorWire {
    pub(super) timestamp: i64,
    pub(super) id: String,
}

impl From<AdjustmentCursor> for AdjustmentCursorWire {
    fn from(cursor: AdjustmentCursor) -> Self {
        Self {
            timestamp: arbitern_nanoseconds_to_milliseconds(cursor.timestamp_ns),
            id: cursor.id,
        }
    }
}

impl TryFrom<AdjustmentCursorWire> for AdjustmentCursor {
    type Error = ApiError;

    fn try_from(cursor: AdjustmentCursorWire) -> Result<Self, Self::Error> {
        Ok(Self {
            timestamp_ns: arbitern_milliseconds_to_nanoseconds(cursor.timestamp, "timestamp")?,
            id: cursor.id,
        })
    }
}

#[derive(Debug, Serialize)]
pub(super) struct AdjustmentPageView {
    items: Vec<AdjustmentView>,
    cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct AdjustmentView {
    pub(super) id: String,
    pub(super) hedging: String,
    pub(super) strategy: Option<String>,
    pub(super) expression: String,
    pub(super) notional: serde_json::Value,
    pub(super) quantity: serde_json::Value,
    pub(super) timestamp: i64,
}

impl From<arb_domain::Adjustment> for AdjustmentView {
    fn from(adjustment: arb_domain::Adjustment) -> Self {
        Self {
            id: adjustment.id,
            hedging: adjustment.hedging,
            strategy: adjustment.strategy,
            expression: adjustment.expression,
            notional: normalized_decimal_json(adjustment.notional),
            quantity: normalized_decimal_json(adjustment.quantity),
            timestamp: arbitern_nanoseconds_to_milliseconds(adjustment.timestamp_ns),
        }
    }
}

#[cfg(test)]
pub(super) fn validate_notional_execution(
    settings: arb_domain::HedgingNotionalExecutionSettings,
) -> Result<(), ApiError> {
    arb_engine_core::hedging_runtime::card_commands::settings::validate_notional_execution(settings)
        .map_err(ApiError::from)
}

#[cfg(test)]
pub(super) fn validate_hedging_leg(leg: &HedgingLeg) -> Result<(), ApiError> {
    arb_engine_core::hedging_runtime::card_commands::settings::validate_hedging_leg(leg)
        .map_err(ApiError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{SPREAD_THRESHOLD_POSITION_STRATEGY_ID, StoredHedging};
    use arb_engine_core::hedging_runtime::card_commands::settings::configured_leverage;
    use arb_engine_core::hedging_runtime::card_commands::settings::resolve_update_legs;
    use arb_engine_core::hedging_runtime::card_commands::settings::update_execution_settings;
    use arb_engine_core::hedging_runtime::card_commands::settings::{
        apply_hedging_update, existing_or_default_leverage,
    };

    #[test]
    fn position_ladder_json_create_and_read_preserve_decimal_strings() {
        let payload = json!({
            "name": "精确阶梯",
            "long": {"market": "binance-futures", "pair": "BTCUSDT", "account": "main"},
            "short": {"market": "okx-futures", "pair": "BTC-USDT-SWAP", "account": "okx-main"},
            "max_position_notional": "1000",
            "entry_spread_bps": "100",
            "exit_spread_bps": "80",
            "position_ladder": {
                "open": [{"threshold": "0.000000000000000123", "target_notional": "1000.000000000000000001"}],
                "close": [{"threshold": "0.000000000000000045", "target_notional": "0.000000000000000001"}]
            },
            "execution_mode": "boost",
            "single_round": true,
            "enabled": false,
            "slippage_ticks": 5
        });
        let request: CreateHedgingRequest = serde_json::from_value(payload).unwrap();
        assert_eq!(request.execution_mode, TradingMode::Boost);
        assert_eq!(request.min_order_notional, Decimal::from(12_u32));
        assert_eq!(request.max_order_notional, Decimal::from(100_u32));
        let ladder = request.position_ladder.clone().unwrap();
        assert_eq!(ladder.open[0].threshold.to_string(), "0.000000000000000123");
        assert_eq!(
            ladder.open[0].target_notional.to_string(),
            "1000.000000000000000001"
        );
        assert_eq!(
            ladder.close[0].threshold.to_string(),
            "0.000000000000000045"
        );

        let hedging = Hedging {
            id: "precise-ladder".into(),
            long: HedgingLeg {
                venue: arb_domain::Venue::Binance,
                market_type: arb_domain::MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                account_id: "main".into(),
            },
            short: HedgingLeg {
                venue: arb_domain::Venue::Okx,
                market_type: arb_domain::MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
                account_id: "okx-main".into(),
            },
            scale: Decimal::ONE,
            quantity: Decimal::ZERO,
            status: HedgingStatus::Disabled,
            strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
            params: vec![
                Some(Decimal::from(1000)),
                Some(Decimal::from(100)),
                Some(Decimal::from(80)),
            ],
            position_ladder: Some(ladder),
            created_at_ns: 1,
        };
        let value = serde_json::to_value(ArbiternHedgingWire::try_from(hedging).unwrap()).unwrap();
        assert_eq!(
            value["positionLadder"]["open"][0]["threshold"],
            "0.000000000000000123"
        );
        assert_eq!(
            value["positionLadder"]["open"][0]["target_notional"],
            "1000.000000000000000001"
        );
    }

    #[test]
    fn position_ladder_update_json_omitted_preserves_null_clears_and_value_replaces() {
        let base = json!({
            "scale": "1",
            "quantity": "0",
            "status": "disabled",
            "strategy": SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            "params": ["1000", "100", "80"],
            "max_position_notional": "1000",
            "slippage_ticks": 5
        });
        let original = arb_domain::PositionLadder {
            open: vec![arb_domain::PositionLadderStep {
                threshold: Decimal::from(100),
                target_notional: Decimal::from(200),
            }],
            close: Vec::new(),
        };
        let current = Hedging {
            id: "ladder-update".into(),
            long: HedgingLeg {
                venue: arb_domain::Venue::Binance,
                market_type: arb_domain::MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                account_id: "main".into(),
            },
            short: HedgingLeg {
                venue: arb_domain::Venue::Okx,
                market_type: arb_domain::MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
                account_id: "okx-main".into(),
            },
            scale: Decimal::ONE,
            quantity: Decimal::ZERO,
            status: HedgingStatus::Disabled,
            strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
            params: vec![
                Some(Decimal::from(1000)),
                Some(Decimal::from(100)),
                Some(Decimal::from(80)),
            ],
            position_ladder: Some(original.clone()),
            created_at_ns: 1,
        };
        let omitted: UpdateHedgingRequest = serde_json::from_value(base.clone()).unwrap();
        assert!(omitted.position_ladder.is_none());
        assert!(omitted.ab_first.is_none());
        assert!(omitted.stop_loss.is_none());
        assert_eq!(
            apply_hedging_update(&current, &omitted.into(), &current.long, &current.short)
                .position_ladder,
            Some(original.clone())
        );

        let mut null_payload = base.clone();
        null_payload["position_ladder"] = serde_json::Value::Null;
        null_payload["ab_first"] = serde_json::Value::Null;
        null_payload["stop_loss"] = serde_json::Value::Null;
        let cleared: UpdateHedgingRequest = serde_json::from_value(null_payload).unwrap();
        assert_eq!(cleared.position_ladder, Some(None));
        assert_eq!(cleared.ab_first, Some(None));
        assert_eq!(cleared.stop_loss, Some(None));
        assert_eq!(
            apply_hedging_update(&current, &cleared.into(), &current.long, &current.short)
                .position_ladder,
            None
        );

        let replacement = arb_domain::PositionLadder {
            open: vec![arb_domain::PositionLadderStep {
                threshold: Decimal::from(200),
                target_notional: Decimal::from(300),
            }],
            close: vec![arb_domain::PositionLadderStep {
                threshold: Decimal::from(50),
                target_notional: Decimal::ZERO,
            }],
        };
        let mut replacement_payload = base;
        replacement_payload["position_ladder"] = serde_json::to_value(&replacement).unwrap();
        let replaced: UpdateHedgingRequest = serde_json::from_value(replacement_payload).unwrap();
        assert_eq!(replaced.position_ladder, Some(Some(replacement.clone())));
        assert_eq!(
            apply_hedging_update(&current, &replaced.into(), &current.long, &current.short)
                .position_ladder,
            Some(replacement)
        );
    }

    #[test]
    fn hedging_read_view_keeps_display_name_separate_from_stable_id() {
        let view = HedgingReadView {
            futures_ratio: None,
            name: "BTC 跨市场".into(),
            runtime_state: serde_json::Value::Null,
            execution_diagnostic: None,
            hedging: ArbiternHedgingWire {
                id: "7c8209cf-6d8f-4dd6-ab27-122f5c8301ba".into(),
                long: ArbiternLegWire {
                    market: "binance-futures".into(),
                    pair: "BTCUSDT".into(),
                    account: "main".into(),
                },
                short: ArbiternLegWire {
                    market: "okx-futures".into(),
                    pair: "BTC-USDT-SWAP".into(),
                    account: "okx-main".into(),
                },
                scale: json!(1),
                quantity: json!(0),
                status: HedgingStatus::Disabled,
                strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
                params: vec![Some(json!(1_000)), Some(json!(100)), Some(json!(80))],
                position_ladder: None,
                created_at: 1_700_000_000_123,
            },
            execution: HedgingExecutionView {
                card_options: arb_domain::CardOptions::default(),
                disable_open: false,
                disable_close: false,
                stop_loss: None,
                full_to_disable_open: false,
                stop_after_round: false,
                ab_first: None,
                mode: TradingMode::Standard,
                max_position_notional: Some(json!(1_000)),
                min_order_notional: json!(12),
                max_order_notional: json!(30),
                slippage_ticks: 5,
                long_leverage: Some(json!(1)),
                short_leverage: Some(json!(10)),
                mmr_forbid_open: json!(0),
                mmr_force_reduce: json!(0),
                liq_forbid_open: json!(0),
                liq_force_reduce: json!(0),
            },
            episode_count: 0,
            latest_episode: None,
            long: HedgingSideView {
                leg: ArbiternLegWire {
                    market: "binance-futures".into(),
                    pair: "BTCUSDT".into(),
                    account: "main".into(),
                },
                pair: None,
                position: None,
                risk: hedging_risk_view(None, None, None, arb_domain::MarketType::UsdmFutures, 1),
                observed_positions: Vec::new(),
                allocation: None,
            },
            short: HedgingSideView {
                leg: ArbiternLegWire {
                    market: "okx-futures".into(),
                    pair: "BTC-USDT-SWAP".into(),
                    account: "okx-main".into(),
                },
                pair: None,
                position: None,
                risk: hedging_risk_view(None, None, None, arb_domain::MarketType::UsdmFutures, 1),
                observed_positions: Vec::new(),
                allocation: None,
            },
            metrics: Vec::new(),
        };

        let value = serde_json::to_value(view).unwrap();
        assert_eq!(value["name"], "BTC 跨市场");
        assert_eq!(value["execution"]["mode"], "standard");
        assert_eq!(value["execution"]["min_order_notional"], json!(12));
        assert_eq!(value["execution"]["max_order_notional"], json!(30));
        assert_eq!(value["episode_count"], 0);
        assert_eq!(
            value["hedging"]["id"],
            "7c8209cf-6d8f-4dd6-ab27-122f5c8301ba"
        );
        assert_eq!(value["long"]["observedPositions"], json!([]));
    }

    #[test]
    fn hedging_update_name_is_mutable_but_optional_for_compatible_clients() {
        let payload = json!({
            "scale": "1",
            "quantity": "0",
            "status": "disabled",
            "strategy": SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            "params": ["1000", "100", "80"],
            "max_position_notional": "1000",
            "slippage_ticks": 5
        });
        let compatible: UpdateHedgingRequest = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(compatible.name, None);
        assert_eq!(compatible.execution_mode, None);
        assert!(!compatible.swap_legs);
        assert!(compatible.long.is_none());
        assert!(compatible.short.is_none());
        assert!(compatible.min_order_notional.is_none());
        assert!(compatible.max_order_notional.is_none());

        let mut renamed = payload.clone();
        renamed["name"] = json!("新的策略名称");
        renamed["swap_legs"] = json!(true);
        renamed["execution_mode"] = json!("slow");
        let renamed: UpdateHedgingRequest = serde_json::from_value(renamed).unwrap();
        assert_eq!(renamed.name.as_deref(), Some("新的策略名称"));
        assert_eq!(renamed.execution_mode, Some(TradingMode::Slow));
        assert!(renamed.swap_legs);
        let mut invalid = payload;
        invalid["execution_mode"] = json!("turbo");
        assert!(serde_json::from_value::<UpdateHedgingRequest>(invalid).is_err());
    }

    #[test]
    fn hedging_update_resolves_explicit_coin_and_market_type_changes() {
        let current = Hedging {
            id: "stable-id".into(),
            long: HedgingLeg {
                venue: super::super::Venue::Bybit,
                market_type: super::super::MarketType::Futures,
                instrument: "BTCUSDT".into(),
                account_id: "bybit".into(),
            },
            short: HedgingLeg {
                venue: super::super::Venue::Bitget,
                market_type: super::super::MarketType::Futures,
                instrument: "BTCUSDT".into(),
                account_id: "bitget".into(),
            },
            scale: Decimal::ONE,
            quantity: Decimal::from(12),
            status: HedgingStatus::Running,
            strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
            params: vec![Some(Decimal::from(100))],
            position_ladder: None,
            created_at_ns: 123,
        };
        let request: UpdateHedgingRequest = serde_json::from_value(json!({
            "long": {"market": "bybit-spot", "pair": "ETHUSDT", "account": "bybit"},
            "short": {"market": "bitget-futures", "pair": "ETHUSDT", "account": "bitget"},
            "scale": "1",
            "quantity": "12",
            "status": "running",
            "strategy": SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            "params": ["100"],
            "max_position_notional": "100",
            "slippage_ticks": 5
        }))
        .unwrap();

        let (long, short) = resolve_update_legs(&current, &request.clone().into()).unwrap();
        assert_eq!(long.market_type, super::super::MarketType::Spot);
        assert_eq!(long.instrument, "ETHUSDT");
        assert_eq!(short.instrument, "ETHUSDT");
        assert_ne!(long, current.long);
        assert_ne!(short, current.short);
    }

    #[test]
    fn hedging_update_rejects_partial_ambiguous_unsupported_and_duplicate_legs() {
        let current = Hedging {
            id: "stable-id".into(),
            long: HedgingLeg {
                venue: super::super::Venue::Bybit,
                market_type: super::super::MarketType::Futures,
                instrument: "BTCUSDT".into(),
                account_id: "bybit".into(),
            },
            short: HedgingLeg {
                venue: super::super::Venue::Bitget,
                market_type: super::super::MarketType::Futures,
                instrument: "BTCUSDT".into(),
                account_id: "bitget".into(),
            },
            scale: Decimal::ONE,
            quantity: Decimal::ZERO,
            status: HedgingStatus::Disabled,
            strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
            params: Vec::new(),
            position_ladder: None,
            created_at_ns: 123,
        };
        let base = json!({
            "scale": "1",
            "quantity": "0",
            "status": "disabled",
            "strategy": SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            "params": [],
            "max_position_notional": "10",
            "slippage_ticks": 5
        });
        let mut partial = base.clone();
        partial["long"] = json!({"market": "bybit-futures", "pair": "ETHUSDT", "account": "bybit"});
        let request: UpdateHedgingRequest = serde_json::from_value(partial).unwrap();
        assert_eq!(
            resolve_update_legs(&current, &request.clone().into())
                .map_err(ApiError::from)
                .unwrap_err()
                .code,
            "hedging_legs_incomplete"
        );

        let mut ambiguous = base.clone();
        ambiguous["swap_legs"] = json!(true);
        ambiguous["long"] =
            json!({"market": "bybit-futures", "pair": "ETHUSDT", "account": "bybit"});
        ambiguous["short"] =
            json!({"market": "bitget-futures", "pair": "ETHUSDT", "account": "bitget"});
        let request: UpdateHedgingRequest = serde_json::from_value(ambiguous).unwrap();
        assert_eq!(
            resolve_update_legs(&current, &request.clone().into())
                .map_err(ApiError::from)
                .unwrap_err()
                .code,
            "hedging_legs_ambiguous"
        );

        let mut unsupported = base.clone();
        unsupported["long"] =
            json!({"market": "not-a-market", "pair": "ETHUSDT", "account": "bybit"});
        unsupported["short"] =
            json!({"market": "bitget-futures", "pair": "ETHUSDT", "account": "bitget"});
        let request: UpdateHedgingRequest = serde_json::from_value(unsupported).unwrap();
        assert_eq!(
            resolve_update_legs(&current, &request.clone().into())
                .map_err(ApiError::from)
                .unwrap_err()
                .code,
            "invalid_formula_evaluation"
        );

        let mut duplicate = base;
        duplicate["long"] =
            json!({"market": "bybit-futures", "pair": "ETHUSDT", "account": "bybit"});
        duplicate["short"] = duplicate["long"].clone();
        let request: UpdateHedgingRequest = serde_json::from_value(duplicate).unwrap();
        assert_eq!(
            resolve_update_legs(&current, &request.clone().into())
                .map_err(ApiError::from)
                .unwrap_err()
                .code,
            "hedging_combination_invalid"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn hedging_form_update_swaps_legs_and_other_fields_as_one_candidate() {
        let current = Hedging {
            id: "stable-id".into(),
            long: HedgingLeg {
                venue: super::super::Venue::Bybit,
                market_type: super::super::MarketType::Futures,
                instrument: "TUSDT".into(),
                account_id: "bybit".into(),
            },
            short: HedgingLeg {
                venue: super::super::Venue::Bitget,
                market_type: super::super::MarketType::Futures,
                instrument: "TUSDT".into(),
                account_id: "bitget".into(),
            },
            scale: Decimal::ONE,
            quantity: Decimal::TEN,
            status: HedgingStatus::Running,
            strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
            params: vec![Some(Decimal::from(20)), Some(Decimal::from(247))],
            position_ladder: None,
            created_at_ns: 1,
        };
        let request: UpdateHedgingRequest = serde_json::from_value(json!({
            "name": "T 双所期货对冲",
            "swap_legs": true,
            "scale": "1",
            "quantity": "10",
            "status": "disabled",
            "strategy": SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            "params": ["30", "300", "100"],
            "max_position_notional": "30",
            "slippage_ticks": 5
        }))
        .unwrap();

        let (candidate_long, candidate_short) =
            resolve_update_legs(&current, &request.clone().into()).unwrap();
        let next = apply_hedging_update(
            &current,
            &request.clone().into(),
            &candidate_long,
            &candidate_short,
        );

        assert_eq!(next.id, current.id);
        assert_eq!(next.long, current.short);
        assert_eq!(next.short, current.long);
        assert_eq!(next.quantity, Decimal::ZERO);
        assert_eq!(next.status, HedgingStatus::Disabled);
        assert_eq!(next.params, request.params);

        let record = HedgingRecord {
            state: StoredHedging {
                hedging: current,
                display_name: "pair".into(),
                keyword: String::new(),
                written_notional: None,
            },
            execution: HedgingExecutionSettings {
                mode: TradingMode::Boost,
                long_leverage: Some(Decimal::from(3)),
                short_leverage: Some(Decimal::from(7)),
                ..HedgingExecutionSettings::default()
            },
        };
        let mut new_contract = record.state.hedging.long.clone();
        new_contract.instrument = "ETHUSDT".into();
        assert_eq!(
            existing_or_default_leverage(&record, &new_contract),
            Some(Decimal::ONE)
        );
        let mut new_spot = new_contract.clone();
        new_spot.market_type = super::super::MarketType::Spot;
        assert_eq!(existing_or_default_leverage(&record, &new_spot), None);
        let rebound = update_execution_settings(
            &request.clone().into(),
            &record,
            &new_contract,
            &record.state.hedging.short,
        )
        .unwrap();
        assert_eq!(rebound.mode, TradingMode::Boost);
        assert_eq!(rebound.min_order_notional, Decimal::from(12_u32));
        assert_eq!(rebound.max_order_notional, Decimal::from(100_u32));
        assert_eq!(rebound.long_leverage, Some(Decimal::ONE));
        assert_eq!(rebound.short_leverage, Some(Decimal::from(7)));
        // An old swap client omitting preferences carries them with the market/account.
        let swapped = update_execution_settings(
            &request.clone().into(),
            &record,
            &record.state.hedging.short,
            &record.state.hedging.long,
        )
        .unwrap();
        assert_eq!(swapped.mode, TradingMode::Boost);
        assert_eq!(swapped.long_leverage, Some(Decimal::from(7)));
        assert_eq!(swapped.short_leverage, Some(Decimal::from(3)));
        let mut request = request;
        // Explicit values already describe the post-swap form; do not swap them twice.
        request.long_leverage = Some(Decimal::ONE);
        request.short_leverage = Some(Decimal::TEN);
        request.execution_mode = Some(TradingMode::Slow);
        let explicit = update_execution_settings(
            &request.clone().into(),
            &record,
            &record.state.hedging.short,
            &record.state.hedging.long,
        )
        .unwrap();
        assert_eq!(explicit.mode, TradingMode::Slow);
        assert_eq!(explicit.long_leverage, Some(Decimal::ONE));
        assert_eq!(explicit.short_leverage, Some(Decimal::TEN));
        request.swap_legs = false;
        request.long_leverage = None;
        request.short_leverage = None;
        request.execution_mode = None;
        let status_only = update_execution_settings(
            &request.clone().into(),
            &record,
            &record.state.hedging.long,
            &record.state.hedging.short,
        )
        .unwrap();
        assert_eq!(status_only.mode, TradingMode::Boost);
        assert_eq!(status_only.long_leverage, record.execution.long_leverage);
        assert_eq!(status_only.short_leverage, record.execution.short_leverage);
        assert_eq!(
            configured_leverage(&record.state.hedging.long, None, Some(Decimal::ONE)).unwrap(),
            Some(Decimal::ONE)
        );
        assert_eq!(
            configured_leverage(&record.state.hedging.long, None, None).unwrap(),
            None
        );
        let mut spot = record.state.hedging.long.clone();
        spot.market_type = super::super::MarketType::Spot;
        assert_eq!(
            configured_leverage(&spot, None, Some(Decimal::ONE)).unwrap(),
            None
        );
        for leverage in [Decimal::ONE, Decimal::TEN] {
            assert_eq!(
                configured_leverage(&spot, Some(leverage), Some(Decimal::ONE))
                    .map_err(ApiError::from)
                    .unwrap_err()
                    .code,
                "leverage_unsupported"
            );
        }
        request.long_leverage = Some(Decimal::ZERO);
        assert!(
            update_execution_settings(
                &request.clone().into(),
                &record,
                &record.state.hedging.long,
                &record.state.hedging.short,
            )
            .is_err()
        );
    }

    #[test]
    fn explicit_rebind_resets_target_and_preserves_identity_metadata() {
        let current = Hedging {
            id: "stable-id".into(),
            long: HedgingLeg {
                venue: super::super::Venue::Bybit,
                market_type: super::super::MarketType::Futures,
                instrument: "BTCUSDT".into(),
                account_id: "bybit".into(),
            },
            short: HedgingLeg {
                venue: super::super::Venue::Bitget,
                market_type: super::super::MarketType::Futures,
                instrument: "BTCUSDT".into(),
                account_id: "bitget".into(),
            },
            scale: Decimal::ONE,
            quantity: Decimal::from(42),
            status: HedgingStatus::Running,
            strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
            params: vec![Some(Decimal::from(100))],
            position_ladder: None,
            created_at_ns: 987,
        };
        let request: UpdateHedgingRequest = serde_json::from_value(json!({
            "long": {"market": "bybit-futures", "pair": "ETHUSDT", "account": "bybit"},
            "short": {"market": "bitget-futures", "pair": "BTCUSDT", "account": "bitget"},
            "scale": "1",
            "quantity": "42",
            "status": "running",
            "strategy": SPREAD_THRESHOLD_POSITION_STRATEGY_ID,
            "params": ["100"],
            "max_position_notional": "100",
            "slippage_ticks": 5
        }))
        .unwrap();
        let (long, short) = resolve_update_legs(&current, &request.clone().into()).unwrap();
        let next = apply_hedging_update(&current, &request.clone().into(), &long, &short);

        assert_eq!(next.id, current.id);
        assert_eq!(next.created_at_ns, current.created_at_ns);
        assert_eq!(next.quantity, Decimal::ZERO);
        assert_eq!(next.long.instrument, "ETHUSDT");
        assert_eq!(next.short.instrument, "BTCUSDT");
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn hedging_position_view_keeps_latest_valuation_and_falls_back_only_when_missing() {
        let store = arb_engine_core::TickStore::new();
        let pair_id = arb_domain::PairId(7);
        store
            .reset(std::collections::HashSet::from([pair_id]))
            .await;
        store
            .apply(
                arb_domain::MarketFrame::new(
                    pair_id,
                    None,
                    1_000,
                    0,
                    [(TickType::LastPrice, Decimal::from(110))],
                )
                .unwrap(),
            )
            .await;
        let snapshot = store.market_snapshot(pair_id).await.unwrap();
        let position = AccountPosition {
            key: arb_domain::PositionKey {
                account: AccountScope {
                    venue: super::super::Venue::Binance,
                    account_id: "test".into(),
                },
                market_type: super::super::MarketType::Futures,
                instrument: "BTCUSDT".into(),
                side: PositionSide::Long,
            },
            risk_metrics: Vec::new(),
            net_side: None,
            quantity: Decimal::from(2),
            entry_price: Some(Decimal::from(100)),
            liquidation_price: None,
            leverage: None,
            source_version: None,
            observed_at_ns: 1_000,
            source: "test".into(),
        };

        let fresh = hedging_position_view(Some(position.clone()), Some(&snapshot), 1_000).unwrap();
        assert_eq!(fresh.direction, Some(OrderSide::Buy));
        assert_eq!(serde_json::to_value(&fresh).unwrap()["direction"], "buy");
        assert_eq!(fresh.entry_price, Some(json!(100)));
        assert_eq!(fresh.valuation_price, Some(json!(110)));
        assert_eq!(fresh.valuation_source, Some("last"));
        assert_eq!(fresh.price_change_rate, Some(json!(0.1)));
        assert_eq!(fresh.unrealized_pnl, Some(json!(20)));
        assert_eq!(fresh.notional, json!(220));

        let mut short_position = position.clone();
        short_position.key.side = PositionSide::Short;
        let short = hedging_position_view(Some(short_position), Some(&snapshot), 1_000).unwrap();
        assert_eq!(short.direction, Some(OrderSide::Sell));
        assert_eq!(short.unrealized_pnl, Some(json!(-20)));

        let mut one_way_position = position.clone();
        one_way_position.key.side = PositionSide::OneWay;
        let one_way =
            hedging_position_view(Some(one_way_position.clone()), Some(&snapshot), 1_000).unwrap();
        assert_eq!(one_way.direction, None);
        assert_eq!(one_way.unrealized_pnl, None);
        one_way_position.net_side = Some(OrderSide::Buy);
        let one_way_buy =
            hedging_position_view(Some(one_way_position), Some(&snapshot), 1_000).unwrap();
        assert_eq!(one_way_buy.direction, Some(OrderSide::Buy));
        assert_eq!(one_way_buy.unrealized_pnl, Some(json!(20)));

        let mut one_way_sell_position = position.clone();
        one_way_sell_position.key.side = PositionSide::OneWay;
        one_way_sell_position.net_side = Some(OrderSide::Sell);
        let one_way_sell =
            hedging_position_view(Some(one_way_sell_position), Some(&snapshot), 1_000).unwrap();
        assert_eq!(one_way_sell.quantity, json!(2));
        assert_eq!(one_way_sell.direction, Some(OrderSide::Sell));
        assert_eq!(one_way_sell.unrealized_pnl, Some(json!(-20)));

        let between_polls =
            hedging_position_view(Some(position.clone()), Some(&snapshot), 30_000_001_000).unwrap();
        assert_eq!(between_polls.valuation_price, Some(json!(110)));
        assert_eq!(between_polls.unrealized_pnl, Some(json!(20)));

        let stale =
            hedging_position_view(Some(position.clone()), Some(&snapshot), 90_000_001_001).unwrap();
        assert_eq!(stale.valuation_price, Some(json!(110)));
        assert_eq!(stale.valuation_source, Some("last"));
        assert_eq!(stale.price_change_rate, Some(json!(0.1)));
        assert_eq!(stale.unrealized_pnl, Some(json!(20)));
        let mark_pair = arb_domain::PairId(8);
        store
            .reset(std::collections::HashSet::from([pair_id, mark_pair]))
            .await;
        store
            .apply(
                arb_domain::MarketFrame::new(
                    mark_pair,
                    None,
                    1_000,
                    0,
                    [(TickType::MarkPrice, Decimal::from(95))],
                )
                .unwrap(),
            )
            .await;
        let mark_only = store.market_snapshot(mark_pair).await.unwrap();
        let mark = hedging_position_view(Some(position.clone()), Some(&mark_only), 1_000).unwrap();
        assert_eq!(mark.valuation_source, Some("mark"));
        assert_eq!(mark.unrealized_pnl, Some(json!(-10)));
        let book_pair = arb_domain::PairId(9);
        store
            .reset(std::collections::HashSet::from([
                pair_id, mark_pair, book_pair,
            ]))
            .await;
        store
            .apply(
                arb_domain::MarketFrame::new(
                    book_pair,
                    None,
                    1_000,
                    0,
                    [
                        (TickType::LastPrice, Decimal::from(110)),
                        (TickType::BidPrice, Decimal::from(108)),
                        (TickType::AskPrice, Decimal::from(112)),
                    ],
                )
                .unwrap(),
            )
            .await;
        let book = store.market_snapshot(book_pair).await.unwrap();
        let long_book = hedging_position_view(Some(position.clone()), Some(&book), 1_000).unwrap();
        assert_eq!(long_book.valuation_source, Some("bid"));
        assert_eq!(long_book.unrealized_pnl, Some(json!(16)));
        let mut short_book_position = position.clone();
        short_book_position.key.side = PositionSide::Short;
        let short_book =
            hedging_position_view(Some(short_book_position), Some(&book), 1_000).unwrap();
        assert_eq!(short_book.valuation_source, Some("ask"));
        assert_eq!(short_book.unrealized_pnl, Some(json!(-24)));
        let missing = hedging_position_view(Some(position), None, 90_000_001_001).unwrap();
        assert_eq!(missing.valuation_price, Some(json!(100)));
        assert_eq!(missing.valuation_source, Some("entry"));
        assert_eq!(missing.unrealized_pnl, None);
    }

    #[test]
    fn observed_positions_keep_exact_scope_and_stable_side_order() {
        let leg = HedgingLeg {
            venue: super::super::Venue::Binance,
            market_type: super::super::MarketType::Futures,
            instrument: "BTCUSDT".into(),
            account_id: "main".into(),
        };
        let make_position = |account_id: &str,
                             market_type: arb_domain::MarketType,
                             instrument: &str,
                             side: PositionSide,
                             quantity: i32| AccountPosition {
            key: arb_domain::PositionKey {
                account: AccountScope {
                    venue: leg.venue,
                    account_id: account_id.into(),
                },
                market_type,
                instrument: instrument.into(),
                side,
            },
            risk_metrics: Vec::new(),
            net_side: None,
            quantity: Decimal::from(quantity),
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            source_version: None,
            observed_at_ns: 1,
            source: "fixture".into(),
        };
        let positions = vec![
            make_position("main", leg.market_type, "BTCUSDT", PositionSide::OneWay, 0),
            make_position("main", leg.market_type, "BTCUSDT", PositionSide::Short, 2),
            make_position("main", leg.market_type, "BTCUSDT", PositionSide::Long, 3),
            make_position("other", leg.market_type, "BTCUSDT", PositionSide::Long, 4),
            make_position(
                "main",
                super::super::MarketType::Spot,
                "BTCUSDT",
                PositionSide::Long,
                5,
            ),
            make_position("main", leg.market_type, "ETHUSDT", PositionSide::Long, 6),
        ];

        let positions = observed_position_candidates(positions, &leg);
        assert_eq!(
            positions
                .iter()
                .map(|position| (position.key.side, position.quantity))
                .collect::<Vec<_>>(),
            vec![
                (PositionSide::Long, Decimal::from(3)),
                (PositionSide::Short, Decimal::from(2)),
                (PositionSide::OneWay, Decimal::ZERO),
            ]
        );
        assert!(observed_position_candidates(Vec::new(), &leg).is_empty());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn hedging_risk_projection_preserves_scope_units_and_never_uses_last_price_for_distance()
    {
        let store = arb_engine_core::TickStore::new();
        let pair_id = arb_domain::PairId(7);
        store
            .reset(std::collections::HashSet::from([pair_id]))
            .await;
        store
            .apply(
                arb_domain::MarketFrame::new(
                    pair_id,
                    None,
                    1_000,
                    0,
                    [(TickType::LastPrice, Decimal::from(100))],
                )
                .unwrap(),
            )
            .await;
        let snapshot = store.market_snapshot(pair_id).await.unwrap();
        let position = AccountPosition {
            key: arb_domain::PositionKey {
                account: AccountScope {
                    venue: super::super::Venue::Bybit,
                    account_id: "test".into(),
                },
                market_type: arb_domain::MarketType::Futures,
                instrument: "TESTUSDT".into(),
                side: PositionSide::Long,
            },
            risk_metrics: vec![
                RiskMetric::new(
                    RiskMetricKind::LiquidationPrice,
                    Some(Decimal::from(80)),
                    1_000,
                    "REST",
                ),
                RiskMetric::new(
                    RiskMetricKind::MaintenanceMarginRate,
                    Some(Decimal::new(15, 3)),
                    1_000,
                    "REST",
                ),
            ],
            net_side: None,
            quantity: Decimal::ONE,
            entry_price: None,
            liquidation_price: Some(Decimal::from(80)),
            leverage: None,
            source_version: None,
            observed_at_ns: 1_000,
            source: "fixture".into(),
        };
        let mut account = arb_domain::account_risks(
            &position.key.account,
            [position.key.market_type],
            Some(Decimal::ONE),
            1_000,
            "fixture",
        )
        .remove(0);
        account.risk_metrics.push(RiskMetric::new(
            RiskMetricKind::AccountEquityToMaintenance,
            Some(Decimal::from(4)),
            1_000,
            "REST",
        ));
        let view = hedging_risk_view(
            Some(&position),
            Some(&account),
            Some(&snapshot),
            position.key.market_type,
            1_000,
        );
        assert!(
            view.liquidation_distance.is_none(),
            "last price is not mark price"
        );
        assert_eq!(
            view.account_metrics[0].metric.value,
            Some(Decimal::from(4)),
            "account ratio must not be clamped"
        );
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(
            json["positionMetrics"][1]["kind"],
            "maintenance_margin_rate"
        );
        assert_eq!(json["positionMetrics"][1]["value"], "0.015");
        store
            .apply(
                arb_domain::MarketFrame::new(
                    pair_id,
                    None,
                    1_000,
                    0,
                    [(TickType::MarkPrice, Decimal::from(100))],
                )
                .unwrap(),
            )
            .await;
        let snapshot = store.market_snapshot(pair_id).await.unwrap();
        let view = hedging_risk_view(
            Some(&position),
            Some(&account),
            Some(&snapshot),
            position.key.market_type,
            1_000,
        );
        assert_eq!(
            view.liquidation_distance.unwrap().metric.value,
            Some(Decimal::new(2, 1))
        );
        let stale = hedging_risk_view(
            Some(&position),
            Some(&account),
            Some(&snapshot),
            position.key.market_type,
            arb_engine_core::ACCOUNT_RISK_TTL_NS + 1_001,
        );
        assert_eq!(stale.position_metrics[0].status, "stale");
        assert_eq!(stale.position_metrics[0].metric.value, None);
        assert!(stale.liquidation_distance.is_none());
        let mut flat = position;
        flat.quantity = Decimal::ZERO;
        let flat = hedging_risk_view(
            Some(&flat),
            Some(&account),
            None,
            flat.key.market_type,
            1_000,
        );
        assert_eq!(flat.position_state, "flat");
        assert!(flat.position_metrics.is_empty());
        assert_eq!(
            flat.account_metrics.len(),
            1,
            "flat position does not erase account-level risk"
        );
    }

    #[tokio::test]
    async fn confirmed_absent_hedge_side_is_flat_but_uncovered_positions_stay_unknown() {
        let (sender, _receiver) = tokio::sync::mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let leg = HedgingLeg {
            venue: arb_domain::Venue::Bitget,
            market_type: arb_domain::MarketType::UsdmFutures,
            instrument: "TESTUSDT".into(),
            account_id: "fixture".into(),
        };
        let scope = AccountScope {
            venue: leg.venue,
            account_id: leg.account_id.clone(),
        };
        let coverage = arb_domain::AccountInstrumentKey {
            market_type: leg.market_type,
            instrument: leg.instrument.clone(),
        };
        let reported = AccountPosition {
            key: arb_domain::PositionKey {
                account: scope.clone(),
                market_type: leg.market_type,
                instrument: leg.instrument.clone(),
                side: PositionSide::Long,
            },
            net_side: None,
            quantity: Decimal::from(12),
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            risk_metrics: Vec::new(),
            source_version: None,
            observed_at_ns: 1_000,
            source: "REST fixture".into(),
        };
        mirror.apply_position_frame(reported.clone()).await;
        assert!(
            hedging_leg_position(&mirror, &leg, PositionSide::Short)
                .await
                .is_none(),
            "an account revision or a sparse long frame does not prove short is zero"
        );
        let checkpoint = mirror.begin_reconcile(&scope).await;
        mirror
            .reconcile_snapshot(
                checkpoint,
                arb_domain::AccountSnapshot {
                    account: scope,
                    covered_positions: vec![coverage],
                    covered_balance_markets: Vec::new(),
                    positions: vec![reported],
                    balances: Vec::new(),
                    risks: Vec::new(),
                    observed_at_ns: 1_001,
                    source: "REST fixture full snapshot".into(),
                },
            )
            .await
            .unwrap();
        let short = hedging_leg_position(&mirror, &leg, PositionSide::Short)
            .await
            .unwrap();
        let authoritative = mirror.authoritative_position(&short.key).await.unwrap();
        assert_eq!(short.quantity, Decimal::ZERO);
        assert_eq!(short, authoritative);
        let risk = hedging_risk_view(Some(&authoritative), None, None, leg.market_type, 1_002);
        assert_eq!(risk.position_state, "flat");
        assert!(risk.position_metrics.is_empty());
        let uncovered = HedgingLeg {
            instrument: "OTHERUSDT".into(),
            ..leg
        };
        assert!(
            hedging_leg_position(&mirror, &uncovered, PositionSide::Short)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn spot_short_view_uses_confirmed_sold_amount_instead_of_wallet_position() {
        let (sender, _receiver) = tokio::sync::mpsc::channel(8);
        let mirror = AccountMirror::new(sender);
        let leg = HedgingLeg {
            venue: arb_domain::Venue::Binance,
            market_type: arb_domain::MarketType::Spot,
            instrument: "BTCUSDT".into(),
            account_id: "spot-sold-fixture".into(),
        };
        let account = AccountScope {
            venue: leg.venue,
            account_id: leg.account_id.clone(),
        };
        mirror
            .apply_position_frame(AccountPosition {
                key: arb_domain::PositionKey {
                    account,
                    market_type: leg.market_type,
                    instrument: leg.instrument.clone(),
                    side: PositionSide::OneWay,
                },
                net_side: None,
                quantity: Decimal::from(4),
                entry_price: None,
                liquidation_price: None,
                leverage: None,
                risk_metrics: Vec::new(),
                source_version: Some(1),
                observed_at_ns: 1,
                source: "wallet-position-fixture".into(),
            })
            .await;
        mirror.restore_spot_sold(&leg, Decimal::ONE).await;

        let short = hedging_leg_position(&mirror, &leg, PositionSide::Short)
            .await
            .expect("the synced account makes the sold amount available");
        assert_eq!(short.quantity, Decimal::ONE);
        assert_eq!(short.source, "confirmed-spot-sales");
        assert_eq!(short.key.side, PositionSide::OneWay);
    }

    #[test]
    fn executed_spread_uses_leg_average_prices_and_rejects_missing_data() {
        assert_eq!(
            executed_spread_bps(
                Decimal::from(200),
                Decimal::from(2),
                Decimal::from(600),
                Decimal::from(2)
            ),
            Some(json!(10_000))
        );
        assert_eq!(
            executed_spread_bps(
                Decimal::from(200),
                Decimal::ZERO,
                Decimal::from(600),
                Decimal::from(2)
            ),
            None
        );
        assert_eq!(
            executed_spread_bps(
                Decimal::from(-200),
                Decimal::from(2),
                Decimal::from(600),
                Decimal::from(2)
            ),
            None
        );
    }

    #[test]
    fn episode_card_summary_uses_historical_scale_and_exact_legs() {
        let long = HedgingLeg {
            venue: super::super::Venue::Bybit,
            market_type: super::super::MarketType::Futures,
            instrument: "BTCUSDT".into(),
            account_id: "a".into(),
        };
        let short = HedgingLeg {
            account_id: "b".into(),
            ..long.clone()
        };
        let mut episode = arb_domain::Episode::open(
            "episode".into(),
            "hedging".into(),
            long.clone(),
            short.clone(),
            1,
        );
        episode.long_open_quantity = Decimal::from(2);
        episode.long_open_notional = Decimal::from(200);
        episode.long_cash_flow = Decimal::from(-10);
        episode.long_basis_notional = Some(Decimal::from(3));
        episode.long_fee = Some(Decimal::from(-2));
        episode.long_funding = None;
        episode.short_open_quantity = Decimal::from(2);
        episode.short_open_notional = Decimal::from(300);
        episode.short_cash_flow = Decimal::from(7);
        episode.short_basis_notional = None;
        episode.short_fee = Some(Decimal::from(1));
        episode.short_funding = Some(Decimal::from(-4));
        episode.short_open_scaled_quantity = Some(Decimal::ONE);
        let summary = hedging_episode_summary(episode.clone(), &long, &short).unwrap();
        assert_eq!(summary.open_spread_bps, Some(json!(10_000)));
        assert_eq!(summary.close_spread_bps, None);
        let summary_json = serde_json::to_value(&summary).unwrap();
        assert_eq!(summary_json["accounting"]["longCashFlow"], json!(-10));
        assert_eq!(summary_json["accounting"]["longFee"], json!(-2));
        assert!(summary_json["accounting"]["longFunding"].is_null());
        assert_eq!(summary_json["accounting"]["shortFunding"], json!(-4));
        episode.short_open_scaled_quantity = None;
        assert_eq!(
            hedging_episode_summary(episode.clone(), &long, &short)
                .unwrap()
                .open_spread_bps,
            None
        );
        let rebound = HedgingLeg {
            account_id: "other".into(),
            ..short
        };
        assert!(hedging_episode_summary(episode, &long, &rebound).is_none());
    }
}
