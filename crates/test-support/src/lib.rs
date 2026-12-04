//! In-memory control-state fixtures shared by port consumers' tests.
//! Each instance owns its seeded records and observations. Hooks let callers coordinate
//! asynchronous writes and inject failures. Adapter tests cover durable storage and transactions.

use arb_domain::{
    Adjustment, AdjustmentPage, AdjustmentQuery, CardCheckpoint, CardFundingSnapshot,
    CardGlobalSettings, CardProfit, CoinNameMapping, ForcedHedgingReduction, HedgingPage,
    HedgingQuery, HedgingRecord, HedgingStatus, HedgingTargetUpdate, HedgingUpdate,
    MetricDefinition, PairDefinition, PersistedPairTarget, StoredHedging, StrategyDefinition,
    StrategyPage, StrategyQuery, ThresholdDefinition,
};
use arb_ports::{
    ControlStateError, ControlStatePort,
    card_commands::{CardCommand, CardCommandReceipt, CardCommandRequest},
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

type PortFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ControlStateError>> + Send + 'a>>;
type AdjustmentHook = Box<dyn Fn(i64) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;
type ProfitHook = Box<dyn Fn(CardProfit) -> PortFuture<'static, ()> + Send + Sync>;

/// Per-fixture control state with explicit hooks for writes observed by tests.
#[derive(Default)]
pub struct ControlStateFake {
    hedgings: Mutex<Vec<HedgingRecord>>,
    pair_definitions: Mutex<Vec<PairDefinition>>,
    deleted_pair_definition_ids: Mutex<Vec<String>>,
    configured_pair_ids: Vec<String>,
    runtime_cards: bool,
    checkpoints: Mutex<Vec<CardCheckpoint>>,
    pauses: Mutex<Vec<(String, usize)>>,
    reductions: Option<Arc<Mutex<Vec<ForcedHedgingReduction>>>>,
    adjustment_hook: Option<AdjustmentHook>,
    profit_hook: Option<ProfitHook>,
}

impl ControlStateFake {
    #[must_use]
    pub fn with_runtime_cards() -> Self {
        Self {
            runtime_cards: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_configured_pairs(configured_pair_ids: Vec<String>) -> Self {
        Self {
            configured_pair_ids,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_projection_records(
        hedgings: Vec<HedgingRecord>,
        reductions: Arc<Mutex<Vec<ForcedHedgingReduction>>>,
    ) -> Self {
        Self {
            hedgings: Mutex::new(hedgings),
            reductions: Some(reductions),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_card_write_hooks(mut self, adjustment: AdjustmentHook, profit: ProfitHook) -> Self {
        self.adjustment_hook = Some(adjustment);
        self.profit_hook = Some(profit);
        self
    }

    /// Recorded checkpoint writes, in call order.
    ///
    /// # Panics
    ///
    /// Panics if the observation lock is poisoned.
    #[must_use]
    pub fn checkpoints(&self) -> Vec<CardCheckpoint> {
        self.checkpoints.lock().unwrap().clone()
    }

    /// Recorded pauses and the checkpoint count at each pause.
    ///
    /// # Panics
    ///
    /// Panics if the observation lock is poisoned.
    #[must_use]
    pub fn pauses(&self) -> Vec<(String, usize)> {
        self.pauses.lock().unwrap().clone()
    }
}

// Match the boxed futures of the port's async-trait methods while keeping this crate's
// dependencies limited to the domain and ports. The reference lifetimes outlive the future.
macro_rules! port_methods {
    ($(
        fn $name:ident $(<$($arg_lifetime:lifetime),+>)? (&$this:ident $(, $arg:tt: $ty:ty)* $(,)?)
            -> $output:ty $( $body:block )? ;
    )*) => {$(
        fn $name<'state, $($($arg_lifetime,)+)? 'future>(
            &'state $this, $($arg: $ty),*
        ) -> PortFuture<'future, $output>
        where
            'state: 'future,
            $($($arg_lifetime: 'future,)+)?
            Self: 'future,
        {
            Box::pin(async move { port_methods!(@body $name $( $body )?) })
        }
    )*};
    (@body $name:ident $body:block) => { $body };
    (@body $name:ident) => {
        panic!(concat!("unexpected ControlStatePort::", stringify!($name)))
    };
}

impl ControlStatePort for ControlStateFake {
    port_methods! {
        fn insert_strategy(&self, _: StrategyDefinition) -> ();
        fn update_strategy(&self, _: StrategyDefinition) -> bool;
        fn delete_strategy<'arg1>(&self, _: &'arg1 str) -> ();
        fn list_strategies(&self) -> Vec<StrategyDefinition>;
        fn query_strategies(&self, _: StrategyQuery) -> StrategyPage;
        fn load_strategy<'arg1>(&self, _: &'arg1 str) -> Option<StrategyDefinition>;
        fn insert_metric(&self, _: MetricDefinition) -> ();
        fn update_metric(&self, _: MetricDefinition) -> ();
        fn delete_metric<'arg1>(&self, _: &'arg1 str) -> ();
        fn list_metrics(&self) -> Vec<MetricDefinition>;
        fn insert_threshold(&self, _: ThresholdDefinition) -> ();
        fn update_threshold(&self, _: ThresholdDefinition) -> ();
        fn delete_threshold<'arg1>(&self, _: &'arg1 str) -> ();
        fn list_thresholds(&self) -> Vec<ThresholdDefinition>;
        fn insert_coin_name_mapping(&self, _: CoinNameMapping) -> ();
        fn list_coin_name_mappings(&self) -> Vec<CoinNameMapping>;
        fn delete_coin_name_mapping<'arg1>(&self, _: &'arg1 str) -> ();
        fn insert_hedging(&self, record: HedgingRecord) -> () {
            let mut records = self.hedgings.lock().unwrap();
            if self.runtime_cards {
                records.retain(|current| current.state.hedging.id != record.state.hedging.id);
                let index = records
                    .partition_point(|current| current.state.hedging.id < record.state.hedging.id);
                records.insert(index, record);
            } else {
                records.push(record);
            }
            Ok(())
        };
        fn update_hedging(&self, update: HedgingUpdate, keyword: String) -> StoredHedging {
            let mut hedgings = self.hedgings.lock().unwrap();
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
        };
        fn load_card_version<'arg1>(&self, id: &'arg1 str) -> Option<(HedgingRecord, i64)> {
            Ok(self.load_hedging(id).await?.map(|record| (record, 0)))
        };
        fn update_card_settings(
            &self,
            update: HedgingUpdate,
            keyword: String,
            _expected_revision: Option<i64>,
        ) -> StoredHedging {
            self.update_hedging(update, keyword).await
        };
        fn card_command_receipt<'arg1, 'arg2>(
            &self,
            _: &'arg1 str,
            _: &'arg2 str,
            _: i64,
        ) -> Option<CardCommandReceipt>;
        fn accept_card_command(&self, request: CardCommandRequest) -> CardCommandReceipt {
            assert!(
                self.runtime_cards,
                "unexpected ControlStatePort::accept_card_command"
            );
            match request.action {
                CardCommand::Enable {} => {
                    let mut records = self.hedgings.lock().unwrap();
                    let record = records
                        .iter_mut()
                        .find(|record| record.state.hedging.id == request.card_id)
                        .ok_or_else(|| ControlStateError::NotFound(request.card_id.clone()))?;
                    record.state.hedging.status = HedgingStatus::Running;
                    Ok(CardCommandReceipt {
                        command_id: request.command_id,
                        fingerprint: request.fingerprint,
                        revision: request.expected_revision + 1,
                    })
                }
                CardCommand::Rebalance { .. } => Err(ControlStateError::Storage(
                    "control-state operation is unavailable in hedging fixture".into(),
                )),
                _ => panic!("unexpected card command: {:?}", request.action),
            }
        };
        fn close_hedging<'arg1>(&self, id: &'arg1 str) -> StoredHedging {
            let mut hedgings = self.hedgings.lock().unwrap();
            let record = hedgings
                .iter_mut()
                .find(|record| record.state.hedging.id == id)
                .ok_or_else(|| ControlStateError::NotFound(id.into()))?;
            record.state.hedging.quantity = 0.into();
            record.state.hedging.status = arb_domain::HedgingStatus::ReduceOnly;
            Ok(record.state.clone())
        };
        fn rename_hedging<'arg1>(
            &self,
            id: &'arg1 str,
            display_name: String,
            keyword: String,
        ) -> StoredHedging {
            let mut hedgings = self.hedgings.lock().unwrap();
            let record = hedgings
                .iter_mut()
                .find(|record| record.state.hedging.id == id)
                .ok_or_else(|| ControlStateError::NotFound(id.into()))?;
            record.state.display_name = display_name;
            record.state.keyword = keyword;
            Ok(record.state.clone())
        };
        fn delete_hedging<'arg1>(&self, id: &'arg1 str) -> () {
            let mut records = self.hedgings.lock().unwrap();
            let before = records.len();
            records.retain(|record| record.state.hedging.id != id);
            if !self.runtime_cards && records.len() == before {
                return Err(ControlStateError::NotFound(id.into()));
            }
            Ok(())
        };
        fn load_card_settings(&self) -> Option<CardGlobalSettings> {
            assert!(
                self.runtime_cards,
                "unexpected ControlStatePort::load_card_settings"
            );
            Ok(None)
        };
        fn save_card_settings(&self, _: CardGlobalSettings) -> ();
        fn load_card_funding_snapshot(&self) -> Option<CardFundingSnapshot>;
        fn save_card_funding_snapshot(&self, _: Option<CardFundingSnapshot>) -> ();
        fn pause_card<'arg1>(&self, id: &'arg1 str) -> () {
            assert!(
                self.runtime_cards,
                "unexpected ControlStatePort::pause_card"
            );
            let checkpoints = self.checkpoints.lock().unwrap().len();
            self.pauses.lock().unwrap().push((id.into(), checkpoints));
            if let Some(record) = self
                .hedgings
                .lock()
                .unwrap()
                .iter_mut()
                .find(|record| record.state.hedging.id == id)
            {
                record.state.hedging.status = HedgingStatus::Disabled;
            }
            Ok(())
        };
        fn load_card_checkpoint<'arg1>(&self, _: &'arg1 str) -> Option<CardCheckpoint> {
            assert!(
                self.runtime_cards || self.reductions.is_some(),
                "unexpected ControlStatePort::load_card_checkpoint"
            );
            Ok(None)
        };
        fn save_card_checkpoint<'arg1>(
            &self,
            _: &'arg1 str,
            checkpoint: CardCheckpoint,
        ) -> () {
            assert!(
                self.runtime_cards,
                "unexpected ControlStatePort::save_card_checkpoint"
            );
            self.checkpoints.lock().unwrap().push(checkpoint);
            Ok(())
        };
        fn apply_card_adjustment<'arg1>(&self, _: &'arg1 str, at_ms: i64) -> () {
            let adjustment = self
                .adjustment_hook
                .as_ref()
                .expect("unexpected ControlStatePort::apply_card_adjustment");
            adjustment(at_ms).await;
            Ok(())
        };
        fn list_card_profits<'arg1>(&self, _: &'arg1 str) -> Vec<CardProfit>;
        fn insert_card_profit(&self, profit: CardProfit) -> () {
            let insert = self
                .profit_hook
                .as_ref()
                .expect("unexpected ControlStatePort::insert_card_profit");
            insert(profit).await
        };
        fn delete_card_profit<'arg1, 'arg2>(&self, _: &'arg1 str, _: &'arg2 str) -> ();
        fn load_hedging<'arg1>(&self, id: &'arg1 str) -> Option<HedgingRecord> {
            Ok(self
                .hedgings
                .lock()
                .unwrap()
                .iter()
                .find(|record| record.state.hedging.id == id)
                .cloned())
        };
        fn list_hedgings(&self) -> Vec<HedgingRecord> {
            Ok(self.hedgings.lock().unwrap().clone())
        };
        fn query_hedgings(&self, _: HedgingQuery) -> HedgingPage;
        fn write_hedging_target(&self, _: HedgingTargetUpdate) -> bool;
        fn apply_forced_hedging_reduction(
            &self,
            reduction: ForcedHedgingReduction,
        ) -> Option<StoredHedging> {
            let reductions = self
                .reductions
                .as_ref()
                .expect("unexpected ControlStatePort::apply_forced_hedging_reduction");
            reductions.lock().unwrap().push(reduction);
            Ok(None)
        };
        fn list_adjustments<'arg1>(&self, _: Option<&'arg1 str>, _: u32) -> Vec<Adjustment>;
        fn query_adjustments(&self, _: AdjustmentQuery) -> AdjustmentPage;
        fn insert_pair_definition(&self, definition: PairDefinition) -> () {
            self.pair_definitions.lock().unwrap().push(definition);
            Ok(())
        };
        fn update_pair_definition(&self, definition: PairDefinition) -> () {
            let mut definitions = self.pair_definitions.lock().unwrap();
            let current = definitions
                .iter_mut()
                .find(|current| current.id == definition.id)
                .ok_or_else(|| ControlStateError::NotFound(definition.id.clone()))?;
            *current = definition;
            Ok(())
        };
        fn list_pair_definitions(&self) -> Vec<PairDefinition> {
            Ok(self.pair_definitions.lock().unwrap().clone())
        };
        fn delete_pair_definition<'arg1>(&self, id: &'arg1 str, _: i64) -> () {
            let mut definitions = self.pair_definitions.lock().unwrap();
            let before = definitions.len();
            definitions.retain(|definition| definition.id != id);
            if before == definitions.len()
                && !self
                    .configured_pair_ids
                    .iter()
                    .any(|configured| configured == id)
            {
                return Err(ControlStateError::NotFound(id.into()));
            }
            let mut deleted = self.deleted_pair_definition_ids.lock().unwrap();
            if !deleted.iter().any(|deleted_id| deleted_id == id) {
                deleted.push(id.to_owned());
            }
            Ok(())
        };
        fn list_deleted_pair_definition_ids(&self) -> Vec<String> {
            Ok(self.deleted_pair_definition_ids.lock().unwrap().clone())
        };
        fn upsert_pair_target(&self, _: PersistedPairTarget) -> ();
        fn load_pair_target<'arg1>(&self, _: &'arg1 str) -> Option<PersistedPairTarget>;
    }
}
