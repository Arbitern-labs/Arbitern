//! 控制面策略、指标、阈值、Hedging、调整记录及兼容币对定义的状态端口契约。
//! 输入是领域写模型和分页查询，输出是持久化记录、页面、幂等结果或冲突/存储错误；状态由实现跨进程生命周期保存。
//! 控制 API 的请求编排、策略计算、数据库表结构和运行时监控装配不属于本模块。

use arb_domain::{
    Adjustment, AdjustmentPage, AdjustmentQuery, CoinNameMapping, ForcedHedgingReduction,
    HedgingPage, HedgingQuery, HedgingRecord, HedgingTargetUpdate, HedgingUpdate, MetricDefinition,
    PairDefinition, PersistedPairTarget, StoredHedging, StrategyDefinition, StrategyPage,
    StrategyQuery, ThresholdDefinition,
};
use async_trait::async_trait;
use thiserror::Error;

#[async_trait]
pub trait ControlStatePort: Send + Sync {
    async fn insert_strategy(&self, strategy: StrategyDefinition) -> Result<(), ControlStateError>;

    /// Updates a strategy and reports whether its parameter surface changed, matching `arbitern`'s
    /// `paramsCleared` mutation result.
    async fn update_strategy(
        &self,
        strategy: StrategyDefinition,
    ) -> Result<bool, ControlStateError>;

    async fn delete_strategy(&self, id: &str) -> Result<(), ControlStateError>;

    async fn list_strategies(&self) -> Result<Vec<StrategyDefinition>, ControlStateError>;

    async fn query_strategies(
        &self,
        query: StrategyQuery,
    ) -> Result<StrategyPage, ControlStateError>;

    async fn load_strategy(
        &self,
        id: &str,
    ) -> Result<Option<StrategyDefinition>, ControlStateError>;

    async fn insert_metric(&self, metric: MetricDefinition) -> Result<(), ControlStateError>;

    async fn update_metric(&self, metric: MetricDefinition) -> Result<(), ControlStateError>;

    async fn delete_metric(&self, id: &str) -> Result<(), ControlStateError>;

    async fn list_metrics(&self) -> Result<Vec<MetricDefinition>, ControlStateError>;

    async fn insert_threshold(
        &self,
        threshold: ThresholdDefinition,
    ) -> Result<(), ControlStateError>;

    async fn update_threshold(
        &self,
        threshold: ThresholdDefinition,
    ) -> Result<(), ControlStateError>;

    async fn delete_threshold(&self, id: &str) -> Result<(), ControlStateError>;

    async fn list_thresholds(&self) -> Result<Vec<ThresholdDefinition>, ControlStateError>;

    async fn insert_coin_name_mapping(
        &self,
        mapping: CoinNameMapping,
    ) -> Result<(), ControlStateError>;

    async fn list_coin_name_mappings(&self) -> Result<Vec<CoinNameMapping>, ControlStateError>;

    async fn delete_coin_name_mapping(&self, id: &str) -> Result<(), ControlStateError>;

    async fn insert_hedging(&self, record: HedgingRecord) -> Result<(), ControlStateError>;

    async fn update_hedging(
        &self,
        update: HedgingUpdate,
        keyword: String,
    ) -> Result<StoredHedging, ControlStateError>;

    /// Explicit close command: atomically zero the target and select `ReduceOnly`, preserving
    /// the stored configuration. Opening validation and active strategy conflicts do not apply.
    async fn close_hedging(&self, _id: &str) -> Result<StoredHedging, ControlStateError> {
        Err(ControlStateError::Storage(
            "explicit close is unavailable".into(),
        ))
    }

    /// Changes only the operator-facing name and its search keyword. Stable identity, execution
    /// configuration, dynamic target checkpoint, and runtime lifecycle remain unchanged.
    async fn rename_hedging(
        &self,
        id: &str,
        display_name: String,
        keyword: String,
    ) -> Result<StoredHedging, ControlStateError>;

    async fn delete_hedging(&self, id: &str) -> Result<(), ControlStateError>;

    async fn load_astro_settings(
        &self,
    ) -> Result<Option<arb_domain::AstroGlobalSettings>, ControlStateError> {
        Ok(None)
    }
    async fn save_astro_settings(
        &self,
        _settings: arb_domain::AstroGlobalSettings,
    ) -> Result<(), ControlStateError> {
        Err(ControlStateError::Storage(
            "Astro settings are unavailable".into(),
        ))
    }

    async fn load_astro_funding_snapshot(
        &self,
    ) -> Result<Option<arb_domain::AstroFundingSnapshot>, ControlStateError> {
        Ok(None)
    }
    async fn save_astro_funding_snapshot(
        &self,
        _snapshot: Option<arb_domain::AstroFundingSnapshot>,
    ) -> Result<(), ControlStateError> {
        Err(ControlStateError::Storage(
            "Astro funding snapshot is unavailable".into(),
        ))
    }

    /// Pause only the card status after an observed LIQ/ADL fill or completed manual liquidation.
    async fn pause_astro_card(&self, _id: &str) -> Result<(), ControlStateError> {
        Err(ControlStateError::Storage(
            "Astro card pause is unavailable".into(),
        ))
    }

    async fn load_astro_checkpoint(
        &self,
        id: &str,
    ) -> Result<Option<arb_domain::AstroCardCheckpoint>, ControlStateError>;
    async fn save_astro_checkpoint(
        &self,
        id: &str,
        value: arb_domain::AstroCardCheckpoint,
    ) -> Result<(), ControlStateError>;
    /// Persist only the still-matching scheduled adjustment, without overwriting later user edits.
    async fn apply_astro_adjustment(&self, id: &str, at_ms: i64) -> Result<(), ControlStateError>;
    async fn list_astro_profits(
        &self,
        id: &str,
    ) -> Result<Vec<arb_domain::AstroProfit>, ControlStateError>;
    async fn insert_astro_profit(
        &self,
        profit: arb_domain::AstroProfit,
    ) -> Result<(), ControlStateError>;
    async fn delete_astro_profit(&self, id: &str, profit_id: &str)
    -> Result<(), ControlStateError>;

    async fn load_hedging(&self, id: &str) -> Result<Option<HedgingRecord>, ControlStateError>;

    async fn list_hedgings(&self) -> Result<Vec<HedgingRecord>, ControlStateError>;

    async fn query_hedgings(&self, query: HedgingQuery) -> Result<HedgingPage, ControlStateError>;

    /// Legacy atomic target/Adjustment writer retained for stored-data compatibility and adapter
    /// tests. Production Tick execution keeps Formula targets in memory and must not call it.
    async fn write_hedging_target(
        &self,
        update: HedgingTargetUpdate,
    ) -> Result<bool, ControlStateError>;

    /// After a durable liquidation/ADL fill, idempotently checkpoints the supplied runtime target,
    /// lowers it and switches a running Hedging to reduce-only. Returns `None` for duplicate or
    /// inactive events; this post-fill write is not part of Tick execution.
    async fn apply_forced_hedging_reduction(
        &self,
        reduction: ForcedHedgingReduction,
    ) -> Result<Option<StoredHedging>, ControlStateError>;

    async fn list_adjustments(
        &self,
        hedging: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Adjustment>, ControlStateError>;

    async fn query_adjustments(
        &self,
        query: AdjustmentQuery,
    ) -> Result<AdjustmentPage, ControlStateError>;

    // Legacy pair-definition methods remain temporarily available only while the application
    // composition root is migrated to the arbitern resource model. New engine code must not use them.
    async fn insert_pair_definition(
        &self,
        definition: PairDefinition,
    ) -> Result<(), ControlStateError>;

    /// Replaces an existing mutable pair definition while preserving its stable identity.
    async fn update_pair_definition(
        &self,
        definition: PairDefinition,
    ) -> Result<(), ControlStateError>;

    async fn list_pair_definitions(&self) -> Result<Vec<PairDefinition>, ControlStateError>;

    /// Removes any mutable state for the definition and records its identity as disabled.
    ///
    /// The tombstone also applies to startup-configured monitors that do not have a row in
    /// `pair_definitions`, so they stay disabled after a process restart.
    async fn delete_pair_definition(
        &self,
        id: &str,
        deleted_at_ns: i64,
    ) -> Result<(), ControlStateError>;

    async fn list_deleted_pair_definition_ids(&self) -> Result<Vec<String>, ControlStateError>;

    async fn upsert_pair_target(
        &self,
        target: PersistedPairTarget,
    ) -> Result<(), ControlStateError>;

    async fn load_pair_target(
        &self,
        definition_id: &str,
    ) -> Result<Option<PersistedPairTarget>, ControlStateError>;
}

#[derive(Debug, Error)]
pub enum ControlStateError {
    #[error("invalid control-state request: {0}")]
    InvalidRequest(String),
    #[error("control-state conflict: {0}")]
    Conflict(String),
    #[error("control-state row not found: {0}")]
    NotFound(String),
    #[error("control-state storage error: {0}")]
    Storage(String),
    #[error("control-state contains invalid persisted data: {0}")]
    CorruptData(String),
}
