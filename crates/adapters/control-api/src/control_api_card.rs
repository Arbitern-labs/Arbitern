//! 卡片操作的 HTTP 适配层。
//!
//! 解析全局风控、再平衡、单卡一键开仓/清仓、卡片数量/均价修正和收益请求；交给内存运行时或控制状态端口，返回受理结果。
//! 本模块不直接调用交易所，不把账务修正伪装成成交，也不替代全账户维护清理。

use super::{
    ApiError, ControlApiState, Decimal, Deserialize, HedgingRecord, Json, Path, Result, State,
    StatusCode, deserialize_arbitern_decimal, map_control_state_error, random_resource_id,
    unix_timestamp_ns,
};

use arb_engine_core::hedging_runtime::card_commands::GlobalCardSettingsSnapshot;

fn settings_response(snapshot: &GlobalCardSettingsSnapshot) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "settings": snapshot.settings.unwrap_or_default(),
        "configured": snapshot.settings.is_some(),
        "held_cost": snapshot.held_cost.to_string(),
    }))
}

pub(super) async fn settings(State(state): State<ControlApiState>) -> Json<serde_json::Value> {
    settings_response(&state.hedging_runtime.global_card_settings().await)
}

pub(super) async fn save_settings(
    State(state): State<ControlApiState>,
    Json(settings): Json<arb_domain::CardGlobalSettings>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(settings_response(
        &state
            .hedging_runtime
            .save_global_card_settings(settings)
            .await?,
    ))
}

async fn require_card(state: &ControlApiState, id: &str) -> Result<HedgingRecord, ApiError> {
    if let Some(record) = state.hedging_runtime.current_record(id).await {
        return Ok(record);
    }
    state
        .control_state
        .load_hedging(id)
        .await
        .map_err(map_control_state_error)?
        .ok_or_else(|| ApiError::not_found("hedging_not_found", "对冲不存在。"))
}

pub(super) async fn close_hedging(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    use arb_engine_core::hedging_runtime::card_commands::CardCommandError;

    state
        .hedging_runtime
        .close_card(&id)
        .await
        .map_err(|error| match error {
            CardCommandError::Storage(error) => map_control_state_error(error),
            error => ApiError::internal(error.into()),
        })?;
    Ok(StatusCode::ACCEPTED)
}

pub(super) async fn open_hedging(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_card(&state, &id).await?;
    state
        .hedging_runtime
        .request_manual_open(&id)
        .await
        .map_err(|error| ApiError::bad_request("open_unavailable", error.to_string()))?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RebalanceRequest {
    mode: arb_domain::CardRebalanceMode,
}

pub(super) async fn rebalance(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Json(request): Json<RebalanceRequest>,
) -> Result<StatusCode, ApiError> {
    use arb_engine_core::hedging_runtime::card_commands::CardCommandError;
    state
        .hedging_runtime
        .request_rebalance(&id, request.mode)
        .await
        .map_err(|error| match error {
            CardCommandError::Missing => ApiError::not_found("hedging_not_found", "对冲不存在。"),
            CardCommandError::Storage(error) => map_control_state_error(error),
            error => ApiError::bad_request("rebalance_unavailable", error.to_string()),
        })?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResetPositionRequest {
    #[serde(deserialize_with = "deserialize_arbitern_decimal")]
    long_quantity: Decimal,
    #[serde(deserialize_with = "deserialize_arbitern_decimal")]
    long_price: Decimal,
    #[serde(deserialize_with = "deserialize_arbitern_decimal")]
    short_quantity: Decimal,
    #[serde(deserialize_with = "deserialize_arbitern_decimal")]
    short_price: Decimal,
}

impl ResetPositionRequest {
    fn values(&self) -> Result<[(Decimal, Option<Decimal>); 2], ApiError> {
        let values = [
            (self.long_quantity, self.long_price),
            (self.short_quantity, self.short_price),
        ];
        if values.iter().any(|(quantity, price)| {
            *quantity < Decimal::ZERO
                || *price < Decimal::ZERO
                || (*quantity > Decimal::ZERO && *price <= Decimal::ZERO)
        }) {
            return Err(ApiError::bad_request(
                "position_reset_invalid",
                "数量必须非负；非零数量必须有正数均价。",
            ));
        }
        Ok(values.map(|(quantity, price)| (quantity, (price > Decimal::ZERO).then_some(price))))
    }
}

pub(super) async fn reset_position(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Json(request): Json<ResetPositionRequest>,
) -> Result<StatusCode, ApiError> {
    require_card(&state, &id).await?;
    state
        .hedging_runtime
        .reset_card_position(&id, Some(request.values()?))
        .await
        .map_err(|error| ApiError::bad_request("position_reset_unavailable", error.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn force_calc(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_card(&state, &id).await?;
    state
        .hedging_runtime
        .reset_card_position(&id, None)
        .await
        .map_err(|error| ApiError::bad_request("force_calc_unavailable", error.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn profit_summary(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<Json<arb_domain::CardProfitSummary>, ApiError> {
    let record = require_card(&state, &id).await?;
    Ok(Json(
        state
            .account_mirror
            .strategy_positions
            .card_profit_summary(&record.state.hedging)
            .await,
    ))
}

pub(super) async fn profits(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<arb_domain::CardProfit>>, ApiError> {
    require_card(&state, &id).await?;
    Ok(Json(
        state
            .control_state
            .list_card_profits(&id)
            .await
            .map_err(map_control_state_error)?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProfitRequest {
    #[serde(deserialize_with = "deserialize_arbitern_decimal")]
    amount: Decimal,
    #[serde(default)]
    remark: String,
}

pub(super) async fn add_profit(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
    Json(request): Json<ProfitRequest>,
) -> Result<Json<Vec<arb_domain::CardProfit>>, ApiError> {
    require_card(&state, &id).await?;
    if request.remark.chars().count() > 2048 {
        return Err(ApiError::bad_request(
            "profit_remark_invalid",
            "备注最多 2048 个字符。",
        ));
    }
    state
        .control_state
        .insert_card_profit(arb_domain::CardProfit {
            id: random_resource_id().map_err(ApiError::internal)?,
            hedging: id.clone(),
            amount: request.amount,
            remark: request.remark,
            created_at_ms: unix_timestamp_ns().map_err(ApiError::internal)? / 1_000_000,
            kind: arb_domain::CardProfitKind::MANUAL,
            start_ts_ms: None,
            manual: true,
        })
        .await
        .map_err(map_control_state_error)?;
    profits(State(state), Path(id)).await
}

pub(super) async fn delete_profit(
    State(state): State<ControlApiState>,
    Path((id, profit_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    require_card(&state, &id).await?;
    state
        .control_state
        .delete_card_profit(&id, &profit_id)
        .await
        .map_err(map_control_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_reset_validates_quantity_and_price_without_creating_orders() {
        let mut request = ResetPositionRequest {
            long_quantity: Decimal::ONE,
            long_price: Decimal::ZERO,
            short_quantity: Decimal::ZERO,
            short_price: Decimal::ZERO,
        };
        assert!(request.values().is_err());
        request.long_price = Decimal::from(100);
        assert_eq!(
            request.values().unwrap(),
            [
                (Decimal::ONE, Some(Decimal::from(100))),
                (Decimal::ZERO, None)
            ]
        );
        request.short_quantity = -Decimal::ONE;
        assert!(request.values().is_err());
    }
}
