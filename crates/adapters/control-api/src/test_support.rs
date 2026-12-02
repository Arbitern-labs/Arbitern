//! control-api 測試共用的 Port fake；只保存測試需要的控制面與令牌狀態。
//!
//! fake 不模擬 SQLite schema 或交易所協議，輸入輸出均遵循 Ports 契約；具體存儲
//! adapter 的 schema/持久化驗證由 adapter 自身與應用集成測試負責。

use arb_domain::{AccessTokenRecord, HedgingRecord, PairDefinition, StoredHedging};
use arb_engine_core::AccessTokenService;
use arb_ports::{AccessTokenStatePort, ControlStateError, ControlStatePort, OperatorStateError};
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Default)]
struct AccessTokenState {
    records: RwLock<Vec<AccessTokenRecord>>,
}

#[async_trait]
impl AccessTokenStatePort for AccessTokenState {
    async fn insert_access_token(
        &self,
        token: AccessTokenRecord,
    ) -> Result<(), OperatorStateError> {
        self.records.write().await.push(token);
        Ok(())
    }

    async fn list_access_tokens(&self) -> Result<Vec<AccessTokenRecord>, OperatorStateError> {
        Ok(self.records.read().await.clone())
    }

    async fn find_access_token_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<AccessTokenRecord>, OperatorStateError> {
        Ok(self
            .records
            .read()
            .await
            .iter()
            .find(|record| record.token_hash == token_hash)
            .cloned())
    }

    async fn find_access_token_by_id(
        &self,
        id: &str,
    ) -> Result<Option<AccessTokenRecord>, OperatorStateError> {
        Ok(self
            .records
            .read()
            .await
            .iter()
            .find(|record| record.id == id)
            .cloned())
    }

    async fn rename_access_token(&self, id: &str, alias: &str) -> Result<(), OperatorStateError> {
        if let Some(record) = self
            .records
            .write()
            .await
            .iter_mut()
            .find(|record| record.id == id)
        {
            record.alias = alias.to_owned();
        }
        Ok(())
    }

    async fn touch_access_token(
        &self,
        id: &str,
        last_used_at_ns: i64,
    ) -> Result<(), OperatorStateError> {
        if let Some(record) = self
            .records
            .write()
            .await
            .iter_mut()
            .find(|record| record.id == id)
        {
            record.last_used_at_ns = Some(last_used_at_ns);
        }
        Ok(())
    }

    async fn revoke_access_token(&self, id: &str) -> Result<(), OperatorStateError> {
        self.records.write().await.retain(|record| record.id != id);
        Ok(())
    }
}

/// Builds an isolated in-memory `AccessTokenService` for route/auth tests.
pub(crate) fn access_token_service() -> Arc<AccessTokenService> {
    Arc::new(AccessTokenService::new(Arc::new(
        AccessTokenState::default(),
    )))
}

#[derive(Default)]
struct ControlState {
    pair_definitions: RwLock<Vec<PairDefinition>>,
    deleted_pair_definition_ids: RwLock<Vec<String>>,
    hedgings: RwLock<Vec<HedgingRecord>>,
}

fn unsupported<T>() -> Result<T, ControlStateError> {
    Err(ControlStateError::Storage(
        "unused test Port operation".into(),
    ))
}

#[async_trait]
impl ControlStatePort for ControlState {
    async fn insert_strategy(
        &self,
        _: arb_domain::StrategyDefinition,
    ) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn update_strategy(
        &self,
        _: arb_domain::StrategyDefinition,
    ) -> Result<bool, ControlStateError> {
        unsupported()
    }
    async fn delete_strategy(&self, _: &str) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn list_strategies(
        &self,
    ) -> Result<Vec<arb_domain::StrategyDefinition>, ControlStateError> {
        unsupported()
    }
    async fn query_strategies(
        &self,
        _: arb_domain::StrategyQuery,
    ) -> Result<arb_domain::StrategyPage, ControlStateError> {
        unsupported()
    }
    async fn load_strategy(
        &self,
        _: &str,
    ) -> Result<Option<arb_domain::StrategyDefinition>, ControlStateError> {
        unsupported()
    }
    async fn insert_metric(
        &self,
        _: arb_domain::MetricDefinition,
    ) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn update_metric(
        &self,
        _: arb_domain::MetricDefinition,
    ) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn delete_metric(&self, _: &str) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn list_metrics(&self) -> Result<Vec<arb_domain::MetricDefinition>, ControlStateError> {
        unsupported()
    }
    async fn insert_threshold(
        &self,
        _: arb_domain::ThresholdDefinition,
    ) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn update_threshold(
        &self,
        _: arb_domain::ThresholdDefinition,
    ) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn delete_threshold(&self, _: &str) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn list_thresholds(
        &self,
    ) -> Result<Vec<arb_domain::ThresholdDefinition>, ControlStateError> {
        unsupported()
    }
    async fn insert_coin_name_mapping(
        &self,
        _: arb_domain::CoinNameMapping,
    ) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn list_coin_name_mappings(
        &self,
    ) -> Result<Vec<arb_domain::CoinNameMapping>, ControlStateError> {
        unsupported()
    }
    async fn delete_coin_name_mapping(&self, _: &str) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn insert_hedging(&self, record: HedgingRecord) -> Result<(), ControlStateError> {
        self.hedgings.write().await.push(record);
        Ok(())
    }
    async fn update_hedging(
        &self,
        update: arb_domain::HedgingUpdate,
        keyword: String,
    ) -> Result<StoredHedging, ControlStateError> {
        let mut hedgings = self.hedgings.write().await;
        let record = hedgings
            .iter_mut()
            .find(|record| record.state.hedging.id == update.id)
            .ok_or_else(|| ControlStateError::NotFound(update.id.clone()))?;
        record.state.hedging = arb_domain::Hedging {
            id: update.id,
            long: update.long,
            short: update.short,
            scale: update.scale,
            quantity: update.quantity,
            status: update.status,
            strategy: update.strategy,
            params: update.params,
            position_ladder: update.position_ladder,
            created_at_ns: record.state.hedging.created_at_ns,
        };
        record.state.display_name = update.display_name;
        record.state.keyword = keyword;
        record.execution = update.execution;
        Ok(record.state.clone())
    }
    async fn close_hedging(&self, id: &str) -> Result<StoredHedging, ControlStateError> {
        let mut hedgings = self.hedgings.write().await;
        let record = hedgings
            .iter_mut()
            .find(|record| record.state.hedging.id == id)
            .ok_or_else(|| ControlStateError::NotFound(id.into()))?;
        record.state.hedging.quantity = rust_decimal::Decimal::ZERO;
        record.state.hedging.status = arb_domain::HedgingStatus::ReduceOnly;
        Ok(record.state.clone())
    }
    async fn rename_hedging(
        &self,
        id: &str,
        display_name: String,
        keyword: String,
    ) -> Result<StoredHedging, ControlStateError> {
        let mut hedgings = self.hedgings.write().await;
        let record = hedgings
            .iter_mut()
            .find(|record| record.state.hedging.id == id)
            .ok_or_else(|| ControlStateError::NotFound(id.into()))?;
        record.state.display_name = display_name;
        record.state.keyword = keyword;
        Ok(record.state.clone())
    }
    async fn delete_hedging(&self, id: &str) -> Result<(), ControlStateError> {
        let before = self.hedgings.read().await.len();
        self.hedgings
            .write()
            .await
            .retain(|record| record.state.hedging.id != id);
        if self.hedgings.read().await.len() == before {
            return Err(ControlStateError::NotFound(id.into()));
        }
        Ok(())
    }
    async fn load_card_checkpoint(
        &self,
        _: &str,
    ) -> Result<Option<arb_domain::CardCheckpoint>, ControlStateError> {
        unsupported()
    }
    async fn save_card_checkpoint(
        &self,
        _: &str,
        _: arb_domain::CardCheckpoint,
    ) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn apply_card_adjustment(&self, _: &str, _: i64) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn list_card_profits(
        &self,
        _: &str,
    ) -> Result<Vec<arb_domain::CardProfit>, ControlStateError> {
        unsupported()
    }
    async fn insert_card_profit(&self, _: arb_domain::CardProfit) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn delete_card_profit(&self, _: &str, _: &str) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn load_hedging(&self, id: &str) -> Result<Option<HedgingRecord>, ControlStateError> {
        Ok(self
            .hedgings
            .read()
            .await
            .iter()
            .find(|record| record.state.hedging.id == id)
            .cloned())
    }
    async fn list_hedgings(&self) -> Result<Vec<HedgingRecord>, ControlStateError> {
        Ok(self.hedgings.read().await.clone())
    }
    async fn query_hedgings(
        &self,
        _: arb_domain::HedgingQuery,
    ) -> Result<arb_domain::HedgingPage, ControlStateError> {
        unsupported()
    }
    async fn write_hedging_target(
        &self,
        _: arb_domain::HedgingTargetUpdate,
    ) -> Result<bool, ControlStateError> {
        unsupported()
    }
    async fn apply_forced_hedging_reduction(
        &self,
        _: arb_domain::ForcedHedgingReduction,
    ) -> Result<Option<StoredHedging>, ControlStateError> {
        unsupported()
    }
    async fn list_adjustments(
        &self,
        _: Option<&str>,
        _: u32,
    ) -> Result<Vec<arb_domain::Adjustment>, ControlStateError> {
        unsupported()
    }
    async fn query_adjustments(
        &self,
        _: arb_domain::AdjustmentQuery,
    ) -> Result<arb_domain::AdjustmentPage, ControlStateError> {
        unsupported()
    }
    async fn insert_pair_definition(
        &self,
        definition: PairDefinition,
    ) -> Result<(), ControlStateError> {
        self.pair_definitions.write().await.push(definition);
        Ok(())
    }
    async fn update_pair_definition(
        &self,
        definition: PairDefinition,
    ) -> Result<(), ControlStateError> {
        let mut definitions = self.pair_definitions.write().await;
        let current = definitions
            .iter_mut()
            .find(|current| current.id == definition.id)
            .ok_or_else(|| ControlStateError::NotFound(definition.id.clone()))?;
        *current = definition;
        Ok(())
    }
    async fn list_pair_definitions(&self) -> Result<Vec<PairDefinition>, ControlStateError> {
        Ok(self.pair_definitions.read().await.clone())
    }
    async fn delete_pair_definition(&self, id: &str, _: i64) -> Result<(), ControlStateError> {
        let mut definitions = self.pair_definitions.write().await;
        let before = definitions.len();
        definitions.retain(|definition| definition.id != id);
        if before == definitions.len() && id != "startup" {
            return Err(ControlStateError::NotFound(id.into()));
        }
        let mut deleted = self.deleted_pair_definition_ids.write().await;
        if !deleted.iter().any(|deleted_id| deleted_id == id) {
            deleted.push(id.to_owned());
        }
        Ok(())
    }
    async fn list_deleted_pair_definition_ids(&self) -> Result<Vec<String>, ControlStateError> {
        Ok(self.deleted_pair_definition_ids.read().await.clone())
    }
    async fn upsert_pair_target(
        &self,
        _: arb_domain::PersistedPairTarget,
    ) -> Result<(), ControlStateError> {
        unsupported()
    }
    async fn load_pair_target(
        &self,
        _: &str,
    ) -> Result<Option<arb_domain::PersistedPairTarget>, ControlStateError> {
        unsupported()
    }
}

/// Returns an isolated Port fake; SQLite reopen semantics are covered by app integration tests.
pub(crate) fn control_state() -> Arc<dyn ControlStatePort> {
    Arc::new(ControlState::default())
}
