//! Strategy、Metric、Threshold 资源管理与 Formula 显式求值的控制面 DTO 和 Handler。
//!
//! 接收资源或求值请求，委托领域/Port 校验并返回 JSON；行情与账户快照只用于显式求值，
//! 不负责逐 Tick 策略调度、交易所协议或下单执行。

use super::{
    AccountPosition, ApiError, BooleanFormula, ControlApiState, Decimal, Deserialize,
    DomainStrategyQuery, FormulaContext, FormulaEvaluationError, FormulaLegInput, FormulaParameter,
    FormulaRuntimeInput, FormulaVariable, HashMap, HashSet, HedgingLeg, Json, JsonRejection,
    MAX_FORMULA_PARAMS, MarketType, MetricDefinition, MetricDimension, NumericFormula, Path,
    PositionSide, Query, Result, Serialize, State, StatusCode, StrategyDefinition, StrategySource,
    ThresholdDefinition, Venue, arbitern_evaluation_error, build_formula_context, builtin_metrics,
    builtin_strategies, builtin_thresholds, control_json, decode_arbitern_cursor,
    encode_arbitern_cursor, hedging_leg_position, hedging_leg_risk, json, map_control_state_error,
    normalized_decimal, random_resource_id, unix_timestamp_ns,
};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StrategyListQuery {
    pub(super) source: Option<StrategySource>,
    pub(super) cursor: Option<String>,
    pub(super) limit: Option<usize>,
}

impl StrategyListQuery {
    pub(super) fn into_domain(self) -> Result<DomainStrategyQuery, ApiError> {
        let query = DomainStrategyQuery {
            source: self.source.unwrap_or(StrategySource::Any),
            cursor: decode_arbitern_cursor::<String>(self.cursor, "Strategy")?,
            limit: self.limit.unwrap_or(20),
        };
        if !query.is_valid() {
            return Err(ApiError::bad_request(
                "invalid_strategy_query",
                "策略来源或游标无效。",
            ));
        }
        Ok(query)
    }
}

pub(super) async fn list_strategies(
    State(state): State<ControlApiState>,
    Query(query): Query<StrategyListQuery>,
) -> Result<Json<StrategyPageView>, ApiError> {
    let page = state
        .control_state
        .query_strategies(query.into_domain()?)
        .await
        .map_err(map_control_state_error)?;
    Ok(Json(StrategyPageView {
        items: page
            .items
            .into_iter()
            .map(|item| StrategyListItemView {
                strategy: item.strategy.into(),
                attached: item.attached,
            })
            .collect(),
        cursor: page
            .cursor
            .map(|cursor| encode_arbitern_cursor(&cursor))
            .transpose()?,
    }))
}

pub(super) async fn create_strategy(
    State(state): State<ControlApiState>,
    payload: Result<Json<CreateStrategyRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "策略")?;
    let strategy = StrategyDefinition {
        id: random_resource_id().map_err(ApiError::internal)?,
        name: request.name,
        note: request.note,
        expression: request.expression,
        params: request.params,
    };
    state
        .control_state
        .insert_strategy(strategy)
        .await
        .map_err(map_control_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn update_strategy_resource(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    payload: Result<Json<CreateStrategyRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "策略")?;
    let strategy = StrategyDefinition {
        id: id.clone(),
        name: request.name,
        note: request.note,
        expression: request.expression,
        params: request.params,
    };
    let _params_cleared = state
        .control_state
        .update_strategy(strategy)
        .await
        .map_err(map_control_state_error)?;
    state
        .hedging_runtime
        .sync_strategy(&id)
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn delete_strategy(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .control_state
        .delete_strategy(&id)
        .await
        .map_err(map_control_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn evaluate_strategy(
    State(state): State<ControlApiState>,
    payload: Result<Json<StrategyEvaluationRequest>, JsonRejection>,
) -> Result<Json<FormulaEvaluationView>, ApiError> {
    let Json(request) = control_json(payload, "策略试算")?;
    if request.params.len() > MAX_FORMULA_PARAMS {
        return Err(ApiError::bad_request(
            "invalid_formula_evaluation",
            format!("策略参数最多 {MAX_FORMULA_PARAMS} 个。"),
        ));
    }
    let formula = NumericFormula::parse(&request.expression)
        .map_err(|error| ApiError::bad_request("invalid_formula", error.to_string()))?;
    let params = request
        .params
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_ref()
                .map(|value| value.decimal(&format!("params[{index}]")))
                .transpose()
        })
        .collect::<Result<Vec<_>, _>>()?;
    evaluate_numeric_formula(
        &state,
        request.expression,
        formula,
        request.context,
        &params,
    )
    .await
    .map(Json)
}

pub(super) async fn evaluate_metric(
    State(state): State<ControlApiState>,
    payload: Result<Json<MetricEvaluationRequest>, JsonRejection>,
) -> Result<Json<FormulaEvaluationView>, ApiError> {
    let Json(request) = control_json(payload, "指标试算")?;
    let formula = NumericFormula::parse(&request.expression)
        .map_err(|error| ApiError::bad_request("invalid_formula", error.to_string()))?;
    reject_formula_params(&formula.variables(), FormulaEvaluationKind::Metric)?;
    evaluate_numeric_formula(&state, request.expression, formula, request.context, &[])
        .await
        .map(Json)
}

pub(super) async fn restore_strategy(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<Json<StrategyDefinitionView>, ApiError> {
    let strategy = builtin_strategies()
        .into_iter()
        .find(|strategy| strategy.id == id)
        .ok_or_else(|| ApiError::not_found("builtin_strategy_not_found", "内置策略不存在。"))?;
    let _ = state
        .control_state
        .update_strategy(strategy.clone())
        .await
        .map_err(map_control_state_error)?;
    Ok(Json(strategy.into()))
}

pub(super) async fn list_metrics(
    State(state): State<ControlApiState>,
) -> Result<Json<ResourceItems<MetricDefinitionView>>, ApiError> {
    Ok(Json(ResourceItems {
        items: state
            .control_state
            .list_metrics()
            .await
            .map_err(map_control_state_error)?
            .into_iter()
            .map(MetricDefinitionView::from)
            .collect(),
    }))
}

pub(super) async fn create_metric(
    State(state): State<ControlApiState>,
    payload: Result<Json<CreateMetricRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "指标")?;
    let metric = MetricDefinition {
        id: random_resource_id().map_err(ApiError::internal)?,
        name: request.name,
        short: request.short,
        note: request.note,
        expression: request.expression,
        dimension: request.dimension,
    };
    state
        .control_state
        .insert_metric(metric)
        .await
        .map_err(map_control_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn update_metric(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    payload: Result<Json<CreateMetricRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "指标")?;
    let metric = MetricDefinition {
        id,
        name: request.name,
        short: request.short,
        note: request.note,
        expression: request.expression,
        dimension: request.dimension,
    };
    state
        .control_state
        .update_metric(metric.clone())
        .await
        .map_err(map_control_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn delete_metric(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .control_state
        .delete_metric(&id)
        .await
        .map_err(map_control_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn restore_metric(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<Json<MetricDefinitionView>, ApiError> {
    let metric = builtin_metrics()
        .into_iter()
        .find(|metric| metric.id == id)
        .ok_or_else(|| ApiError::not_found("builtin_metric_not_found", "内置指标不存在。"))?;
    state
        .control_state
        .update_metric(metric.clone())
        .await
        .map_err(map_control_state_error)?;
    Ok(Json(metric.into()))
}

pub(super) async fn list_thresholds(
    State(state): State<ControlApiState>,
) -> Result<Json<ResourceItems<ThresholdDefinitionView>>, ApiError> {
    Ok(Json(ResourceItems {
        items: state
            .control_state
            .list_thresholds()
            .await
            .map_err(map_control_state_error)?
            .into_iter()
            .map(ThresholdDefinitionView::from)
            .collect(),
    }))
}

pub(super) async fn create_threshold(
    State(state): State<ControlApiState>,
    payload: Result<Json<CreateThresholdRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "阈值")?;
    let threshold = ThresholdDefinition {
        id: random_resource_id().map_err(ApiError::internal)?,
        name: request.name,
        note: request.note,
        expression: request.expression,
        param: request.param,
        notify: request.notify,
    };
    state
        .control_state
        .insert_threshold(threshold)
        .await
        .map_err(map_control_state_error)?;
    // arbitern 0.0.80 的底层 insert 会生成 id，但公开 handler 明确以 asVoid 隐藏该值。
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn update_threshold(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    payload: Result<Json<CreateThresholdRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(request) = control_json(payload, "阈值")?;
    let threshold = ThresholdDefinition {
        id,
        name: request.name,
        note: request.note,
        expression: request.expression,
        param: request.param,
        notify: request.notify,
    };
    state
        .control_state
        .update_threshold(threshold.clone())
        .await
        .map_err(map_control_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn delete_threshold(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .control_state
        .delete_threshold(&id)
        .await
        .map_err(map_control_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn evaluate_threshold(
    State(state): State<ControlApiState>,
    payload: Result<Json<ThresholdEvaluationRequest>, JsonRejection>,
) -> Result<Json<FormulaEvaluationView>, ApiError> {
    let Json(request) = control_json(payload, "阈值试算")?;
    let formula = BooleanFormula::parse(&request.expression)
        .map_err(|error| ApiError::bad_request("invalid_formula", error.to_string()))?;
    let params = vec![
        request
            .param
            .as_ref()
            .map(|value| value.decimal("param"))
            .transpose()?,
    ];
    let variables = formula.variables();
    reject_formula_params(&variables, FormulaEvaluationKind::Threshold)?;
    let prepared = prepare_formula_evaluation(&state, &variables, request.context, &params).await?;
    let result = match formula.evaluate(&prepared.context) {
        Ok(value) => json!(value),
        Err(error) => json!(arbitern_evaluation_error(&error)),
    };
    Ok(Json(FormulaEvaluationView {
        expression: request.expression,
        variables: formula_variable_views(&variables, &prepared),
        result,
    }))
}

pub(super) async fn evaluate_numeric_formula(
    state: &ControlApiState,
    expression: String,
    formula: NumericFormula,
    request: FormulaEvaluationContextRequest,
    params: &[Option<Decimal>],
) -> Result<FormulaEvaluationView, ApiError> {
    let variables = formula.variables();
    let prepared = prepare_formula_evaluation(state, &variables, request, params).await?;
    let result = formula_numeric_value(formula.evaluate(&prepared.context));
    Ok(FormulaEvaluationView {
        expression,
        variables: formula_variable_views(&variables, &prepared),
        result,
    })
}

pub(super) struct PreparedFormulaEvaluation {
    context: FormulaContext,
    overridden: HashSet<FormulaVariable>,
}

#[derive(Default)]
pub(super) struct HydratedFormulaLeg {
    market: Option<arb_engine_core::MarketSnapshot>,
    position: Option<AccountPosition>,
    account_risk: Option<Decimal>,
}

pub(super) async fn prepare_formula_evaluation(
    state: &ControlApiState,
    variables: &[FormulaVariable],
    request: FormulaEvaluationContextRequest,
    params: &[Option<Decimal>],
) -> Result<PreparedFormulaEvaluation, ApiError> {
    let scale = request.scale.decimal("scale")?;
    if scale <= Decimal::ZERO {
        return Err(ApiError::bad_request(
            "invalid_formula_evaluation",
            "scale 必须为正数。",
        ));
    }
    let overrides = parse_formula_overrides(&request.overrides)?;
    validate_formula_evaluation_legs(variables, overrides.keys(), &request)?;
    let long = hydrate_formula_leg(state, request.long.as_ref(), PositionSide::Long).await?;
    let short = hydrate_formula_leg(state, request.short.as_ref(), PositionSide::Short).await?;
    let now_ns = unix_timestamp_ns().map_err(ApiError::internal)?;
    let mut context = build_formula_context(
        variables,
        FormulaRuntimeInput {
            now_ns,
            now_ms: Decimal::from(now_ns / 1_000_000),
            scale,
            price_fx: Decimal::ONE,
            params,
            long: FormulaLegInput {
                market: long.market.as_ref(),
                position_quantity: long.position.as_ref().map(|position| position.quantity),
                liquidation_price: long
                    .position
                    .as_ref()
                    .and_then(|position| position.liquidation_price),
                account_liquidation_probability: long.account_risk,
            },
            short: FormulaLegInput {
                market: short.market.as_ref(),
                position_quantity: short.position.as_ref().map(|position| position.quantity),
                liquidation_price: short
                    .position
                    .as_ref()
                    .and_then(|position| position.liquidation_price),
                account_liquidation_probability: short.account_risk,
            },
        },
    );
    for (variable, value) in &overrides {
        context.insert(*variable, *value);
    }
    Ok(PreparedFormulaEvaluation {
        context,
        overridden: overrides.into_keys().collect(),
    })
}

#[derive(Clone, Copy)]
pub(super) enum FormulaEvaluationKind {
    Metric,
    Threshold,
}

pub(super) fn reject_formula_params(
    variables: &[FormulaVariable],
    kind: FormulaEvaluationKind,
) -> Result<(), ApiError> {
    let invalid = variables
        .iter()
        .filter_map(|variable| match variable {
            FormulaVariable::Param(index)
                if matches!(kind, FormulaEvaluationKind::Metric) || *index > 0 =>
            {
                Some(*index)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    if invalid.is_empty() {
        return Ok(());
    }
    let variables = invalid
        .into_iter()
        .map(|index| format!("#{index}"))
        .collect::<Vec<_>>()
        .join("、");
    let reason = match kind {
        FormulaEvaluationKind::Metric => format!("指标表达式不能引用参数：{variables}。"),
        FormulaEvaluationKind::Threshold => {
            format!("阈值表达式只能引用 #0，不能引用：{variables}。")
        }
    };
    Err(ApiError::bad_request("invalid_formula_evaluation", reason))
}

pub(super) fn validate_formula_evaluation_legs<'a>(
    variables: &[FormulaVariable],
    overridden: impl Iterator<Item = &'a FormulaVariable>,
    request: &FormulaEvaluationContextRequest,
) -> Result<(), ApiError> {
    let overridden = overridden.copied().collect::<HashSet<_>>();
    for (side, leg) in [
        (arb_domain::FormulaSide::Long, request.long.as_ref()),
        (arb_domain::FormulaSide::Short, request.short.as_ref()),
    ] {
        let referenced = variables
            .iter()
            .filter(|variable| !overridden.contains(variable))
            .filter(|variable| match variable {
                FormulaVariable::Ticker {
                    side: variable_side,
                    ..
                }
                | FormulaVariable::Position {
                    side: variable_side,
                    ..
                } => *variable_side == side,
                FormulaVariable::TimeNow | FormulaVariable::Param(_) => false,
            })
            .collect::<Vec<_>>();
        let Some(first) = referenced.first() else {
            continue;
        };
        let side_name = match side {
            arb_domain::FormulaSide::Long => "long",
            arb_domain::FormulaSide::Short => "short",
        };
        let Some(leg) = leg else {
            return Err(ApiError::bad_request(
                "invalid_formula_evaluation",
                format!("表达式引用了 {first}，必须选择 {side_name} 腿。"),
            ));
        };
        if leg.account.is_none()
            && referenced
                .iter()
                .any(|variable| matches!(variable, FormulaVariable::Position { .. }))
        {
            let variable = referenced
                .into_iter()
                .find(|variable| matches!(variable, FormulaVariable::Position { .. }))
                .expect("position reference exists");
            return Err(ApiError::bad_request(
                "invalid_formula_evaluation",
                format!("表达式引用了 {variable}，必须选择 {side_name} 腿账户。"),
            ));
        }
    }
    Ok(())
}

pub(super) async fn hydrate_formula_leg(
    state: &ControlApiState,
    request: Option<&FormulaEvaluationLegRequest>,
    side: PositionSide,
) -> Result<HydratedFormulaLeg, ApiError> {
    let Some(request) = request else {
        return Ok(HydratedFormulaLeg::default());
    };
    let (venue, market_type) = arbitern_formula_market_route(&request.market)?;
    let pair = state
        .pair_catalog
        .get(venue, market_type, &request.pair)
        .await
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "formula_pair_not_found",
                format!("试算币对不存在：{}。", request.pair),
            )
            .with_details(json!({"pair": request.pair}))
        })?;
    let market = state
        .opportunities
        .tick_store
        .market_snapshot(pair.pair_id())
        .await;
    let Some(account_id) = request.account.as_deref() else {
        return Ok(HydratedFormulaLeg {
            market,
            ..HydratedFormulaLeg::default()
        });
    };
    let account = state
        .accounts
        .list()
        .await
        .into_iter()
        .find(|account| {
            account.exchange_account_id == account_id
                && (account.venue == venue
                    || (venue == Venue::GateCrossEx && account.venue == Venue::Gate))
        })
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "formula_account_not_found",
                format!("试算账户不存在：{account_id}。"),
            )
            .with_details(json!({"account": account_id}))
        })?;
    if account.disabled {
        return Ok(HydratedFormulaLeg {
            market,
            ..HydratedFormulaLeg::default()
        });
    }
    let leg = HedgingLeg {
        venue,
        market_type,
        instrument: request.pair.clone(),
        account_id: account_id.into(),
    };
    Ok(HydratedFormulaLeg {
        market,
        position: hedging_leg_position(&state.account_mirror, &leg, side).await,
        account_risk: hedging_leg_risk(&state.account_mirror, &leg).await,
    })
}

pub(super) fn arbitern_formula_market_route(market: &str) -> Result<(Venue, MarketType), ApiError> {
    let route = match market {
        "binance-futures" => (Venue::Binance, MarketType::UsdmFutures),
        "binance-spot" => (Venue::Binance, MarketType::Spot),
        "binance-stock" => (Venue::Binance, MarketType::Stock),
        "bybit-futures" => (Venue::Bybit, MarketType::Futures),
        "bybit-spot" => (Venue::Bybit, MarketType::Spot),
        "bitget-futures" => (Venue::Bitget, MarketType::Futures),
        "bitget-spot" => (Venue::Bitget, MarketType::Spot),
        "gate-futures" => (Venue::Gate, MarketType::Futures),
        "gate-spot" => (Venue::Gate, MarketType::Spot),
        "gate-stock" => (Venue::Gate, MarketType::Stock),
        "okx-futures" => (Venue::Okx, MarketType::Swap),
        "okx-spot" => (Venue::Okx, MarketType::Spot),
        "hyperliquid-futures" => (Venue::Hyperliquid, MarketType::Futures),
        "hyperliquid-spot" => (Venue::Hyperliquid, MarketType::Spot),
        "aster-futures" => (Venue::Aster, MarketType::Futures),
        "aster-spot" => (Venue::Aster, MarketType::Spot),
        "kraken-futures" => (Venue::Kraken, MarketType::Futures),
        "kraken-spot" => (Venue::Kraken, MarketType::Spot),
        "gate-crossex-futures" => (Venue::GateCrossEx, MarketType::Futures),
        "gate-crossex-spot" => (Venue::GateCrossEx, MarketType::Spot),
        _ => {
            return Err(ApiError::bad_request(
                "invalid_formula_evaluation",
                format!("arbitern 市场不存在：{market}。"),
            ));
        }
    };
    Ok(route)
}

pub(super) fn arbitern_formula_market_id(
    venue: Venue,
    market_type: MarketType,
) -> Option<&'static str> {
    match (venue, market_type) {
        (Venue::Binance, MarketType::UsdmFutures) => Some("binance-futures"),
        (Venue::Binance, MarketType::Spot) => Some("binance-spot"),
        (Venue::Binance, MarketType::Stock) => Some("binance-stock"),
        (Venue::Bybit, MarketType::Futures) => Some("bybit-futures"),
        (Venue::Bybit, MarketType::Spot) => Some("bybit-spot"),
        (Venue::Bitget, MarketType::Futures) => Some("bitget-futures"),
        (Venue::Bitget, MarketType::Spot) => Some("bitget-spot"),
        (Venue::Gate, MarketType::Futures) => Some("gate-futures"),
        (Venue::Gate, MarketType::Spot) => Some("gate-spot"),
        (Venue::Gate, MarketType::Stock) => Some("gate-stock"),
        (Venue::Okx, MarketType::Swap) => Some("okx-futures"),
        (Venue::Okx, MarketType::Spot) => Some("okx-spot"),
        (Venue::Hyperliquid, MarketType::Futures) => Some("hyperliquid-futures"),
        (Venue::Hyperliquid, MarketType::Spot) => Some("hyperliquid-spot"),
        (Venue::Aster, MarketType::Futures) => Some("aster-futures"),
        (Venue::Aster, MarketType::Spot) => Some("aster-spot"),
        (Venue::Kraken, MarketType::Futures) => Some("kraken-futures"),
        (Venue::Kraken, MarketType::Spot) => Some("kraken-spot"),
        (Venue::Gate, MarketType::CrossExFutures) | (Venue::GateCrossEx, MarketType::Futures) => {
            Some("gate-crossex-futures")
        }
        (Venue::Gate, MarketType::CrossExSpot) | (Venue::GateCrossEx, MarketType::Spot) => {
            Some("gate-crossex-spot")
        }
        _ => None,
    }
}

pub(super) fn parse_formula_overrides(
    overrides: &HashMap<String, Option<FormulaDecimalInput>>,
) -> Result<HashMap<FormulaVariable, Option<Decimal>>, ApiError> {
    overrides
        .iter()
        .map(|(name, value)| {
            let variable = FormulaVariable::parse_reference(name).map_err(|error| {
                ApiError::bad_request(
                    "invalid_formula_override",
                    format!("overrides 的键 {name} 无效：{error}"),
                )
            })?;
            if matches!(variable, FormulaVariable::Param(_)) {
                return Err(ApiError::bad_request(
                    "invalid_formula_override",
                    format!("overrides 不能覆盖参数变量：{name}。"),
                ));
            }
            let value = value
                .as_ref()
                .map(|value| value.decimal(&format!("overrides.{name}")))
                .transpose()?;
            Ok((variable, value))
        })
        .collect()
}

pub(super) fn formula_variable_views(
    variables: &[FormulaVariable],
    prepared: &PreparedFormulaEvaluation,
) -> Vec<FormulaEvaluationVariableView> {
    variables
        .iter()
        .map(|variable| FormulaEvaluationVariableView {
            name: variable.to_string(),
            value: formula_numeric_value(prepared.context.value(*variable)),
            overridden: prepared.overridden.contains(variable),
        })
        .collect()
}

pub(super) fn formula_numeric_value(
    value: Result<Option<Decimal>, FormulaEvaluationError>,
) -> serde_json::Value {
    match value {
        Ok(Some(value)) => normalized_decimal_json(value),
        Ok(None) => serde_json::Value::Null,
        Err(error) => json!(arbitern_evaluation_error(&error)),
    }
}

pub(super) fn normalized_decimal_json(value: Decimal) -> serde_json::Value {
    let text = normalized_decimal(value);
    match text.parse::<serde_json::Number>() {
        Ok(number) => serde_json::Value::Number(number),
        Err(_) => {
            // Decimal's normalized Display is always a JSON number. Keep this branch total so a
            // future Decimal formatting change cannot panic the control plane.
            json!("数值无法序列化")
        }
    }
}

pub(super) fn parse_formula_decimal(value: &str, field: &str) -> Result<Decimal, ApiError> {
    if value.trim() != value || value.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_formula_evaluation",
            format!("{field} 必须是有效数字。"),
        ));
    }
    value
        .parse::<Decimal>()
        .or_else(|_| Decimal::from_scientific(value))
        .map_err(|_| {
            ApiError::bad_request(
                "invalid_formula_evaluation",
                format!("{field} 必须是有效数字。"),
            )
        })
}

pub(super) async fn restore_threshold(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<Json<ThresholdDefinitionView>, ApiError> {
    let threshold = builtin_thresholds()
        .into_iter()
        .find(|threshold| threshold.id == id)
        .ok_or_else(|| ApiError::not_found("builtin_threshold_not_found", "内置阈值不存在。"))?;
    state
        .control_state
        .update_threshold(threshold.clone())
        .await
        .map_err(map_control_state_error)?;
    Ok(Json(threshold.into()))
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
/// `arbitern` 资源写入 DTO；Strategy/Metric/Threshold 的具体表达式由领域服务校验和持久化。
pub(super) struct CreateStrategyRequest {
    name: String,
    note: String,
    expression: String,
    params: Vec<FormulaParameter>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(transparent)]
pub(super) struct FormulaDecimalInput(pub(super) serde_json::Number);

impl FormulaDecimalInput {
    pub(super) fn decimal(&self, field: &str) -> Result<Decimal, ApiError> {
        parse_formula_decimal(&self.0.to_string(), field)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub(super) enum ArbiternResourceDecimalInput {
    Number(serde_json::Number),
    String(String),
}

impl ArbiternResourceDecimalInput {
    fn parse<E: serde::de::Error>(self) -> Result<Decimal, E> {
        let value = match self {
            Self::Number(value) => value.to_string(),
            Self::String(value) => value,
        };
        if value.trim() != value || value.is_empty() {
            return Err(E::custom(
                "decimal must be a valid number or numeric string",
            ));
        }
        value
            .parse::<Decimal>()
            .or_else(|_| Decimal::from_scientific(&value))
            .map_err(|_| E::custom("decimal must be a valid number or numeric string"))
    }
}

pub(super) fn deserialize_arbitern_decimal<'de, D>(deserializer: D) -> Result<Decimal, D::Error>
where
    D: serde::Deserializer<'de>,
{
    ArbiternResourceDecimalInput::deserialize(deserializer)?.parse::<D::Error>()
}

pub(super) fn deserialize_arbitern_optional_decimal<'de, D>(
    deserializer: D,
) -> Result<Option<Decimal>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<ArbiternResourceDecimalInput>::deserialize(deserializer)?
        .map(ArbiternResourceDecimalInput::parse::<D::Error>)
        .transpose()
}

pub(super) fn deserialize_arbitern_decimal_options<'de, D>(
    deserializer: D,
) -> Result<Vec<Option<Decimal>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Vec::<Option<ArbiternResourceDecimalInput>>::deserialize(deserializer)?
        .into_iter()
        .map(|value| {
            value
                .map(ArbiternResourceDecimalInput::parse::<D::Error>)
                .transpose()
        })
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FormulaEvaluationLegRequest {
    pub(super) market: String,
    pub(super) pair: String,
    #[serde(default)]
    pub(super) account: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct FormulaEvaluationContextRequest {
    #[serde(default)]
    pub(super) long: Option<FormulaEvaluationLegRequest>,
    #[serde(default)]
    pub(super) short: Option<FormulaEvaluationLegRequest>,
    pub(super) scale: FormulaDecimalInput,
    #[serde(default)]
    pub(super) overrides: HashMap<String, Option<FormulaDecimalInput>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StrategyEvaluationRequest {
    expression: String,
    #[serde(flatten)]
    context: FormulaEvaluationContextRequest,
    #[serde(default)]
    params: Vec<Option<FormulaDecimalInput>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MetricEvaluationRequest {
    expression: String,
    #[serde(flatten)]
    context: FormulaEvaluationContextRequest,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ThresholdEvaluationRequest {
    expression: String,
    #[serde(flatten)]
    context: FormulaEvaluationContextRequest,
    #[serde(default)]
    param: Option<FormulaDecimalInput>,
}

#[derive(Debug, Serialize)]
pub(super) struct FormulaEvaluationVariableView {
    name: String,
    value: serde_json::Value,
    overridden: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct FormulaEvaluationView {
    expression: String,
    variables: Vec<FormulaEvaluationVariableView>,
    result: serde_json::Value,
}

#[derive(Debug, Serialize)]
pub(super) struct ResourceItems<T> {
    pub(super) items: Vec<T>,
}

#[derive(Debug, Serialize)]
pub(super) struct StrategyPageView {
    items: Vec<StrategyListItemView>,
    cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct StrategyListItemView {
    strategy: StrategyDefinitionView,
    attached: usize,
}

#[derive(Debug, Serialize)]
pub(super) struct StrategyDefinitionView {
    id: String,
    name: String,
    note: String,
    expression: String,
    params: Vec<FormulaParameterView>,
}

impl From<StrategyDefinition> for StrategyDefinitionView {
    fn from(strategy: StrategyDefinition) -> Self {
        Self {
            id: strategy.id,
            name: strategy.name,
            note: strategy.note,
            expression: strategy.expression,
            params: strategy.params.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct FormulaParameterView {
    label: String,
    dimension: arb_domain::FormulaDimension,
    min: Option<serde_json::Value>,
    max: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default: Option<serde_json::Value>,
}

impl From<FormulaParameter> for FormulaParameterView {
    fn from(param: FormulaParameter) -> Self {
        Self {
            label: param.label,
            dimension: param.dimension,
            min: param.min.map(normalized_decimal_json),
            max: param.max.map(normalized_decimal_json),
            step: param.step.map(normalized_decimal_json),
            default: param.default.map(normalized_decimal_json),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct MetricDimensionView {
    dimension: arb_domain::FormulaDimension,
    min: Option<serde_json::Value>,
    max: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<serde_json::Value>,
}

impl From<MetricDimension> for MetricDimensionView {
    fn from(dimension: MetricDimension) -> Self {
        Self {
            dimension: dimension.dimension,
            min: dimension.min.map(normalized_decimal_json),
            max: dimension.max.map(normalized_decimal_json),
            step: dimension.step.map(normalized_decimal_json),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct MetricDefinitionView {
    id: String,
    name: String,
    short: String,
    note: String,
    expression: String,
    dimension: MetricDimensionView,
}

impl From<MetricDefinition> for MetricDefinitionView {
    fn from(metric: MetricDefinition) -> Self {
        Self {
            id: metric.id,
            name: metric.name,
            short: metric.short,
            note: metric.note,
            expression: metric.expression,
            dimension: metric.dimension.into(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct ThresholdDefinitionView {
    id: String,
    name: String,
    note: String,
    expression: String,
    param: Option<FormulaParameterView>,
    notify: Option<serde_json::Value>,
}

impl From<ThresholdDefinition> for ThresholdDefinitionView {
    fn from(threshold: ThresholdDefinition) -> Self {
        Self {
            id: threshold.id,
            name: threshold.name,
            note: threshold.note,
            expression: threshold.expression,
            param: threshold.param.map(Into::into),
            notify: threshold.notify.map(normalized_decimal_json),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateMetricRequest {
    name: String,
    short: String,
    note: String,
    expression: String,
    dimension: MetricDimension,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateThresholdRequest {
    name: String,
    note: String,
    expression: String,
    #[serde(default)]
    param: Option<FormulaParameter>,
    #[serde(default, deserialize_with = "deserialize_arbitern_optional_decimal")]
    notify: Option<Decimal>,
}
