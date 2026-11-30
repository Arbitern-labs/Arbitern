//! Episode 查询、事实流和 Episode 相关协议 DTO，并共享收益字段投影。
//!
//! 本模块负责控制面 Episode 资源的读取与序列化，并在单次资金费页面投影中缓存 Episode。
//! 历史利润的计价币或 USDT/USDC 名义汇总单位来自持久币对目录，不依赖仍在订阅的行情元数据。
//! 账本写入、对冲执行和运行时生命周期由相邻服务负责。

use super::{
    ApiError, ControlApiState, Decimal, Deserialize, Episode, EpisodeCursor, EpisodeEventCursor,
    EpisodeEventQuery, EpisodeFill, EpisodeFillPage, EpisodeFunding, EpisodeFundingPage,
    EpisodeQuery, EpisodeStatus, Future, HashMap, HedgingLeg, Json, PairCatalogEntry, Path, Query,
    RawQuery, Result, Serialize, State, TickType, TradeFill, arbitern_formula_market_id,
    arbitern_formula_market_route, arbitern_milliseconds_to_nanoseconds,
    arbitern_nanoseconds_to_milliseconds, decode_arbitern_cursor, encode_arbitern_cursor, json,
    map_control_state_error, map_episode_state_error, normalized_decimal_json, parse_query_limit,
    raw_query_pairs, reject_unknown_query_fields, take_array_query_values, take_single_query_value,
    unix_timestamp_ns,
};

#[derive(Debug, Default)]
pub(super) struct EpisodeListQuery {
    search: String,
    hedging: Option<String>,
    statuses: Vec<EpisodeStatus>,
    cursor: Option<EpisodeCursor>,
    limit: usize,
}

impl EpisodeListQuery {
    pub(super) fn from_raw(raw: Option<&str>) -> Result<Self, ApiError> {
        let pairs = raw_query_pairs(raw);
        reject_unknown_query_fields(
            &pairs,
            &["search", "hedging", "statuses", "cursor", "limit"],
        )?;
        let statuses = take_array_query_values(&pairs, "statuses")?
            .iter()
            .map(|value| parse_episode_status(value))
            .collect::<Result<Vec<_>, _>>()?;
        let cursor = decode_arbitern_cursor::<EpisodeCursorWire>(
            take_single_query_value(&pairs, "cursor")?,
            "Episode",
        )?
        .map(EpisodeCursor::try_from)
        .transpose()?;
        Ok(Self {
            search: take_single_query_value(&pairs, "search")?.unwrap_or_default(),
            hedging: take_single_query_value(&pairs, "hedging")?.filter(|value| !value.is_empty()),
            statuses,
            cursor,
            limit: parse_query_limit(take_single_query_value(&pairs, "limit")?, 20)?,
        })
    }

    pub(super) fn into_domain(self) -> Result<EpisodeQuery, ApiError> {
        let query = EpisodeQuery {
            search: self.search,
            statuses: self.statuses,
            hedging: self.hedging,
            cursor: self.cursor,
            limit: self.limit,
        };
        if !query.is_valid() {
            return Err(ApiError::bad_request(
                "invalid_episode_query",
                "Episode 筛选、游标或分页大小无效。",
            ));
        }
        Ok(query)
    }
}

pub(super) async fn list_episodes(
    State(state): State<ControlApiState>,
    RawQuery(raw): RawQuery,
) -> Result<Json<EpisodePageView>, ApiError> {
    // Episode 查询只返回已投影的轮次摘要；腿级 Fill/Funding 由下方独立端点按完整 Leg
    // 复合游标读取，避免把一个轮次的所有事实塞进列表响应。
    let page = state
        .episode_state
        .query_episodes(EpisodeListQuery::from_raw(raw.as_deref())?.into_domain()?)
        .await
        .map_err(map_episode_state_error)?;
    let mut items = Vec::with_capacity(page.items.len());
    for episode in page.items {
        items.push(arbitern_episode_view(&state, episode).await?);
    }
    Ok(Json(EpisodePageView {
        items,
        cursor: page
            .cursor
            .map(|cursor| encode_arbitern_cursor(&EpisodeCursorWire::from(cursor)))
            .transpose()?,
    }))
}

pub(super) async fn get_episode(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<Json<EpisodeItemView>, ApiError> {
    let episode = state
        .episode_state
        .get_episode(&id)
        .await
        .map_err(map_episode_state_error)?;
    let item = match episode {
        Some(episode) => Some(arbitern_episode_view(&state, episode).await?),
        None => None,
    };
    Ok(Json(EpisodeItemView { item }))
}

pub(super) async fn list_episode_fills(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Query(query): Query<EpisodeEventListQuery>,
) -> Result<Json<EpisodeFactPage<EpisodeFillView>>, ApiError> {
    let page = state
        .episode_state
        .query_episode_fills(&id, query.into_domain()?)
        .await
        .map_err(map_episode_state_error)?;
    Ok(Json(fill_page_view(&state, page).await?))
}

pub(super) async fn list_episode_fundings(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Query(query): Query<EpisodeEventListQuery>,
) -> Result<Json<EpisodeFactPage<EpisodeFundingView>>, ApiError> {
    let page = state
        .episode_state
        .query_episode_fundings(&id, query.into_domain()?)
        .await
        .map_err(map_episode_state_error)?;
    Ok(Json(funding_page_view(&state, page).await?))
}

pub(super) async fn list_hedging_fills(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Query(query): Query<EpisodeEventListQuery>,
) -> Result<Json<EpisodeFactPage<EpisodeFillView>>, ApiError> {
    require_hedging(&state, &id).await?;
    let page = state
        .episode_state
        .query_hedging_fills(&id, query.into_domain()?)
        .await
        .map_err(map_episode_state_error)?;
    Ok(Json(fill_page_view(&state, page).await?))
}

pub(super) async fn list_hedging_fundings(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Query(query): Query<EpisodeEventListQuery>,
) -> Result<Json<EpisodeFactPage<EpisodeFundingView>>, ApiError> {
    require_hedging(&state, &id).await?;
    let page = state
        .episode_state
        .query_hedging_fundings(&id, query.into_domain()?)
        .await
        .map_err(map_episode_state_error)?;
    Ok(Json(funding_page_view(&state, page).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct HedgingOrderListQuery {
    limit: Option<u32>,
}

/// 工作台底部“订单”标签的一行：本地订单意图（腿、方向、数量、限价、只减仓）与交易所最新状态。
#[derive(Debug, Serialize)]
pub(super) struct HedgingOrderView {
    client_order_id: String,
    venue_order_id: Option<String>,
    side: &'static str,
    direction: &'static str,
    quantity: serde_json::Value,
    price: serde_json::Value,
    reduce_only: bool,
    status: &'static str,
    filled_quantity: Option<serde_json::Value>,
    average_price: Option<serde_json::Value>,
    code: Option<String>,
    message: Option<String>,
    created_at: i64,
}

#[derive(Debug, Serialize)]
pub(super) struct HedgingOrderPage {
    items: Vec<HedgingOrderView>,
}

/// 没有任何交易所状态回报超过这个时长的订单显示为“未确认”，与未知订单至少 4.8 秒后按原单查询的语义一致。
const ORDER_UNCONFIRMED_AFTER_MS: i64 = 4_800;

/// 只读订单历史：按卡片归属读取账本里的订单意图与最新状态，不参与任何执行决策。
pub(super) async fn list_hedging_orders(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Query(query): Query<HedgingOrderListQuery>,
) -> Result<Json<HedgingOrderPage>, ApiError> {
    require_hedging(&state, &id).await?;
    let limit = query.limit.unwrap_or(100);
    if !(1..=500).contains(&limit) {
        return Err(ApiError::bad_request(
            "invalid_query",
            "limit 必须为 1..=500。",
        ));
    }
    let records = state
        .ledger
        .hedging_orders(&id, limit)
        .await
        .map_err(|error| ApiError::internal(anyhow::anyhow!(error)))?;
    let now_ms =
        arbitern_nanoseconds_to_milliseconds(unix_timestamp_ns().map_err(ApiError::internal)?);
    let items = records
        .into_iter()
        .filter_map(|record| {
            let arb_domain::LedgerFact::OrderIntent(intent) = &record.intent.event.fact else {
                return None;
            };
            let created_at =
                arbitern_nanoseconds_to_milliseconds(record.intent.event.occurred_at_ns);
            let leg = intent.ownership.as_ref().map(|owner| owner.leg);
            let status = match record.latest_state.as_ref().map(|state| state.status) {
                None if now_ms - created_at >= ORDER_UNCONFIRMED_AFTER_MS => "unknown",
                None | Some(arb_domain::OrderStatus::Pending | arb_domain::OrderStatus::Open) => {
                    "pending"
                }
                Some(arb_domain::OrderStatus::PartiallyFilled) => "partially_filled",
                Some(arb_domain::OrderStatus::Filled) => "filled",
                Some(arb_domain::OrderStatus::Cancelled | arb_domain::OrderStatus::Expired) => {
                    "cancelled"
                }
                Some(arb_domain::OrderStatus::Rejected) => "rejected",
            };
            let latest = record.latest_state.as_ref();
            Some(HedgingOrderView {
                client_order_id: intent.client_order_id.as_str().to_owned(),
                venue_order_id: latest.and_then(|state| state.venue_order_id.clone()),
                side: if leg == Some(arb_domain::EpisodeLeg::Short) {
                    "short"
                } else {
                    "long"
                },
                direction: if intent.side == arb_domain::OrderSide::Buy {
                    "buy"
                } else {
                    "sell"
                },
                quantity: normalized_decimal_json(intent.quantity),
                price: normalized_decimal_json(intent.limit_price),
                reduce_only: intent.reduce_only,
                status,
                filled_quantity: latest.map(|state| normalized_decimal_json(state.filled_quantity)),
                average_price: latest
                    .and_then(|state| state.average_fill_price)
                    .map(normalized_decimal_json),
                code: None,
                message: latest.and_then(|state| state.reason.clone()),
                created_at,
            })
        })
        .collect();
    Ok(Json(HedgingOrderPage { items }))
}

pub(super) async fn require_hedging(state: &ControlApiState, id: &str) -> Result<(), ApiError> {
    if state
        .control_state
        .load_hedging(id)
        .await
        .map_err(map_control_state_error)?
        .is_none()
    {
        return Err(ApiError::not_found("hedging_not_found", "Hedging 不存在。")
            .with_details(json!({"id": id})));
    }
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EpisodeView {
    episode: ArbiternEpisodeWire,
    quote_asset: Option<String>,
    long_pair: Option<ArbiternPairView>,
    short_pair: Option<ArbiternPairView>,
    long_last_price: Option<serde_json::Value>,
    short_last_price: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ArbiternPairView {
    pub(super) id: String,
    pub(super) market: String,
    pub(super) name: String,
    capabilities: ArbiternPairCapabilitiesView,
    base: String,
    quote: String,
    settle: String,
    tick_size: serde_json::Value,
    lot_size: serde_json::Value,
    min_notional: serde_json::Value,
    group: ArbiternPairGroupView,
    #[serde(skip_serializing_if = "Option::is_none")]
    reality: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokenized: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wsname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_size: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ArbiternPairCapabilitiesView {
    trade: ArbiternTradeCapabilitiesView,
    settles_funding: bool,
    reduce_exempt_min_notional: bool,
    candles: ArbiternCandleCapabilitiesView,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)] // arbitern exposes four independent trade flags.
pub(super) struct ArbiternTradeCapabilitiesView {
    open_long: bool,
    close_long: bool,
    open_short: bool,
    close_short: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)] // arbitern exposes four independent candle flags.
pub(super) struct ArbiternCandleCapabilitiesView {
    last_price: bool,
    mark_price: bool,
    index_price: bool,
    premium_index: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct ArbiternPairGroupView {
    name: String,
    underlying: arb_domain::PairUnderlying,
    divider: serde_json::Value,
}

pub(super) fn arbitern_candle_capabilities(market: &str) -> ArbiternCandleCapabilitiesView {
    let stock = matches!(market, "binance-stock" | "gate-stock");
    let futures = market.ends_with("-futures");
    let mark_and_index = matches!(
        market,
        "binance-futures"
            | "bybit-futures"
            | "bitget-futures"
            | "gate-futures"
            | "okx-futures"
            | "aster-futures"
            | "kraken-futures"
            | "gate-crossex-futures"
    );
    let premium = matches!(
        market,
        "binance-futures" | "bybit-futures" | "gate-futures" | "gate-crossex-futures"
    );
    ArbiternCandleCapabilitiesView {
        last_price: !stock,
        mark_price: futures && mark_and_index,
        index_price: futures && mark_and_index,
        premium_index: futures && premium,
    }
}

pub(super) async fn arbitern_pair_view(
    state: &ControlApiState,
    pair: PairCatalogEntry,
) -> Result<Option<ArbiternPairView>, ApiError> {
    let Some(market) = arbitern_formula_market_id(pair.venue, pair.market_type) else {
        return Ok(None);
    };
    let pair_key = arb_domain::market_pair(pair.venue, pair.market_type, &pair.instrument);
    let Some(metadata) = state.market_store.instrument(&pair_key).await else {
        return Ok(None);
    };
    let Some(capabilities) = arb_domain::arbitern_market_capabilities(pair.venue, pair.market_type)
    else {
        return Ok(None);
    };
    let tick_size = metadata.price_tick.unwrap_or(Decimal::ZERO);
    let lot_size = metadata
        .quantity_step
        .or(metadata.min_quantity)
        .unwrap_or(Decimal::ZERO);
    let min_notional = metadata.min_notional.unwrap_or(Decimal::ZERO);
    let min_size = matches!(market, "gate-stock" | "gate-crossex-spot")
        .then(|| metadata.min_quantity.map(normalized_decimal_json))
        .flatten();
    Ok(Some(ArbiternPairView {
        id: pair.instrument,
        market: market.into(),
        name: pair.name,
        capabilities: ArbiternPairCapabilitiesView {
            trade: ArbiternTradeCapabilitiesView {
                open_long: capabilities.open_long,
                close_long: capabilities.close_long,
                open_short: capabilities.open_short,
                close_short: capabilities.close_short,
            },
            settles_funding: market.ends_with("-futures"),
            reduce_exempt_min_notional: capabilities.reduce_exempt_min_notional,
            candles: arbitern_candle_capabilities(market),
        },
        base: pair.base_asset,
        quote: pair.quote_asset.clone(),
        settle: metadata.settle_asset.clone().unwrap_or(pair.quote_asset),
        tick_size: normalized_decimal_json(tick_size),
        lot_size: normalized_decimal_json(lot_size),
        min_notional: normalized_decimal_json(min_notional),
        group: ArbiternPairGroupView {
            name: pair.group.name,
            underlying: pair.group.underlying,
            divider: normalized_decimal_json(pair.group.divider),
        },
        reality: pair.reality,
        tokenized: pair.tokenized,
        wsname: pair.wsname,
        min_size,
    }))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EpisodeAccountingWire {
    long_cash_flow: serde_json::Value,
    long_basis_notional: Option<serde_json::Value>,
    long_fee: Option<serde_json::Value>,
    long_funding: Option<serde_json::Value>,
    short_cash_flow: serde_json::Value,
    short_basis_notional: Option<serde_json::Value>,
    short_fee: Option<serde_json::Value>,
    short_funding: Option<serde_json::Value>,
}

impl From<&Episode> for EpisodeAccountingWire {
    fn from(episode: &Episode) -> Self {
        Self {
            long_cash_flow: normalized_decimal_json(episode.long_cash_flow),
            long_basis_notional: episode.long_basis_notional.map(normalized_decimal_json),
            long_fee: episode.long_fee.map(normalized_decimal_json),
            long_funding: episode.long_funding.map(normalized_decimal_json),
            short_cash_flow: normalized_decimal_json(episode.short_cash_flow),
            short_basis_notional: episode.short_basis_notional.map(normalized_decimal_json),
            short_fee: episode.short_fee.map(normalized_decimal_json),
            short_funding: episode.short_funding.map(normalized_decimal_json),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ArbiternEpisodeWire {
    id: String,
    hedging: String,
    long: ArbiternLegWire,
    short: ArbiternLegWire,
    status: EpisodeStatus,
    open_time: i64,
    close_time: Option<i64>,
    #[serde(flatten)]
    accounting: EpisodeAccountingWire,
    long_base_fee: serde_json::Value,
    long_open_quantity: serde_json::Value,
    long_open_notional: serde_json::Value,
    long_close_quantity: serde_json::Value,
    long_close_notional: serde_json::Value,
    long_peak_quantity: serde_json::Value,
    long_peak_notional: serde_json::Value,
    long_count: u64,
    short_base_fee: serde_json::Value,
    short_open_quantity: serde_json::Value,
    short_open_notional: serde_json::Value,
    short_close_quantity: serde_json::Value,
    short_close_notional: serde_json::Value,
    short_open_scaled_quantity: Option<serde_json::Value>,
    short_close_scaled_quantity: Option<serde_json::Value>,
    short_peak_scaled_quantity: Option<serde_json::Value>,
    short_peak_quantity: serde_json::Value,
    short_peak_notional: serde_json::Value,
    short_count: u64,
}

impl TryFrom<Episode> for ArbiternEpisodeWire {
    type Error = ApiError;

    fn try_from(episode: Episode) -> Result<Self, Self::Error> {
        let accounting = EpisodeAccountingWire::from(&episode);
        Ok(Self {
            id: episode.id,
            hedging: episode.hedging,
            long: episode.long.try_into()?,
            short: episode.short.try_into()?,
            status: episode.status,
            open_time: arbitern_nanoseconds_to_milliseconds(episode.open_time_ns),
            close_time: episode
                .close_time_ns
                .map(arbitern_nanoseconds_to_milliseconds),
            accounting,
            long_base_fee: normalized_decimal_json(episode.long_base_fee),
            long_open_quantity: normalized_decimal_json(episode.long_open_quantity),
            long_open_notional: normalized_decimal_json(episode.long_open_notional),
            long_close_quantity: normalized_decimal_json(episode.long_close_quantity),
            long_close_notional: normalized_decimal_json(episode.long_close_notional),
            long_peak_quantity: normalized_decimal_json(episode.long_peak_quantity),
            long_peak_notional: normalized_decimal_json(episode.long_peak_notional),
            long_count: episode.long_count,
            short_base_fee: normalized_decimal_json(episode.short_base_fee),
            short_open_quantity: normalized_decimal_json(episode.short_open_quantity),
            short_open_notional: normalized_decimal_json(episode.short_open_notional),
            short_close_quantity: normalized_decimal_json(episode.short_close_quantity),
            short_close_notional: normalized_decimal_json(episode.short_close_notional),
            short_open_scaled_quantity: episode
                .short_open_scaled_quantity
                .map(normalized_decimal_json),
            short_close_scaled_quantity: episode
                .short_close_scaled_quantity
                .map(normalized_decimal_json),
            short_peak_scaled_quantity: episode
                .short_peak_scaled_quantity
                .map(normalized_decimal_json),
            short_peak_quantity: normalized_decimal_json(episode.short_peak_quantity),
            short_peak_notional: normalized_decimal_json(episode.short_peak_notional),
            short_count: episode.short_count,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EpisodeCursorWire {
    pub(super) open_time: i64,
    pub(super) id: String,
}

impl From<EpisodeCursor> for EpisodeCursorWire {
    fn from(cursor: EpisodeCursor) -> Self {
        Self {
            open_time: arbitern_nanoseconds_to_milliseconds(cursor.open_time_ns),
            id: cursor.id,
        }
    }
}

impl TryFrom<EpisodeCursorWire> for EpisodeCursor {
    type Error = ApiError;

    fn try_from(cursor: EpisodeCursorWire) -> Result<Self, Self::Error> {
        Ok(Self {
            open_time_ns: arbitern_milliseconds_to_nanoseconds(cursor.open_time, "openTime")?,
            id: cursor.id,
        })
    }
}

#[derive(Debug, Serialize)]
pub(super) struct EpisodePageView {
    items: Vec<EpisodeView>,
    cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct EpisodeItemView {
    pub(super) item: Option<EpisodeView>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct ArbiternLegWire {
    pub(super) market: String,
    pub(super) pair: String,
    pub(super) account: String,
}

impl TryFrom<HedgingLeg> for ArbiternLegWire {
    type Error = ApiError;

    fn try_from(leg: HedgingLeg) -> Result<Self, Self::Error> {
        let market = arbitern_formula_market_id(leg.venue, leg.market_type).ok_or_else(|| {
            ApiError::internal(anyhow::anyhow!(
                "episode references a non-arbitern market route {:?}:{:?}",
                leg.venue,
                leg.market_type
            ))
        })?;
        Ok(Self {
            market: market.into(),
            pair: leg.instrument,
            account: leg.account_id,
        })
    }
}

impl TryFrom<ArbiternLegWire> for HedgingLeg {
    type Error = ApiError;

    fn try_from(leg: ArbiternLegWire) -> Result<Self, Self::Error> {
        let (venue, market_type) = arbitern_formula_market_route(&leg.market)?;
        Ok(Self {
            venue,
            market_type,
            instrument: leg.pair,
            account_id: leg.account,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EpisodeEventCursorWire {
    timestamp: i64,
    leg: ArbiternLegWire,
    id: String,
}

impl TryFrom<EpisodeEventCursor> for EpisodeEventCursorWire {
    type Error = ApiError;

    fn try_from(cursor: EpisodeEventCursor) -> Result<Self, Self::Error> {
        Ok(Self {
            timestamp: arbitern_nanoseconds_to_milliseconds(cursor.timestamp_ns),
            leg: cursor.leg.try_into()?,
            id: cursor.id,
        })
    }
}

impl TryFrom<EpisodeEventCursorWire> for EpisodeEventCursor {
    type Error = ApiError;

    fn try_from(cursor: EpisodeEventCursorWire) -> Result<Self, Self::Error> {
        Ok(Self {
            timestamp_ns: arbitern_milliseconds_to_nanoseconds(cursor.timestamp, "timestamp")?,
            leg: cursor.leg.try_into()?,
            id: cursor.id,
        })
    }
}

#[derive(Debug, Serialize)]
pub(super) struct EpisodeFactPage<T> {
    items: Vec<T>,
    cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct EpisodeFillView {
    side: EpisodeStatusLeg,
    item: EpisodeFillItemView,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EpisodeFillItemView {
    pub(super) id: String,
    pub(super) order: String,
    pub(super) pair: String,
    pub(super) quantity: serde_json::Value,
    pub(super) price: serde_json::Value,
    pub(super) fee: serde_json::Value,
    pub(super) fee_asset: String,
    pub(super) reason: ArbiternFillReason,
    pub(super) timestamp: i64,
}

/// `arbitern` `exchange.fill` stream payload: the global fill, its concrete account leg and an optional
/// catalog display name. It is intentionally not wrapped in an Episode side.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExchangeFillStreamView {
    pub(super) fill: EpisodeFillItemView,
    pub(super) leg: ArbiternLegWire,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pair_name: Option<String>,
}

/// `arbitern` `exchange.alert` stream payload enriched with the same optional pair display name.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExchangeAlertStreamView {
    pub(super) leg: ArbiternLegWire,
    pub(super) stage: arb_domain::ExchangeAlertStage,
    pub(super) reason: String,
    pub(super) timestamp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pair_name: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct EpisodeFundingView {
    side: EpisodeStatusLeg,
    item: EpisodeFundingItemView,
}

#[derive(Debug, Serialize)]
pub(super) struct EpisodeFundingItemView {
    id: String,
    pair: String,
    amount: serde_json::Value,
    asset: String,
    timestamp: i64,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum EpisodeStatusLeg {
    Long,
    Short,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ArbiternFillReason {
    User,
    Liquidation,
    Adl,
    #[allow(dead_code)]
    Other,
}

impl From<arb_domain::AccountOrderCause> for ArbiternFillReason {
    fn from(reason: arb_domain::AccountOrderCause) -> Self {
        match reason {
            arb_domain::AccountOrderCause::Regular => Self::User,
            arb_domain::AccountOrderCause::Liquidation => Self::Liquidation,
            arb_domain::AccountOrderCause::AutoDeleveraging => Self::Adl,
        }
    }
}

impl From<arb_domain::EpisodeLeg> for EpisodeStatusLeg {
    fn from(leg: arb_domain::EpisodeLeg) -> Self {
        match leg {
            arb_domain::EpisodeLeg::Long => Self::Long,
            arb_domain::EpisodeLeg::Short => Self::Short,
        }
    }
}

pub(super) async fn arbitern_episode_view(
    state: &ControlApiState,
    episode: Episode,
) -> Result<EpisodeView, ApiError> {
    let status = episode.status;
    let long_pair = state
        .pair_catalog
        .get(
            episode.long.venue,
            episode.long.market_type,
            &episode.long.instrument,
        )
        .await;
    let short_pair = state
        .pair_catalog
        .get(
            episode.short.venue,
            episode.short.market_type,
            &episode.short.instrument,
        )
        .await;
    let now_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    let quote_asset = episode_quote_asset(long_pair.as_ref(), short_pair.as_ref());
    let long_last_price = episode_last_price(state, status, long_pair.as_ref(), now_ns).await;
    let short_last_price = episode_last_price(state, status, short_pair.as_ref(), now_ns).await;
    let long_pair = match long_pair {
        Some(pair) => arbitern_pair_view(state, pair).await?,
        None => None,
    };
    let short_pair = match short_pair {
        Some(pair) => arbitern_pair_view(state, pair).await?,
        None => None,
    };
    Ok(EpisodeView {
        episode: episode.try_into()?,
        quote_asset,
        long_pair,
        short_pair,
        long_last_price,
        short_last_price,
    })
}

// Quote identity survives unsubscription; trading rules and current prices still
// require MarketStore metadata and must not be fabricated for historical pairs.
fn episode_quote_asset(
    long: Option<&PairCatalogEntry>,
    short: Option<&PairCatalogEntry>,
) -> Option<String> {
    let (long, short) = long.zip(short)?;
    // Cross USDT/USDC positions are summed nominally. Keep that aggregate separate
    // from single-currency profit; each pair keeps its native quote.
    arb_domain::position_amount_quote_unit(&long.quote_asset, &short.quote_asset)
}

pub(super) async fn episode_last_price(
    state: &ControlApiState,
    status: EpisodeStatus,
    pair: Option<&PairCatalogEntry>,
    now_ns: i64,
) -> Option<serde_json::Value> {
    if status == EpisodeStatus::Closed {
        return None;
    }
    let pair = pair?;
    state
        .tick_store
        .market_snapshot(pair.pair_id())
        .await?
        .fresh_latest(TickType::LastPrice, now_ns)
        .map(|tick| normalized_decimal_json(tick.value.value()))
}

pub(super) async fn fill_page_view(
    state: &ControlApiState,
    page: EpisodeFillPage,
) -> Result<EpisodeFactPage<EpisodeFillView>, ApiError> {
    let mut items = Vec::with_capacity(page.items.len());
    for event in page.items {
        let side = event.leg.into();
        let item = fill_item_view(state, event).await?;
        items.push(EpisodeFillView { side, item });
    }
    Ok(EpisodeFactPage {
        items,
        cursor: page
            .cursor
            .map(|cursor| {
                EpisodeEventCursorWire::try_from(cursor)
                    .and_then(|wire| encode_arbitern_cursor(&wire))
            })
            .transpose()?,
    })
}

pub(super) async fn fill_item_view(
    state: &ControlApiState,
    event: EpisodeFill,
) -> Result<EpisodeFillItemView, ApiError> {
    let reason = event.reason.into();
    raw_fill_item_view(state, event.fill, reason).await
}

pub(super) async fn raw_fill_item_view(
    state: &ControlApiState,
    fill: TradeFill,
    reason: ArbiternFillReason,
) -> Result<EpisodeFillItemView, ApiError> {
    let default_fee_asset = if fill.fee_asset.is_none() {
        Some(
            state
                .pair_catalog
                .get(fill.account.venue, fill.market_type, &fill.instrument)
                .await
                .ok_or_else(|| {
                    ApiError::internal(anyhow::anyhow!(
                        "fill {} has no fee asset and its pair is absent",
                        fill.fill_id
                    ))
                })?
                .quote_asset,
        )
    } else {
        None
    };
    Ok(EpisodeFillItemView {
        id: fill.fill_id,
        order: fill.venue_order_id,
        pair: fill.instrument,
        quantity: normalized_decimal_json(fill.signed_quantity),
        price: normalized_decimal_json(fill.price),
        fee: normalized_decimal_json(fill.fee.unwrap_or(Decimal::ZERO)),
        fee_asset: fill
            .fee_asset
            .or(default_fee_asset)
            .expect("a missing fee asset is hydrated from the pair catalog"),
        reason,
        timestamp: arbitern_nanoseconds_to_milliseconds(fill.timestamp_ns),
    })
}

pub(super) async fn funding_page_view(
    state: &ControlApiState,
    page: EpisodeFundingPage,
) -> Result<EpisodeFactPage<EpisodeFundingView>, ApiError> {
    let episodes = load_funding_episodes(&page.items, |id| async move {
        state
            .episode_state
            .get_episode(&id)
            .await
            .map_err(map_episode_state_error)
    })
    .await?;
    let mut items = Vec::with_capacity(page.items.len());
    for event in page.items {
        let episode = episodes.get(&event.episode).ok_or_else(|| {
            ApiError::internal(anyhow::anyhow!(
                "episode funding references missing episode {}",
                event.episode
            ))
        })?;
        let pair = match event.leg {
            arb_domain::EpisodeLeg::Long => episode.long.instrument.clone(),
            arb_domain::EpisodeLeg::Short => episode.short.instrument.clone(),
        };
        items.push(EpisodeFundingView {
            side: event.leg.into(),
            item: funding_item_view(event, pair),
        });
    }
    Ok(EpisodeFactPage {
        items,
        cursor: page
            .cursor
            .map(|cursor| {
                EpisodeEventCursorWire::try_from(cursor)
                    .and_then(|wire| encode_arbitern_cursor(&wire))
            })
            .transpose()?,
    })
}

pub(super) async fn load_funding_episodes<F, Fut>(
    funding: &[EpisodeFunding],
    mut load: F,
) -> Result<HashMap<String, Episode>, ApiError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Option<Episode>, ApiError>>,
{
    let mut episodes = HashMap::with_capacity(funding.len());
    for event in funding {
        if episodes.contains_key(&event.episode) {
            continue;
        }
        let episode = load(event.episode.clone()).await?.ok_or_else(|| {
            ApiError::internal(anyhow::anyhow!(
                "episode funding references missing episode {}",
                event.episode
            ))
        })?;
        episodes.insert(event.episode.clone(), episode);
    }
    Ok(episodes)
}

pub(super) fn funding_item_view(event: EpisodeFunding, pair: String) -> EpisodeFundingItemView {
    EpisodeFundingItemView {
        id: event.payment_id,
        pair,
        amount: normalized_decimal_json(event.amount),
        asset: event.asset,
        timestamp: arbitern_nanoseconds_to_milliseconds(event.timestamp_ns),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EpisodeEventListQuery {
    pub(super) cursor: Option<String>,
    pub(super) limit: Option<usize>,
}

impl EpisodeEventListQuery {
    pub(super) fn into_domain(self) -> Result<EpisodeEventQuery, ApiError> {
        let cursor = decode_arbitern_cursor::<EpisodeEventCursorWire>(self.cursor, "Episode 事实")?
            .map(EpisodeEventCursor::try_from)
            .transpose()?;
        let query = EpisodeEventQuery {
            cursor,
            limit: self.limit.unwrap_or(20),
        };
        if !query.is_valid() {
            return Err(ApiError::bad_request(
                "invalid_episode_event_query",
                "事实游标或分页大小无效。",
            ));
        }
        Ok(query)
    }
}

pub(super) fn parse_episode_status(value: &str) -> Result<EpisodeStatus, ApiError> {
    match value {
        "open" => Ok(EpisodeStatus::Open),
        "settling" => Ok(EpisodeStatus::Settling),
        "closed" => Ok(EpisodeStatus::Closed),
        _ => Err(ApiError::bad_request(
            "invalid_episode_query",
            format!("未知 Episode 状态：{value}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    //! 固定历史利润币种的目录来源与缺失边界，不装配行情或交易运行时。
    use super::episode_quote_asset;
    use arb_domain::{MarketType, PairCatalogEntry, Venue};

    #[test]
    fn cross_stable_episode_profit_has_a_distinct_nominal_unit() {
        let long = PairCatalogEntry::new(
            Venue::Binance,
            MarketType::UsdmFutures,
            "ANTHROPICUSDT",
            "ANTHROPIC",
            "USDT",
        );
        let short = PairCatalogEntry::new(
            Venue::Hyperliquid,
            MarketType::Futures,
            "io:ANTH",
            "ANTH",
            "USDC",
        );
        assert_eq!(
            episode_quote_asset(Some(&long), Some(&short)).as_deref(),
            Some(arb_domain::STABLE_QUOTE_UNIT)
        );
    }

    #[test]
    fn episode_quote_uses_catalog_without_live_metadata() {
        for quote in ["USDT", "USDC"] {
            let long =
                PairCatalogEntry::new(Venue::Bitget, MarketType::Futures, "ONGUSDT", "ONG", quote);
            let mut short =
                PairCatalogEntry::new(Venue::Bybit, MarketType::Futures, "ONGUSDT", "ONG", quote);
            assert_eq!(
                episode_quote_asset(Some(&long), Some(&short)),
                Some(quote.into())
            );
            assert_eq!(episode_quote_asset(None, Some(&short)), None);
            assert_eq!(episode_quote_asset(Some(&long), None), None);
            short.quote_asset = "BTC".into();
            assert_eq!(episode_quote_asset(Some(&long), Some(&short)), None);
            short.quote_asset.clear();
            assert_eq!(episode_quote_asset(Some(&short), Some(&short)), None);
        }
    }
}
