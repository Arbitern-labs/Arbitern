//! Hedging、持仓视图、累计轮次与最近 Episode、Adjustment 的控制面 DTO、校验与持久化 Handler，
//! 复用 Episode 的收益字段投影；Episode 事实仍由 Episode 查询模块负责完整读取。
//! 输入表单配置、账户镜像和订单分账，输出只读投影或原子配置更新；主仓位来自本卡片分账，
//! 账户真实方向与风险另列，未同步时保持未知，其他卡片的账户仓位不替换本卡片数量。
//! 按产品能力校验显式杠杆，范围查询不改变账户设置。
//! 下单调度、配对数量与杠杆应用属于运行时和执行 Adapter，不由 HTTP Handler 执行。

use super::episodes_api::EpisodeAccountingWire;
use super::{
    AccountMirror, AccountPosition, AccountScope, AdjustmentCursor, AdjustmentScope, ApiError,
    ArbiternLegWire, ArbiternPairView, AuthenticatedSession, ControlApiState, ControlStateError,
    Decimal, Deserialize, DomainAdjustmentQuery, DomainHedgingQuery, EpisodeItemView, Extension,
    FormulaLegInput, FormulaMetricValue, FormulaMetrics, FormulaRuntimeInput, Hedging,
    HedgingCursor, HedgingExecutionSettings, HedgingLeg, HedgingNotionalExecutionSettings,
    HedgingRecord, HedgingStatus, HedgingUpdate, IntoResponse, Json, JsonRejection, Path,
    PositionSide, Query, RawQuery, Result, SPREAD_THRESHOLD_POSITION_STRATEGY_ID, Serialize, State,
    StatusCode, StoredHedging, TickType, arbitern_episode_view,
    arbitern_milliseconds_to_nanoseconds, arbitern_nanoseconds_to_milliseconds, arbitern_pair_view,
    control_json, decode_arbitern_cursor, deserialize_arbitern_decimal,
    deserialize_arbitern_decimal_options, deserialize_arbitern_optional_decimal,
    encode_arbitern_cursor, json, map_control_state_error, map_episode_state_error,
    normalized_decimal_json, parse_query_limit, random_resource_id, raw_query_pairs,
    reject_unknown_query_fields, take_array_query_values, take_single_query_value,
    unix_timestamp_ns,
};
use arb_domain::{
    EpisodeLeg, FUTURES_RATIO_STRATEGY_ID, FuturesRatioConfig, InstrumentTradingStatus, OrderSide,
    PairMarketKind, RiskMetric, RiskMetricKind, SPOT_RATIO_STRATEGY_ID, TradingMode,
    is_ratio_strategy, market_pair,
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
pub(super) async fn create_hedging(
    State(state): State<ControlApiState>,
    actor: Option<Extension<AuthenticatedSession>>,
    payload: Result<Json<CreateHedgingRequest>, JsonRejection>,
) -> Result<impl IntoResponse, ApiError> {
    // 先验证两条腿的结构和市场目录，再把记录持久化；交易方向完全由用户选择，控制面不根据
    // 产品类别猜测组合是否“合理”。只有持久化成功才同步 HedgingRuntime。
    let Json(mut request) = control_json(payload, "对冲")?;
    request.futures_ratio = request.futures_ratio.map(FuturesRatioConfig::normalized);
    validate_hedging_display_name(&request.name)?;
    let notional = HedgingNotionalExecutionSettings {
        max_position_notional: request.max_position_notional,
    };
    validate_notional_execution(notional)?;
    validate_order_notionals(request.min_order_notional, request.max_order_notional)?;
    validate_position_ladder(
        request.position_ladder.as_ref(),
        request.futures_ratio.is_some(),
        request.max_position_notional,
    )?;
    if request.futures_ratio.is_none() && request.exit_spread_bps >= request.entry_spread_bps {
        return Err(ApiError::bad_request(
            "exit_spread_invalid",
            "平仓价差（bps）必须小于开仓价差（bps）。",
        ));
    }
    let long_wire = request.long.clone();
    let short_wire = request.short.clone();
    let long = HedgingLeg::try_from(request.long)?;
    let short = HedgingLeg::try_from(request.short)?;
    validate_hedging_leg(&long)?;
    validate_hedging_leg(&short)?;
    let ratio_strategy = request
        .futures_ratio
        .map(|config| validate_ratio_strategy(config, &long, &short))
        .transpose()?;
    validate_execution_controls(
        request.stop_loss,
        request.ab_first,
        [
            request.mmr_forbid_open,
            request.mmr_force_reduce,
            request.liq_forbid_open,
            request.liq_force_reduce,
        ],
        &long,
        &short,
        ratio_strategy.is_some(),
    )?;
    validate_hedging_combination(
        &long,
        &short,
        Some(json!({
            "long": &long_wire,
            "short": &short_wire,
            "reason": "same-position-surface"
        })),
    )?;
    validate_amount_pair_assets(&state, &long, &short).await?;
    let long_leverage = configured_leverage(&long, request.long_leverage, Some(Decimal::ONE))?;
    let short_leverage = configured_leverage(&short, request.short_leverage, Some(Decimal::ONE))?;
    // 旧客户端省略字段仍默认 1x；显式选择必须来自该账户产品的交易所范围。
    validate_selected_leverages(
        &state,
        &long,
        &short,
        request.long_leverage.and(long_leverage),
        request.short_leverage.and(short_leverage),
    )
    .await?;
    let record = HedgingRecord {
        state: StoredHedging {
            hedging: Hedging {
                id: random_resource_id().map_err(ApiError::internal)?,
                long,
                short,
                scale: Decimal::ONE,
                quantity: Decimal::ZERO,
                status: if request.enabled {
                    HedgingStatus::Running
                } else {
                    HedgingStatus::Disabled
                },
                strategy: ratio_strategy
                    .unwrap_or(SPREAD_THRESHOLD_POSITION_STRATEGY_ID)
                    .into(),
                params: request.futures_ratio.map_or_else(
                    || {
                        vec![
                            Some(request.max_position_notional),
                            Some(request.entry_spread_bps),
                            Some(request.exit_spread_bps),
                        ]
                    },
                    |config| config.params(request.max_position_notional),
                ),
                position_ladder: request.position_ladder,
                created_at_ns: unix_timestamp_ns().map_err(ApiError::internal)?,
            },
            display_name: request.name,
            keyword: String::new(),
            written_notional: None,
        },
        execution: HedgingExecutionSettings {
            card_options: request.card_options,
            disable_open: request.disable_open,
            disable_close: request.disable_close,
            stop_loss: request.stop_loss,
            full_to_disable_open: request.full_to_disable_open,
            stop_after_round: request.stop_after_round,
            ab_first: request.ab_first,
            mode: request.execution_mode,
            notional: Some(notional),
            min_order_notional: request.min_order_notional,
            max_order_notional: request.max_order_notional,
            long_leverage,
            short_leverage,
            mmr_forbid_open: request.mmr_forbid_open,
            mmr_force_reduce: request.mmr_force_reduce,
            liq_forbid_open: request.liq_forbid_open,
            liq_force_reduce: request.liq_force_reduce,
            long_slippage_ticks: request.slippage_ticks,
            short_slippage_ticks: request.slippage_ticks,
        },
    };
    validate_card_options(&record)?;
    let mut record = record;
    record.state.keyword = hedging_keyword(&record.state.hedging, &record.state.display_name);
    state
        .control_state
        .insert_hedging(record.clone())
        .await
        .map_err(|error| match error {
            ControlStateError::Conflict(message) => {
                ApiError::conflict("hedging_duplicate", message).with_details(json!({
                    "long": long_wire,
                    "short": short_wire
                }))
            }
            error => map_control_state_error(error),
        })?;
    tracing::info!(
        event = "hedging.status.persisted",
        hedging = %record.state.hedging.id,
        source = "control-create",
        actor = actor.as_ref().map_or("auth-disabled", |Extension(session)| session.actor),
        previous_status = "missing",
        requested_status = record.state.hedging.status.as_str(),
        stored_status = record.state.hedging.status.as_str(),
        "Hedging 状态已持久化"
    );
    state
        .hedging_runtime
        .sync(&record.state.hedging.id, "control-create")
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[allow(clippy::too_many_lines)]
pub(super) async fn update_hedging(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    actor: Option<Extension<AuthenticatedSession>>,
    payload: Result<Json<UpdateHedgingRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    // 稳定 ID/created_at 不变：先校验完整候选，交易面变化时停止旧运行时并检查新旧两组空仓，
    // 再一次持久化并同步新运行时；持久化前失败恢复旧运行时，不让草稿分两次请求部分生效。
    let Json(request) = control_json(payload, "对冲")?;
    let (current, revision) = state
        .control_state
        .load_card_version(&id)
        .await
        .map_err(map_control_state_error)?
        .ok_or_else(|| {
            ApiError::not_found("hedging_not_found", "对冲不存在。").with_details(json!({"id": id}))
        })?;
    let display_name = request
        .name
        .as_deref()
        .unwrap_or(&current.state.display_name)
        .to_owned();
    validate_hedging_display_name(&display_name)?;
    let (candidate_long, candidate_short) = resolve_update_legs(&current.state.hedging, &request)?;
    let legs_supplied = request.swap_legs || request.long.is_some() || request.short.is_some();
    let long_changed = candidate_long != current.state.hedging.long;
    let short_changed = candidate_short != current.state.hedging.short;
    let legs_changed = long_changed || short_changed;
    if legs_supplied {
        validate_amount_pair_assets(&state, &candidate_long, &candidate_short).await?;
    }
    let execution =
        update_execution_settings(&request, &current, &candidate_long, &candidate_short)?;
    let notional = execution
        .notional
        .expect("validated update always has notional settings");
    let ratio = if is_ratio_strategy(&request.strategy) {
        let config = FuturesRatioConfig::from_params(&request.params).ok_or_else(|| {
            ApiError::bad_request(
                "futures_ratio_invalid",
                "期汇需要正数开仓比值、比其大的平仓比值及正数持仓价值比例。",
            )
        })?;
        let inferred_strategy = validate_ratio_strategy(config, &candidate_long, &candidate_short)?;
        if inferred_strategy != request.strategy.as_str() {
            return Err(ApiError::bad_request(
                "ratio_strategy_market_invalid",
                "SR 必须是 A 现货/B 合约，FR 必须是 A/B 合约。",
            ));
        }
        Some(config)
    } else {
        None
    };
    if request.strategy != current.state.hedging.strategy
        && current.state.hedging.position_ladder.is_some()
        && request.position_ladder.is_none()
    {
        return Err(ApiError::bad_request(
            "position_ladder_mode_changed",
            "切换策略类型时必须明确替换或清除阶梯，避免沿用不同单位的阈值。",
        ));
    }
    let position_ladder = request
        .position_ladder
        .as_ref()
        .unwrap_or(&current.state.hedging.position_ladder);
    validate_position_ladder(
        position_ladder.as_ref(),
        ratio.is_some(),
        notional.max_position_notional,
    )?;
    if (ratio.is_none()
        && (request.strategy != SPREAD_THRESHOLD_POSITION_STRATEGY_ID
            || request.scale != Decimal::ONE))
        || request.params.first().copied().flatten() != Some(notional.max_position_notional)
    {
        return Err(ApiError::bad_request(
            "notional_execution_strategy_invalid",
            "金额执行只支持价差或期汇循环策略；普通价差数量比例必须为 1，最大仓位金额必须与策略参数一致。",
        ));
    }
    let current_ratio = FuturesRatioConfig::from_params(&current.state.hedging.params)
        .filter(|_| is_ratio_strategy(&current.state.hedging.strategy));
    let rebind_required = legs_changed
        || current_ratio.map(|config| config.position_value_ratio)
            != ratio.map(|config| config.position_value_ratio);
    let swap_legs = request.swap_legs;
    if current.state.hedging.is_manual_close()
        && (rebind_required
            || request.status != HedgingStatus::ReduceOnly
            || !request.quantity.is_zero())
    {
        return Err(map_control_state_error(ControlStateError::CardClosing));
    }
    let runtime_configuration_changed = legs_changed
        || request.scale != current.state.hedging.scale
        || request.quantity != current.state.hedging.quantity
        || request.status != current.state.hedging.status
        || request.strategy != current.state.hedging.strategy
        || request.params != current.state.hedging.params
        || position_ladder != &current.state.hedging.position_ladder
        || execution != current.execution;
    let previous_status = current.state.hedging.status;
    let requested_status = request.status;
    let next = apply_hedging_update(
        &current.state.hedging,
        &request,
        &candidate_long,
        &candidate_short,
    );
    let long_leverage_to_validate = (request.long_leverage.is_some() || long_changed)
        .then_some(execution.long_leverage)
        .flatten();
    let short_leverage_to_validate = (request.short_leverage.is_some() || short_changed)
        .then_some(execution.short_leverage)
        .flatten();
    if long_leverage_to_validate.is_some() || short_leverage_to_validate.is_some() {
        validate_selected_leverages(
            &state,
            &next.long,
            &next.short,
            long_leverage_to_validate,
            short_leverage_to_validate,
        )
        .await?;
    }
    validate_card_options(&HedgingRecord {
        state: StoredHedging {
            hedging: next.clone(),
            ..current.state.clone()
        },
        execution,
    })?;
    let long_wire = ArbiternLegWire::try_from(next.long.clone())?;
    let short_wire = ArbiternLegWire::try_from(next.short.clone())?;
    let keyword = hedging_keyword(&next, &display_name);
    if runtime_configuration_changed && !legs_supplied {
        // Preserve legacy updates' catalog/quote validation for the stored pair.
        validate_amount_pair_assets(&state, &next.long, &next.short).await?;
    }
    let _settings = state.hedging_runtime.lock_card_settings().await;
    let stored = if runtime_configuration_changed {
        let update = HedgingUpdate {
            id: id.clone(),
            display_name,
            long: next.long.clone(),
            short: next.short.clone(),
            scale: next.scale,
            quantity: next.quantity,
            status: next.status,
            strategy: next.strategy.clone(),
            params: next.params.clone(),
            position_ladder: next.position_ladder.clone(),
            execution,
        };
        if rebind_required {
            state.hedging_runtime.stop(&id).await;
            if let Err(error) = ensure_hedging_pair_can_swap(&state, &current.state.hedging).await {
                restore_hedging_after_failed_rebind(&state, &id).await;
                return Err(error);
            }
            if let Err(error) = ensure_hedging_pair_can_swap(&state, &next).await {
                restore_hedging_after_failed_rebind(&state, &id).await;
                return Err(error);
            }
        }
        match persist_hedging_update(&state, update, keyword, revision, &long_wire, &short_wire)
            .await
        {
            Ok(stored) => stored,
            Err(error) => {
                if rebind_required {
                    restore_hedging_after_failed_rebind(&state, &id).await;
                }
                return Err(error);
            }
        }
    } else {
        state
            .control_state
            .rename_hedging(&id, display_name, keyword)
            .await
            .map_err(map_control_state_error)?
    };
    if request.disable_open == Some(false) {
        state.hedging_runtime.clear_disable_open(&id).await;
    }
    let actor_name = actor
        .as_ref()
        .map_or("auth-disabled", |Extension(session)| session.actor);
    log_hedging_update(
        &id,
        actor_name,
        previous_status,
        requested_status,
        &stored,
        swap_legs,
    );
    if rebind_required {
        state.hedging_runtime.clear_closing_ratio(&id).await;
    }
    sync_changed_hedging(&state, &id, runtime_configuration_changed).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn swap_hedging_legs(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    actor: Option<Extension<AuthenticatedSession>>,
) -> Result<StatusCode, ApiError> {
    let _settings = state.hedging_runtime.lock_card_settings().await;
    let (current, revision) = state
        .control_state
        .load_card_version(&id)
        .await
        .map_err(map_control_state_error)?
        .ok_or_else(|| {
            ApiError::not_found("hedging_not_found", "对冲不存在。").with_details(json!({"id": id}))
        })?;

    if current.state.hedging.is_manual_close() {
        return Err(map_control_state_error(ControlStateError::CardClosing));
    }
    // 先停止并 join 旧 Worker，确保不会在换腿检查与持久化之间继续产生旧方向订单。
    // stop 同时从共享运行快照移除本策略，因此独立补仓器也不会接手这段控制面变更窗口。
    state.hedging_runtime.stop(&id).await;
    let swap_result = swap_stopped_hedging(&state, current, revision).await;
    let stored = match swap_result {
        Ok(stored) => stored,
        Err(error) => {
            if let Err(sync_error) = state
                .hedging_runtime
                .sync(&id, "control-swap-restore")
                .await
            {
                tracing::error!(
                    event = "hedging.runtime.sync_failed",
                    hedging = %id,
                    source = "control-swap-restore",
                    %sync_error,
                    "换腿失败后恢复旧 Hedging 运行时失败"
                );
            }
            return Err(error);
        }
    };
    tracing::info!(
        event = "hedging.legs.swapped",
        hedging = %id,
        source = "control-swap",
        actor = actor.as_ref().map_or("auth-disabled", |Extension(session)| session.actor),
        long = %stored.hedging.long.storage_key(),
        short = %stored.hedging.short.storage_key(),
        "Hedging 两腿已互换并持久化"
    );
    state
        .hedging_runtime
        .sync(&id, "control-swap")
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn swap_stopped_hedging(
    state: &ControlApiState,
    current: HedgingRecord,
    revision: i64,
) -> Result<StoredHedging, ApiError> {
    let hedging = &current.state.hedging;
    ensure_hedging_pair_can_swap(state, hedging).await?;
    let mut next = hedging.clone();
    std::mem::swap(&mut next.long, &mut next.short);
    if is_ratio_strategy(&next.strategy) {
        let config = FuturesRatioConfig::from_params(&next.params).ok_or_else(|| {
            ApiError::bad_request(
                "futures_ratio_invalid",
                "比值策略参数不完整，不能互换两腿。",
            )
        })?;
        if validate_ratio_strategy(config, &next.long, &next.short)? != next.strategy.as_str() {
            return Err(ApiError::bad_request(
                "ratio_strategy_market_invalid",
                "SR 必须是 A 现货/B 合约，FR 必须是 A/B 合约，不能通过互换改变策略类型。",
            ));
        }
    }
    validate_amount_pair_assets(state, &next.long, &next.short).await?;
    let display_name = current.state.display_name;
    let keyword = hedging_keyword(&next, &display_name);
    let mut execution = current.execution;
    std::mem::swap(
        &mut execution.long_slippage_ticks,
        &mut execution.short_slippage_ticks,
    );
    std::mem::swap(&mut execution.long_leverage, &mut execution.short_leverage);
    state
        .control_state
        .update_card_settings(
            HedgingUpdate {
                id: next.id.clone(),
                display_name,
                long: next.long.clone(),
                short: next.short.clone(),
                scale: next.scale,
                quantity: Decimal::ZERO,
                status: next.status,
                strategy: next.strategy.clone(),
                params: next.params.clone(),
                position_ladder: next.position_ladder.clone(),
                execution,
            },
            keyword,
            Some(revision),
        )
        .await
        .map_err(|error| match error {
            ControlStateError::Conflict(message) => {
                ApiError::conflict("hedging_duplicate", message)
            }
            error => map_control_state_error(error),
        })
}

async fn ensure_hedging_pair_can_swap(
    state: &ControlApiState,
    hedging: &Hedging,
) -> Result<(), ApiError> {
    let long_scope = AccountScope {
        venue: hedging.long.venue,
        account_id: hedging.long.account_id.clone(),
    };
    let short_scope = AccountScope {
        venue: hedging.short.venue,
        account_id: hedging.short.account_id.clone(),
    };
    let (long_pending, short_pending) = tokio::join!(
        state.account_mirror.has_pending_position_intents(
            &long_scope,
            hedging.long.market_type,
            &hedging.long.instrument,
        ),
        state.account_mirror.has_pending_position_intents(
            &short_scope,
            hedging.short.market_type,
            &hedging.short.instrument,
        ),
    );
    let (long_position, short_position) = tokio::join!(
        state
            .account_mirror
            .strategy_position(&hedging.id, &hedging.long, PositionSide::Long),
        state
            .account_mirror
            .strategy_position(&hedging.id, &hedging.short, PositionSide::Short),
    );
    if long_pending
        || short_pending
        || long_position
            .as_ref()
            .is_none_or(|position| !position.quantity.is_zero())
        || short_position
            .as_ref()
            .is_none_or(|position| !position.quantity.is_zero())
    {
        return Err(ApiError::conflict(
            "hedging_swap_requires_flat_pair",
            "只有两腿账户状态已就绪、仓位均为 0 且没有未决订单时才能互换或更换币种、市场类型、账户。",
        )
        .with_details(json!({
            "long_pending": long_pending,
            "short_pending": short_pending,
            "long_quantity": long_position.map(|position| normalized_decimal_json(position.quantity)),
            "short_quantity": short_position.map(|position| normalized_decimal_json(position.quantity)),
        })));
    }
    Ok(())
}

async fn restore_hedging_after_failed_rebind(state: &ControlApiState, id: &str) {
    if let Err(sync_error) = state
        .hedging_runtime
        .sync(id, "control-rebind-restore")
        .await
    {
        tracing::error!(
            event = "hedging.runtime.sync_failed",
            hedging = %id,
            source = "control-rebind-restore",
            %sync_error,
            "换腿/重绑失败后恢复旧 Hedging 运行时失败"
        );
    }
}

async fn persist_hedging_update(
    state: &ControlApiState,
    update: HedgingUpdate,
    keyword: String,
    revision: i64,
    long_wire: &ArbiternLegWire,
    short_wire: &ArbiternLegWire,
) -> Result<StoredHedging, ApiError> {
    state
        .control_state
        .update_card_settings(update, keyword, Some(revision))
        .await
        .map_err(|error| match error {
            ControlStateError::Conflict(message) => {
                ApiError::conflict("hedging_duplicate", message).with_details(json!({
                    "long": long_wire,
                    "short": short_wire
                }))
            }
            error => map_control_state_error(error),
        })
}

fn resolve_update_legs(
    current: &Hedging,
    request: &UpdateHedgingRequest,
) -> Result<(HedgingLeg, HedgingLeg), ApiError> {
    let explicit = request.swap_legs || request.long.is_some() || request.short.is_some();
    if request.swap_legs && (request.long.is_some() || request.short.is_some()) {
        return Err(ApiError::bad_request(
            "hedging_legs_ambiguous",
            "不能同时使用 swap_legs 和显式 long/short 两腿。",
        ));
    }
    let legs = match (
        request.long.as_ref(),
        request.short.as_ref(),
        request.swap_legs,
    ) {
        (None, None, false) => Ok((current.long.clone(), current.short.clone())),
        (None, None, true) => Ok((current.short.clone(), current.long.clone())),
        (Some(_), None, _) | (None, Some(_), _) => Err(ApiError::bad_request(
            "hedging_legs_incomplete",
            "显式换腿必须同时提供 long 和 short 两腿。",
        )),
        (Some(_), Some(_), true) => unreachable!("swap with explicit legs was rejected above"),
        (Some(long), Some(short), false) => Ok((
            HedgingLeg::try_from(long.clone())?,
            HedgingLeg::try_from(short.clone())?,
        )),
    }?;
    if explicit {
        validate_hedging_leg(&legs.0)?;
        validate_hedging_leg(&legs.1)?;
        validate_hedging_combination(&legs.0, &legs.1, None)?;
    }
    Ok(legs)
}

fn ratio_strategy_for_legs(long: &HedgingLeg, short: &HedgingLeg) -> Option<&'static str> {
    match (
        PairMarketKind::from_market_type(long.market_type),
        PairMarketKind::from_market_type(short.market_type),
    ) {
        (PairMarketKind::Spot, PairMarketKind::Contract) => Some(SPOT_RATIO_STRATEGY_ID),
        (PairMarketKind::Contract, PairMarketKind::Contract) => Some(FUTURES_RATIO_STRATEGY_ID),
        _ => None,
    }
}

fn validate_ratio_strategy(
    config: FuturesRatioConfig,
    long: &HedgingLeg,
    short: &HedgingLeg,
) -> Result<&'static str, ApiError> {
    if !config.is_valid() {
        return Err(ApiError::bad_request(
            "futures_ratio_invalid",
            "比值策略需要正数开仓比值、比其大的平仓比值及正数持仓价值比例；回归值留空或为正数。",
        ));
    }
    let strategy = ratio_strategy_for_legs(long, short).ok_or_else(|| {
        ApiError::bad_request(
            "futures_ratio_market_invalid",
            "比值策略只支持 A 现货/B 合约（SR）或 A/B 合约（FR）。",
        )
    })?;
    if !arb_domain::ratio_strategy_accepts_markets(
        strategy,
        long.market_type,
        short.market_type,
        config.position_value_ratio,
    ) {
        return Err(ApiError::bad_request(
            if strategy == SPOT_RATIO_STRATEGY_ID {
                "spot_ratio_position_value_ratio_invalid"
            } else {
                "futures_ratio_position_value_ratio_invalid"
            },
            if strategy == SPOT_RATIO_STRATEGY_ID {
                "SR 的持仓价值比例固定为 1。"
            } else {
                "FR 的持仓价值比例必须在 0.1 到 10 之间。"
            },
        ));
    }
    Ok(strategy)
}

fn validate_card_options(record: &HedgingRecord) -> Result<(), ApiError> {
    let options = record.execution.card_options;
    let h = &record.state.hedging;
    let ff = !is_ratio_strategy(&h.strategy)
        && PairMarketKind::from_market_type(h.long.market_type) == PairMarketKind::Contract
        && PairMarketKind::from_market_type(h.short.market_type) == PairMarketKind::Contract;
    if !options.is_valid() || (options.transfer.is_some() && !ff) {
        return Err(ApiError::bad_request(
            "card_options_invalid",
            "定时、价格提醒参数无效，或移仓模式不是普通 FF。",
        ));
    }
    if let Some(adjustment) = options.adjustment {
        let mut preview = record.clone();
        preview
            .execution
            .card_options
            .adjustment
            .as_mut()
            .unwrap()
            .done = false;
        preview.apply_card_adjustment(adjustment.at_ms.saturating_add(1));
        let entry = preview.state.hedging.params.get(1).copied().flatten();
        let exit = preview.state.hedging.params.get(2).copied().flatten();
        let valid = entry.zip(exit).is_some_and(|(entry, exit)| {
            if is_ratio_strategy(&h.strategy) {
                entry > Decimal::ZERO && exit > entry
            } else {
                entry > exit
                    && [entry, exit]
                        .into_iter()
                        .all(|v| (-Decimal::from(1000)..=Decimal::from(1000)).contains(&v))
            }
        });
        if !valid || !preview.execution.is_valid() {
            return Err(ApiError::bad_request(
                "adjustment_invalid",
                "定时调整后的开平阈值或交易金额无效。",
            ));
        }
    }
    Ok(())
}

fn validate_execution_controls(
    stop_loss: Option<Decimal>,
    ab_first: Option<EpisodeLeg>,
    percentages: [Decimal; 4],
    long: &HedgingLeg,
    short: &HedgingLeg,
    ratio_strategy: bool,
) -> Result<(), ApiError> {
    if stop_loss.is_some_and(|value| {
        if ratio_strategy {
            value <= Decimal::ZERO
        } else {
            !(-Decimal::from(1000)..=Decimal::from(1000)).contains(&value)
        }
    }) {
        return Err(ApiError::bad_request(
            "stop_loss_invalid",
            "普通止损须在 -1000 到 1000 bps 之间；比值止损必须大于 0。",
        ));
    }
    if percentages
        .into_iter()
        .any(|value| !(Decimal::ZERO..=Decimal::from(100_u32)).contains(&value))
    {
        return Err(ApiError::bad_request(
            "execution_risk_threshold_invalid",
            "风险阈值必须在 0 到 100 之间，0 表示禁用。",
        ));
    }
    let is_spot = |leg: &HedgingLeg| {
        PairMarketKind::from_market_type(leg.market_type) == PairMarketKind::Spot
    };
    if ab_first.is_some() && (ratio_strategy || !is_spot(long)) {
        return Err(ApiError::bad_request(
            "ab_first_invalid",
            "A/B 首腿偏好只支持 SF 或 SS 策略。",
        ));
    }
    if ab_first.is_some()
        && !(is_spot(long)
            && matches!(
                PairMarketKind::from_market_type(short.market_type),
                PairMarketKind::Spot | PairMarketKind::Contract
            ))
    {
        return Err(ApiError::bad_request(
            "ab_first_invalid",
            "A/B 首腿偏好只支持 A 为现货的 SF 或 SS 策略。",
        ));
    }
    Ok(())
}

fn validate_hedging_combination(
    long: &HedgingLeg,
    short: &HedgingLeg,
    details: Option<serde_json::Value>,
) -> Result<(), ApiError> {
    if long == short {
        let error = ApiError::bad_request(
            "hedging_combination_invalid",
            "两腿不能指向同一个账户、市场和交易品种。",
        );
        return Err(match details {
            Some(details) => error.with_details(details),
            None => error,
        });
    }
    Ok(())
}

fn apply_hedging_update(
    current: &Hedging,
    request: &UpdateHedgingRequest,
    long: &HedgingLeg,
    short: &HedgingLeg,
) -> Hedging {
    let mut next = current.clone();
    next.long = long.clone();
    next.short = short.clone();
    next.quantity = if request.swap_legs || next.long != current.long || next.short != current.short
    {
        // A new exact trading surface cannot inherit a target calculated for the old one.
        Decimal::ZERO
    } else {
        request.quantity
    };
    next.scale = if is_ratio_strategy(&request.strategy) {
        current.scale
    } else {
        request.scale
    };
    next.status = request.status;
    next.strategy.clone_from(&request.strategy);
    next.params = if is_ratio_strategy(&request.strategy) {
        FuturesRatioConfig::from_params(&request.params).map_or_else(
            || request.params.clone(),
            |config| config.params(request.params[0].unwrap_or_default()),
        )
    } else {
        request.params.clone()
    };
    if let Some(ladder) = &request.position_ladder {
        next.position_ladder.clone_from(ladder);
    }
    next
}

fn validate_position_ladder(
    ladder: Option<&arb_domain::PositionLadder>,
    futures_ratio: bool,
    maximum: Decimal,
) -> Result<(), ApiError> {
    if ladder.is_some_and(|ladder| !ladder.is_valid(futures_ratio, maximum)) {
        return Err(ApiError::bad_request(
            "position_ladder_invalid",
            "阶梯每侧最多 500 档：开仓金额递增、清仓金额递减，金额非负且不超过总仓位上限；普通开仓价差递增、清仓递减，期汇比值方向相反且必须为正。",
        ));
    }
    Ok(())
}

fn log_hedging_update(
    id: &str,
    actor: &str,
    previous_status: HedgingStatus,
    requested_status: HedgingStatus,
    stored: &StoredHedging,
    swapped: bool,
) {
    tracing::info!(
        event = "hedging.status.persisted",
        hedging = %id,
        source = "control-update",
        actor,
        previous_status = previous_status.as_str(),
        requested_status = requested_status.as_str(),
        stored_status = stored.hedging.status.as_str(),
        "Hedging 状态已持久化"
    );
    if swapped {
        tracing::info!(
            event = "hedging.legs.swapped",
            hedging = %id,
            source = "control-update",
            actor,
            long = %stored.hedging.long.storage_key(),
            short = %stored.hedging.short.storage_key(),
            "Hedging 两腿随表单保存原子互换"
        );
    }
}

async fn sync_changed_hedging(
    state: &ControlApiState,
    id: &str,
    changed: bool,
) -> Result<(), ApiError> {
    if changed {
        state
            .hedging_runtime
            .sync_card_settings(id)
            .await
            .map_err(ApiError::internal)?;
    }
    Ok(())
}

pub(super) async fn delete_hedging(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    // 删除先落 ControlState，再停止 HedgingRuntime；停止是幂等的，之后新请求不会再从
    // 持久化定义恢复该 Hedging。
    state
        .control_state
        .delete_hedging(&id)
        .await
        .map_err(map_control_state_error)?;
    state.hedging_runtime.stop(&id).await;
    Ok(StatusCode::NO_CONTENT)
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

#[derive(Debug, Deserialize)]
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

#[derive(Debug, Deserialize)]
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

pub(super) fn validate_notional_execution(
    settings: HedgingNotionalExecutionSettings,
) -> Result<(), ApiError> {
    if !settings.is_valid() {
        return Err(ApiError::bad_request(
            "notional_execution_invalid",
            "最大仓位金额必须大于 0。",
        ));
    }
    Ok(())
}

fn validate_order_notionals(minimum: Decimal, maximum: Decimal) -> Result<(), ApiError> {
    if !(HedgingExecutionSettings {
        min_order_notional: minimum,
        max_order_notional: maximum,
        ..HedgingExecutionSettings::default()
    })
    .is_valid()
    {
        return Err(ApiError::bad_request(
            "order_notional_invalid",
            "单笔最小金额必须大于 0 且不超过单笔最大金额。",
        ));
    }
    Ok(())
}

fn update_execution_settings(
    request: &UpdateHedgingRequest,
    current: &HedgingRecord,
    long: &HedgingLeg,
    short: &HedgingLeg,
) -> Result<HedgingExecutionSettings, ApiError> {
    let notional = HedgingNotionalExecutionSettings {
        max_position_notional: request.max_position_notional,
    };
    validate_notional_execution(notional)?;
    let min_order_notional = request
        .min_order_notional
        .unwrap_or(current.execution.min_order_notional);
    let max_order_notional = request
        .max_order_notional
        .unwrap_or(current.execution.max_order_notional);
    validate_order_notionals(min_order_notional, max_order_notional)?;
    let long_default = existing_or_default_leverage(current, long);
    let short_default = existing_or_default_leverage(current, short);
    let disable_open = request
        .disable_open
        .unwrap_or(current.execution.disable_open);
    let disable_close = request
        .disable_close
        .unwrap_or(current.execution.disable_close);
    let stop_loss = request.stop_loss.unwrap_or(current.execution.stop_loss);
    let full_to_disable_open = request
        .full_to_disable_open
        .unwrap_or(current.execution.full_to_disable_open);
    let ab_first = request.ab_first.unwrap_or(current.execution.ab_first);
    let mmr_forbid_open = request
        .mmr_forbid_open
        .unwrap_or(current.execution.mmr_forbid_open);
    let mmr_force_reduce = request
        .mmr_force_reduce
        .unwrap_or(current.execution.mmr_force_reduce);
    let liq_forbid_open = request
        .liq_forbid_open
        .unwrap_or(current.execution.liq_forbid_open);
    let liq_force_reduce = request
        .liq_force_reduce
        .unwrap_or(current.execution.liq_force_reduce);
    validate_execution_controls(
        stop_loss,
        ab_first,
        [
            mmr_forbid_open,
            mmr_force_reduce,
            liq_forbid_open,
            liq_force_reduce,
        ],
        long,
        short,
        is_ratio_strategy(&request.strategy),
    )?;
    Ok(HedgingExecutionSettings {
        card_options: request
            .card_options
            .unwrap_or(current.execution.card_options),
        disable_open,
        disable_close,
        stop_loss,
        full_to_disable_open,
        stop_after_round: request
            .stop_after_round
            .unwrap_or(current.execution.stop_after_round),
        ab_first,
        mode: request.execution_mode.unwrap_or(current.execution.mode),
        notional: Some(notional),
        min_order_notional,
        max_order_notional,
        long_leverage: configured_leverage(long, request.long_leverage, long_default)?,
        short_leverage: configured_leverage(short, request.short_leverage, short_default)?,
        mmr_forbid_open,
        mmr_force_reduce,
        liq_forbid_open,
        liq_force_reduce,
        long_slippage_ticks: request.slippage_ticks,
        short_slippage_ticks: request.slippage_ticks,
    })
}

fn existing_or_default_leverage(current: &HedgingRecord, leg: &HedgingLeg) -> Option<Decimal> {
    if leg == &current.state.hedging.long {
        current.execution.long_leverage
    } else if leg == &current.state.hedging.short {
        current.execution.short_leverage
    } else if super::leverage_api::supports_leverage(leg.market_type) {
        Some(Decimal::ONE)
    } else {
        None
    }
}

fn configured_leverage(
    leg: &HedgingLeg,
    requested: Option<Decimal>,
    fallback: Option<Decimal>,
) -> Result<Option<Decimal>, ApiError> {
    if !super::leverage_api::supports_leverage(leg.market_type) {
        if requested.is_some() {
            return Err(ApiError::bad_request(
                "leverage_unsupported",
                "此市场不支持合约杠杆设置。",
            ));
        }
        return Ok(None);
    }
    let leverage = requested.or(fallback);
    let settings = HedgingExecutionSettings {
        long_leverage: leverage,
        ..HedgingExecutionSettings::default()
    };
    if !settings.is_valid() || requested.is_some_and(|value| value.fract() != Decimal::ZERO) {
        return Err(ApiError::bad_request(
            "leverage_invalid",
            "杠杆倍数必须是大于等于 1 的整数。",
        ));
    }
    Ok(leverage)
}

async fn validate_selected_leverages(
    state: &ControlApiState,
    long: &HedgingLeg,
    short: &HedgingLeg,
    long_leverage: Option<Decimal>,
    short_leverage: Option<Decimal>,
) -> Result<(), ApiError> {
    async fn validate(
        state: &ControlApiState,
        leg: &HedgingLeg,
        value: Option<Decimal>,
    ) -> Result<(), ApiError> {
        let Some(value) = value else { return Ok(()) };
        let limits = super::leverage_api::leverage_limits(state, leg).await?;
        if !limits.contains(value) {
            return Err(ApiError::bad_request(
                "leverage_out_of_range",
                format!(
                    "{} 的杠杆范围为 {}–{}×，步长 {}。",
                    leg.instrument, limits.min, limits.max, limits.step
                ),
            ));
        }
        Ok(())
    }
    tokio::try_join!(
        validate(state, long, long_leverage),
        validate(state, short, short_leverage)
    )?;
    Ok(())
}

async fn validate_amount_pair_assets(
    state: &ControlApiState,
    long: &HedgingLeg,
    short: &HedgingLeg,
) -> Result<(), ApiError> {
    let long_pair = state
        .pair_catalog
        .get(long.venue, long.market_type, &long.instrument)
        .await
        .ok_or_else(|| {
            ApiError::bad_request(
                "hedging_pair_not_found",
                format!("币对目录中找不到 {}。", long.instrument),
            )
        })?;
    let short_pair = state
        .pair_catalog
        .get(short.venue, short.market_type, &short.instrument)
        .await
        .ok_or_else(|| {
            ApiError::bad_request(
                "hedging_pair_not_found",
                format!("币对目录中找不到 {}。", short.instrument),
            )
        })?;
    if arb_domain::position_amount_quote_unit(&long_pair.quote_asset, &short_pair.quote_asset)
        .is_none()
    {
        return Err(ApiError::bad_request(
            "hedging_quote_asset_mismatch",
            "两腿须有相同计价币，或同为 USD 稳定币（USDT/USDC/USD/FDUSD/USD1）；开平信号按实时汇率换算，金额仍按各腿原币计。",
        ));
    }
    Ok(())
}

pub(super) fn validate_hedging_leg(leg: &HedgingLeg) -> Result<(), ApiError> {
    // 保存时只验证系统是否实现了该市场；账户当前是否就绪由运行时健康投影处理。Long/Short
    // 是用户选择的执行方向，不能再用产品类别为用户建立第二套组合准入规则。
    if arb_domain::arbitern_market_capabilities(leg.venue, leg.market_type).is_none() {
        return Err(ApiError::bad_request(
            "unknown_market",
            format!("{} 不是本项目支持的交易市场。", leg.instrument),
        ));
    }
    Ok(())
}

fn hedging_keyword(hedging: &Hedging, display_name: &str) -> String {
    let name = display_name
        .chars()
        .map(|character| {
            if character.is_whitespace() {
                '_'
            } else {
                character
            }
        })
        .collect::<String>();
    format!(
        "{}|{}|{}|{}|{}|{}|{}",
        name,
        hedging.long.venue.as_str(),
        hedging.long.market_type.as_str(),
        hedging.long.instrument,
        hedging.short.venue.as_str(),
        hedging.short.market_type.as_str(),
        hedging.short.instrument,
    )
    .to_lowercase()
}

fn validate_hedging_display_name(display_name: &str) -> Result<(), ApiError> {
    if display_name.trim() != display_name
        || display_name.is_empty()
        || display_name.chars().count() > 128
        || display_name.chars().any(char::is_control)
    {
        return Err(ApiError::bad_request(
            "hedging_name_invalid",
            "策略名字必须是 1-128 个字符，且首尾不能包含空格。",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
            apply_hedging_update(&current, &omitted, &current.long, &current.short).position_ladder,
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
            apply_hedging_update(&current, &cleared, &current.long, &current.short).position_ladder,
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
            apply_hedging_update(&current, &replaced, &current.long, &current.short)
                .position_ladder,
            Some(replacement)
        );
    }

    #[test]
    fn position_ladder_api_reuses_domain_order_and_cap_validation() {
        use arb_domain::{MAX_POSITION_LADDER_STEPS, PositionLadder, PositionLadderStep};

        let maximum = Decimal::from(300);
        let valid = PositionLadder {
            open: vec![
                PositionLadderStep {
                    threshold: Decimal::from(100),
                    target_notional: Decimal::from(100),
                },
                PositionLadderStep {
                    threshold: Decimal::from(200),
                    target_notional: Decimal::from(200),
                },
            ],
            close: Vec::new(),
        };
        assert!(valid.is_valid(false, maximum));
        assert!(validate_position_ladder(Some(&valid), false, maximum).is_ok());

        let mut unordered = valid.clone();
        unordered.open[1].threshold = unordered.open[0].threshold;
        assert!(!unordered.is_valid(false, maximum));
        assert_eq!(
            validate_position_ladder(Some(&unordered), false, maximum)
                .unwrap_err()
                .code,
            "position_ladder_invalid"
        );

        let capped = PositionLadder {
            open: (0..=MAX_POSITION_LADDER_STEPS)
                .map(|index| PositionLadderStep {
                    threshold: Decimal::from(u32::try_from(index).unwrap()),
                    target_notional: Decimal::from(u32::try_from(index).unwrap()),
                })
                .collect(),
            close: Vec::new(),
        };
        assert!(!capped.is_valid(
            false,
            Decimal::from(u32::try_from(MAX_POSITION_LADDER_STEPS).unwrap())
        ));
        assert_eq!(
            validate_position_ladder(
                Some(&capped),
                false,
                Decimal::from(u32::try_from(MAX_POSITION_LADDER_STEPS).unwrap())
            )
            .unwrap_err()
            .code,
            "position_ladder_invalid"
        );
    }

    #[test]
    fn futures_ratio_accepts_distinct_contracts_but_rejects_spot_and_invalid_ratios() {
        let config = FuturesRatioConfig {
            entry_ratio: Decimal::from(40),
            exit_ratio: Decimal::from(42),
            position_value_ratio: Decimal::ONE,
            regression_ratio: None,
        };
        let long = HedgingLeg {
            venue: arb_domain::Venue::Binance,
            market_type: arb_domain::MarketType::UsdmFutures,
            instrument: "XAUUSDT".into(),
            account_id: "test".into(),
        };
        let short = HedgingLeg {
            instrument: "CLUSDT".into(),
            ..long.clone()
        };
        assert!(validate_ratio_strategy(config, &long, &short).is_ok());
        assert!(validate_hedging_combination(&long, &short, None).is_ok());
        assert!(validate_hedging_combination(&long, &long, None).is_err());
        assert!(
            validate_ratio_strategy(
                config,
                &long,
                &HedgingLeg {
                    market_type: arb_domain::MarketType::Spot,
                    ..short.clone()
                },
            )
            .is_err()
        );
        assert!(
            validate_ratio_strategy(
                FuturesRatioConfig {
                    exit_ratio: config.entry_ratio,
                    ..config
                },
                &long,
                &short,
            )
            .is_err()
        );
        assert_eq!(
            validate_ratio_strategy(
                FuturesRatioConfig {
                    position_value_ratio: Decimal::new(9, 2),
                    ..config
                },
                &long,
                &short,
            )
            .unwrap_err()
            .code,
            "futures_ratio_position_value_ratio_invalid"
        );
        assert!(
            validate_ratio_strategy(
                FuturesRatioConfig {
                    position_value_ratio: Decimal::TWO,
                    ..config
                },
                &long,
                &short,
            )
            .is_ok()
        );
        assert!(
            validate_ratio_strategy(
                FuturesRatioConfig {
                    position_value_ratio: Decimal::from(10),
                    ..config
                },
                &long,
                &short,
            )
            .is_ok()
        );
    }

    #[test]
    fn spot_ratio_requires_spot_contract_order_and_default_value_ratio() {
        let config = FuturesRatioConfig {
            entry_ratio: Decimal::from(40),
            exit_ratio: Decimal::from(42),
            position_value_ratio: Decimal::ONE,
            regression_ratio: None,
        };
        let spot = HedgingLeg {
            venue: arb_domain::Venue::Binance,
            market_type: arb_domain::MarketType::Spot,
            instrument: "XAUUSDT".into(),
            account_id: "test".into(),
        };
        let contract = HedgingLeg {
            market_type: arb_domain::MarketType::UsdmFutures,
            instrument: "XAUUSDT".into(),
            ..spot.clone()
        };
        assert_eq!(
            validate_ratio_strategy(config, &spot, &contract).unwrap(),
            SPOT_RATIO_STRATEGY_ID
        );
        assert_eq!(
            validate_ratio_strategy(
                FuturesRatioConfig {
                    position_value_ratio: Decimal::TWO,
                    ..config
                },
                &spot,
                &contract,
            )
            .unwrap_err()
            .code,
            "spot_ratio_position_value_ratio_invalid"
        );
        assert_eq!(
            validate_ratio_strategy(config, &contract, &spot)
                .unwrap_err()
                .code,
            "futures_ratio_market_invalid"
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

        let (long, short) = resolve_update_legs(&current, &request).unwrap();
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
            resolve_update_legs(&current, &request).unwrap_err().code,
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
            resolve_update_legs(&current, &request).unwrap_err().code,
            "hedging_legs_ambiguous"
        );

        let mut unsupported = base.clone();
        unsupported["long"] =
            json!({"market": "not-a-market", "pair": "ETHUSDT", "account": "bybit"});
        unsupported["short"] =
            json!({"market": "bitget-futures", "pair": "ETHUSDT", "account": "bitget"});
        let request: UpdateHedgingRequest = serde_json::from_value(unsupported).unwrap();
        assert_eq!(
            resolve_update_legs(&current, &request).unwrap_err().code,
            "invalid_formula_evaluation"
        );

        let mut duplicate = base;
        duplicate["long"] =
            json!({"market": "bybit-futures", "pair": "ETHUSDT", "account": "bybit"});
        duplicate["short"] = duplicate["long"].clone();
        let request: UpdateHedgingRequest = serde_json::from_value(duplicate).unwrap();
        assert_eq!(
            resolve_update_legs(&current, &request).unwrap_err().code,
            "hedging_combination_invalid"
        );
    }

    #[test]
    fn hedging_search_keyword_uses_display_name_instead_of_stable_id() {
        let hedging = Hedging {
            id: "7c8209cf-6d8f-4dd6-ab27-122f5c8301ba".into(),
            long: HedgingLeg {
                venue: super::super::Venue::Binance,
                market_type: super::super::MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                account_id: "main".into(),
            },
            short: HedgingLeg {
                venue: super::super::Venue::Okx,
                market_type: super::super::MarketType::Swap,
                instrument: "BTC-USDT-SWAP".into(),
                account_id: "okx-main".into(),
            },
            scale: Decimal::ONE,
            quantity: Decimal::ZERO,
            status: HedgingStatus::Disabled,
            strategy: SPREAD_THRESHOLD_POSITION_STRATEGY_ID.into(),
            params: Vec::new(),
            position_ladder: None,
            created_at_ns: 1,
        };

        let keyword = hedging_keyword(&hedging, "BTC 跨市场");
        assert!(keyword.starts_with("btc_跨市场|"));
        assert!(!keyword.contains(&hedging.id));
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

        let (candidate_long, candidate_short) = resolve_update_legs(&current, &request).unwrap();
        let next = apply_hedging_update(&current, &request, &candidate_long, &candidate_short);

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
            &request,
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
            &request,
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
            &request,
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
            &request,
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
                    .unwrap_err()
                    .code,
                "leverage_unsupported"
            );
        }
        request.long_leverage = Some(Decimal::ZERO);
        assert!(
            update_execution_settings(
                &request,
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
        let (long, short) = resolve_update_legs(&current, &request).unwrap();
        let next = apply_hedging_update(&current, &request, &long, &short);

        assert_eq!(next.id, current.id);
        assert_eq!(next.created_at_ns, current.created_at_ns);
        assert_eq!(next.quantity, Decimal::ZERO);
        assert_eq!(next.long.instrument, "ETHUSDT");
        assert_eq!(next.short.instrument, "BTCUSDT");
    }

    #[test]
    fn configured_leverage_rejects_fractional_input_without_rounding_legacy_values() {
        let leg = HedgingLeg {
            venue: super::super::Venue::Bybit,
            market_type: super::super::MarketType::Futures,
            instrument: "BTCUSDT".into(),
            account_id: "test-account".into(),
        };
        let fractional = Decimal::new(125, 2);
        assert_eq!(
            configured_leverage(&leg, Some(fractional), None)
                .unwrap_err()
                .code,
            "leverage_invalid"
        );
        // Omitted fields preserve legacy values; changing the policy must not round live settings.
        assert_eq!(
            configured_leverage(&leg, None, Some(fractional)).unwrap(),
            Some(fractional)
        );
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
