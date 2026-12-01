//! 币名映射的控制面增删查：接收交易所、产品类型和名称，校验目录身份后持久保存配置。
//! 映射供选币草稿解析使用；不修改原生行情、已保存交易腿、价格数量或执行运行时。

use super::{
    ApiError, ControlApiState, Deserialize, Json, JsonRejection, Path, Result, State, StatusCode,
    control_json, map_control_state_error, random_resource_id,
};
use arb_domain::{CoinNameMapping, PairMarketKind, Venue};
use arb_engine_core::PairCatalogStore;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateCoinNameMappingRequest {
    venue: Venue,
    kind: PairMarketKind,
    original_name: String,
    unified_name: String,
}

impl CreateCoinNameMappingRequest {
    async fn resolve(self, catalog: &PairCatalogStore) -> Result<CoinNameMapping, ApiError> {
        let mut mapping = CoinNameMapping {
            id: random_resource_id().map_err(ApiError::internal)?,
            venue: self.venue,
            kind: self.kind,
            original_name: self.original_name.trim().to_owned(),
            unified_name: self.unified_name.trim().to_ascii_uppercase(),
        };
        if !mapping.is_valid() {
            return Err(ApiError::bad_request(
                "invalid_coin_name_mapping",
                "请选择现货或合约，填写有效原始名和单个统一币名（字母、数字、_、:、.，最多 64 字符）。",
            ));
        }
        let (_, entries) = catalog.entries().await;
        let mut matches = entries.iter().filter(|entry| {
            entry.venue == mapping.venue
                && entry.kind() == mapping.kind
                && entry
                    .instrument
                    .eq_ignore_ascii_case(&mapping.original_name)
        });
        let original = matches.next().ok_or_else(|| {
            ApiError::bad_request(
                "unknown_mapping_coin",
                "原始名不在所选交易所和类型的产品目录中。",
            )
        })?;
        if matches.next().is_some() {
            return Err(ApiError::bad_request(
                "ambiguous_mapping_coin",
                "原始名对应多个产品，无法确定映射。",
            ));
        }
        // Preserve the exchange's exact case, including Hyperliquid namespace prefixes.
        mapping.original_name.clone_from(&original.instrument);
        Ok(mapping)
    }
}

pub(super) async fn list_coin_name_mappings(
    State(state): State<ControlApiState>,
) -> Result<Json<Vec<CoinNameMapping>>, ApiError> {
    Ok(Json(
        state
            .control_state
            .list_coin_name_mappings()
            .await
            .map_err(map_control_state_error)?,
    ))
}

pub(super) async fn create_coin_name_mapping(
    State(state): State<ControlApiState>,
    payload: Result<Json<CreateCoinNameMappingRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<CoinNameMapping>), ApiError> {
    let Json(request) = control_json(payload, "币名映射")?;
    let mapping = request.resolve(&state.pair_catalog).await?;
    state
        .control_state
        .insert_coin_name_mapping(mapping.clone())
        .await
        .map_err(map_control_state_error)?;
    Ok((StatusCode::CREATED, Json(mapping)))
}

pub(super) async fn delete_coin_name_mapping(
    State(state): State<ControlApiState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .control_state
        .delete_coin_name_mapping(&id)
        .await
        .map_err(map_control_state_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{MarketType, PairCatalogEntry};

    #[tokio::test]
    async fn coin_mapping_resolves_exact_native_identity_and_rejects_wrong_scope() {
        let catalog = PairCatalogStore::new();
        catalog
            .seed([PairCatalogEntry::new(
                Venue::Hyperliquid,
                MarketType::Futures,
                "xyz:SKHX",
                "SKHX",
                "USDC",
            )])
            .await;
        let request = || CreateCoinNameMappingRequest {
            venue: Venue::Hyperliquid,
            kind: PairMarketKind::Contract,
            original_name: " XYZ:SKHX ".into(),
            unified_name: " skhynix ".into(),
        };
        let mapping = request().resolve(&catalog).await.unwrap();
        assert_eq!(mapping.original_name, "xyz:SKHX");
        assert_eq!(mapping.unified_name, "SKHYNIX");
        let mut invalid = request();
        invalid.venue = Venue::Binance;
        assert!(invalid.resolve(&catalog).await.is_err());
        let mut invalid = request();
        invalid.kind = PairMarketKind::Spot;
        assert!(invalid.resolve(&catalog).await.is_err());
        let mut invalid = request();
        invalid.original_name = "SKHX".into();
        assert!(invalid.resolve(&catalog).await.is_err());
        let mut invalid = request();
        invalid.unified_name = "XAU-CL".into();
        assert!(invalid.resolve(&catalog).await.is_err());
    }
}
