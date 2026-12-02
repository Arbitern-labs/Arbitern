//! 负责策略、指标、阈值、对冲和交易对定义等控制状态的持久化与查询；输入是控制端口命令，输出是控制资源和分页投影；不负责交易执行、账户同步或日志存储。

use super::{
    Adjustment, AdjustmentPage, AdjustmentQuery, CoinNameMapping, ControlStateError,
    ControlStatePort, ForcedHedgingReduction, HedgingPage, HedgingQuery, HedgingRecord,
    HedgingStatus, HedgingTargetUpdate, HedgingUpdate, MANUAL_STRATEGY_ID, MetricDefinition,
    PairDefinition, PairMarketKind, PersistedPairTarget, PersistenceError,
    SqlitePersistenceAdapter, StoredHedging, StrategyDefinition, StrategyPage, StrategyQuery,
    ThresholdDefinition, control_constraint_or_storage, control_storage_error,
    decode_hedging_record_parts, delete_json_resource, deserialize_control,
    ensure_active_pair_available, hedging_status_text, insert_adjustment, insert_json_resource,
    is_builtin_metric, is_builtin_threshold, is_constraint, list_json_resources,
    load_hedging_record, load_json_resource, load_stored_hedging, persistence_to_control_error,
    preserves_builtin_strategy_structure, query_adjustment_page, query_hedging_page,
    query_strategy_page, rewrite_attached_hedgings, serialize_control, storage_error,
    update_json_resource, validate_control_identity, validate_hedging_strategy,
};
use crate::card_commands::{self, require_update, revision};
use arb_ports::card_commands::{CardCommand, CardCommandReceipt, CardCommandRequest};
use async_trait::async_trait;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

#[async_trait]
impl ControlStatePort for SqlitePersistenceAdapter {
    async fn load_card_settings(
        &self,
    ) -> Result<Option<arb_domain::CardGlobalSettings>, ControlStateError> {
        self.with_control_connection(|connection| {
            let payload: Option<String> = connection
                .query_row(
                    "SELECT payload_json FROM card_settings WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(control_storage_error)?;
            payload
                .map(|json| deserialize_control(&json, "card settings"))
                .transpose()
        })
        .await
    }

    async fn save_card_settings(
        &self,
        settings: arb_domain::CardGlobalSettings,
    ) -> Result<(), ControlStateError> {
        if !settings.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "invalid card settings".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            connection.execute(
                "INSERT INTO card_settings (id, payload_json) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET payload_json = excluded.payload_json",
                [serialize_control(&settings)?],
            ).map_err(control_storage_error)?;
            Ok(())
        }).await
    }

    async fn insert_strategy(&self, strategy: StrategyDefinition) -> Result<(), ControlStateError> {
        if !strategy.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "strategy definition is invalid".into(),
            ));
        }
        if !preserves_builtin_strategy_structure(&strategy) {
            return Err(ControlStateError::Conflict(
                "builtin strategy structure cannot be changed".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            insert_json_resource(connection, "strategies", &strategy.id, &strategy)
        })
        .await
    }

    async fn update_strategy(
        &self,
        strategy: StrategyDefinition,
    ) -> Result<bool, ControlStateError> {
        if !strategy.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "strategy definition is invalid".into(),
            ));
        }
        if !preserves_builtin_strategy_structure(&strategy) {
            return Err(ControlStateError::Conflict(
                "builtin strategy structure cannot be changed".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            let previous = load_json_resource::<StrategyDefinition>(
                &transaction,
                "strategies",
                &strategy.id,
                "strategy",
                StrategyDefinition::is_valid,
            )?
            .ok_or_else(|| ControlStateError::NotFound(format!("strategy {}", strategy.id)))?;
            let structure_changed = previous.params.len() != strategy.params.len()
                || previous
                    .params
                    .iter()
                    .zip(&strategy.params)
                    .any(|(left, right)| left.dimension != right.dimension);
            update_json_resource(&transaction, "strategies", &strategy.id, &strategy)?;
            if structure_changed {
                rewrite_attached_hedgings(&transaction, &strategy.id, None, true)?;
            }
            transaction.commit().map_err(control_storage_error)?;
            Ok(structure_changed)
        })
        .await
    }

    async fn delete_strategy(&self, id: &str) -> Result<(), ControlStateError> {
        validate_control_identity(id, "strategy")?;
        if arb_domain::builtin_strategies()
            .iter()
            .any(|strategy| strategy.id == id)
        {
            return Err(ControlStateError::Conflict(
                "builtin strategies cannot be deleted".into(),
            ));
        }
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            rewrite_attached_hedgings(&transaction, &id, Some(MANUAL_STRATEGY_ID), true)?;
            delete_json_resource(&transaction, "strategies", &id)?;
            transaction.commit().map_err(control_storage_error)
        })
        .await
    }

    async fn list_strategies(&self) -> Result<Vec<StrategyDefinition>, ControlStateError> {
        self.with_control_connection(|connection| {
            list_json_resources(
                connection,
                "strategies",
                "strategy",
                StrategyDefinition::is_valid,
            )
        })
        .await
    }

    async fn query_strategies(
        &self,
        query: StrategyQuery,
    ) -> Result<StrategyPage, ControlStateError> {
        if !query.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "strategy query is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| query_strategy_page(connection, &query))
            .await
    }

    async fn load_strategy(
        &self,
        id: &str,
    ) -> Result<Option<StrategyDefinition>, ControlStateError> {
        validate_control_identity(id, "strategy")?;
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            load_json_resource(
                connection,
                "strategies",
                &id,
                "strategy",
                StrategyDefinition::is_valid,
            )
        })
        .await
    }

    async fn insert_metric(&self, metric: MetricDefinition) -> Result<(), ControlStateError> {
        if !metric.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "metric definition is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            insert_json_resource(connection, "metrics", &metric.id, &metric)
        })
        .await
    }

    async fn update_metric(&self, metric: MetricDefinition) -> Result<(), ControlStateError> {
        if !metric.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "metric definition is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            update_json_resource(connection, "metrics", &metric.id, &metric)
        })
        .await
    }

    async fn delete_metric(&self, id: &str) -> Result<(), ControlStateError> {
        validate_control_identity(id, "metric")?;
        if is_builtin_metric(id) {
            return Err(ControlStateError::Conflict(
                "builtin metrics cannot be deleted".into(),
            ));
        }
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            delete_json_resource(connection, "metrics", &id)
        })
        .await
    }

    async fn list_metrics(&self) -> Result<Vec<MetricDefinition>, ControlStateError> {
        self.with_control_connection(|connection| {
            list_json_resources(connection, "metrics", "metric", MetricDefinition::is_valid)
        })
        .await
    }

    async fn insert_threshold(
        &self,
        threshold: ThresholdDefinition,
    ) -> Result<(), ControlStateError> {
        if !threshold.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "threshold definition is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            insert_json_resource(connection, "thresholds", &threshold.id, &threshold)
        })
        .await
    }

    async fn update_threshold(
        &self,
        threshold: ThresholdDefinition,
    ) -> Result<(), ControlStateError> {
        if !threshold.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "threshold definition is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            update_json_resource(connection, "thresholds", &threshold.id, &threshold)
        })
        .await
    }

    async fn delete_threshold(&self, id: &str) -> Result<(), ControlStateError> {
        validate_control_identity(id, "threshold")?;
        if is_builtin_threshold(id) {
            return Err(ControlStateError::Conflict(
                "builtin thresholds cannot be deleted".into(),
            ));
        }
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            delete_json_resource(connection, "thresholds", &id)
        })
        .await
    }

    async fn list_thresholds(&self) -> Result<Vec<ThresholdDefinition>, ControlStateError> {
        self.with_control_connection(|connection| {
            list_json_resources(
                connection,
                "thresholds",
                "threshold",
                ThresholdDefinition::is_valid,
            )
        })
        .await
    }

    async fn insert_coin_name_mapping(
        &self,
        mapping: CoinNameMapping,
    ) -> Result<(), ControlStateError> {
        validate_coin_name_mapping(&mapping)?;
        let payload = serialize_control(&mapping)?;
        self.with_control_connection(move |connection| {
            connection
                .execute(
                    "INSERT INTO coin_name_mappings
                     (id, venue, kind, original_name, unified_name, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        mapping.id,
                        mapping.venue.as_str(),
                        coin_name_mapping_kind_text(mapping.kind),
                        mapping.original_name,
                        mapping.unified_name,
                        payload,
                    ],
                )
                .map(|_| ())
                .map_err(control_constraint_or_storage(
                    "coin name mapping source or unified name already exists",
                ))
        })
        .await
    }

    async fn list_coin_name_mappings(&self) -> Result<Vec<CoinNameMapping>, ControlStateError> {
        self.with_control_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id, venue, kind, original_name, unified_name, payload_json
                     FROM coin_name_mappings ORDER BY rowid ASC",
                )
                .map_err(control_storage_error)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                })
                .map_err(control_storage_error)?;
            rows.map(|row| {
                let (id, venue, kind, original_name, unified_name, payload) =
                    row.map_err(control_storage_error)?;
                let mapping =
                    deserialize_control::<CoinNameMapping>(&payload, "coin name mapping")?;
                if mapping.id != id
                    || mapping.venue.as_str() != venue
                    || coin_name_mapping_kind_text(mapping.kind) != kind
                    || mapping.original_name != original_name
                    || mapping.unified_name != unified_name
                    || !mapping.is_valid()
                {
                    return Err(ControlStateError::CorruptData(
                        "persisted coin name mapping is invalid".into(),
                    ));
                }
                Ok(mapping)
            })
            .collect()
        })
        .await
    }

    async fn delete_coin_name_mapping(&self, id: &str) -> Result<(), ControlStateError> {
        validate_control_identity(id, "coin name mapping")?;
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let changed = connection
                .execute("DELETE FROM coin_name_mappings WHERE id = ?1", params![id])
                .map_err(control_storage_error)?;
            if changed == 0 {
                return Err(ControlStateError::NotFound(format!(
                    "coin name mapping {id}"
                )));
            }
            Ok(())
        })
        .await
    }

    async fn insert_hedging(&self, record: HedgingRecord) -> Result<(), ControlStateError> {
        if !record.is_valid() || record.state.written_notional.is_some() {
            return Err(ControlStateError::InvalidRequest(
                "new hedging record is invalid or already has written notional".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            validate_hedging_strategy(
                &transaction,
                &record.state.hedging.strategy,
                &record.state.hedging.params,
            )?;
            ensure_active_pair_available(
                &transaction,
                None,
                &record.state.hedging.long.storage_key(),
                &record.state.hedging.short.storage_key(),
                &record.state.hedging.strategy,
                record.state.hedging.status,
            )?;
            let payload = serialize_control(&record.state.hedging)?;
            transaction
                .execute(
                    "INSERT INTO hedgings
                     (id, display_name, long_key, short_key, keyword, status, strategy,
                      created_at_ns, written_notional, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9)",
                    params![
                        record.state.hedging.id,
                        record.state.display_name,
                        record.state.hedging.long.storage_key(),
                        record.state.hedging.short.storage_key(),
                        record.state.keyword,
                        hedging_status_text(record.state.hedging.status),
                        record.state.hedging.strategy,
                        record.state.hedging.created_at_ns,
                        payload
                    ],
                )
                .map_err(control_constraint_or_storage(
                    "hedging already exists or conflicts",
                ))?;
            transaction
                .execute(
                    "INSERT INTO hedging_execution_settings (hedging_id, payload_json)
                     VALUES (?1, ?2)",
                    params![
                        record.state.hedging.id,
                        serialize_control(&record.execution)?
                    ],
                )
                .map_err(control_storage_error)?;
            transaction.commit().map_err(control_storage_error)
        })
        .await
    }

    async fn load_card_version(
        &self,
        id: &str,
    ) -> Result<Option<(HedgingRecord, i64)>, ControlStateError> {
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let tx = connection.transaction().map_err(control_storage_error)?;
            let result = load_hedging_record(&tx, &id)?
                .map(|record| revision(&tx, &id).map(|version| (record, version)))
                .transpose()?;
            tx.commit().map_err(control_storage_error)?;
            Ok(result)
        })
        .await
    }

    async fn card_command_receipt(
        &self,
        token_id: &str,
        key: &str,
        now_ms: i64,
    ) -> Result<Option<CardCommandReceipt>, ControlStateError> {
        let (token_id, key) = (token_id.to_owned(), key.to_owned());
        self.with_control_connection(move |connection| {
            card_commands::receipt(connection, &token_id, &key, now_ms)
        })
        .await
    }

    async fn accept_card_command(
        &self,
        request: CardCommandRequest,
    ) -> Result<CardCommandReceipt, ControlStateError> {
        self.with_control_connection(move |connection| card_commands::accept(connection, request))
            .await
    }

    async fn finish_card_command(&self, command_id: &str) -> Result<(), ControlStateError> {
        let command_id = command_id.to_owned();
        self.with_control_connection(move |connection| {
            let changed = connection.execute(
                "UPDATE card_command_receipts SET pending = 0 WHERE command_id = ?1 AND pending = 1",
                [command_id],
            ).map_err(control_storage_error)?;
            require_update(changed)
        }).await
    }

    async fn close_hedging(&self, id: &str) -> Result<StoredHedging, ControlStateError> {
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            let stored =
                card_commands::change_status(&tx, &id, revision(&tx, &id)?, CardCommand::Close {})?;
            tx.commit().map_err(control_storage_error)?;
            Ok(stored)
        })
        .await
    }

    async fn update_hedging(
        &self,
        update: HedgingUpdate,
        keyword: String,
    ) -> Result<StoredHedging, ControlStateError> {
        self.update_card_settings(update, keyword, None).await
    }

    async fn update_card_settings(
        &self,
        update: HedgingUpdate,
        keyword: String,
        expected_revision: Option<i64>,
    ) -> Result<StoredHedging, ControlStateError> {
        if !update.is_valid() || keyword.chars().any(char::is_whitespace) {
            return Err(ControlStateError::InvalidRequest(
                "hedging update or search keyword is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            let mut stored = load_stored_hedging(&transaction, &update.id)?
                .ok_or_else(|| ControlStateError::NotFound(format!("hedging {}", update.id)))?;
            let revision =
                expected_revision.map_or_else(|| revision(&transaction, &update.id), Ok)?;
            validate_hedging_strategy(&transaction, &update.strategy, &update.params)?;
            ensure_active_pair_available(
                &transaction,
                Some(&update.id),
                &update.long.storage_key(),
                &update.short.storage_key(),
                &update.strategy,
                update.status,
            )?;
            stored.hedging.long = update.long;
            stored.display_name = update.display_name;
            stored.hedging.short = update.short;
            stored.hedging.scale = update.scale;
            stored.hedging.quantity = update.quantity;
            stored.hedging.status = update.status;
            stored.hedging.strategy = update.strategy;
            stored.hedging.params = update.params;
            stored.hedging.position_ladder = update.position_ladder;
            stored.keyword = keyword;
            stored.written_notional = None;
            let changed = transaction
                .execute(
                    "UPDATE hedgings SET display_name = ?2, long_key = ?3, short_key = ?4,
                     keyword = ?5, status = ?6, strategy = ?7, written_notional = NULL,
                     payload_json = ?8, settings_revision = settings_revision + 1
                     WHERE id = ?1 AND settings_revision = ?9",
                    params![
                        stored.hedging.id,
                        stored.display_name,
                        stored.hedging.long.storage_key(),
                        stored.hedging.short.storage_key(),
                        stored.keyword,
                        hedging_status_text(stored.hedging.status),
                        stored.hedging.strategy,
                        serialize_control(&stored.hedging)?,
                        revision,
                    ],
                )
                .map_err(control_constraint_or_storage(
                    "active hedging leg conflicts",
                ))?;
            require_update(changed)?;
            transaction
                .execute(
                    "INSERT INTO hedging_execution_settings (hedging_id, payload_json)
                     VALUES (?1, ?2)
                     ON CONFLICT(hedging_id) DO UPDATE SET payload_json = excluded.payload_json",
                    params![stored.hedging.id, serialize_control(&update.execution)?],
                )
                .map_err(control_storage_error)?;
            transaction.commit().map_err(control_storage_error)?;
            Ok(stored)
        })
        .await
    }

    async fn rename_hedging(
        &self,
        id: &str,
        display_name: String,
        keyword: String,
    ) -> Result<StoredHedging, ControlStateError> {
        validate_control_identity(id, "hedging")?;
        if keyword.chars().any(char::is_whitespace) {
            return Err(ControlStateError::InvalidRequest(
                "hedging search keyword is invalid".into(),
            ));
        }
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            let mut stored = load_stored_hedging(&transaction, &id)?
                .ok_or_else(|| ControlStateError::NotFound(format!("hedging {id}")))?;
            stored.display_name = display_name;
            stored.keyword = keyword;
            if !stored.is_valid() {
                return Err(ControlStateError::InvalidRequest(
                    "hedging display name is invalid".into(),
                ));
            }
            let changed = transaction
                .execute(
                    "UPDATE hedgings SET display_name = ?2, keyword = ?3 WHERE id = ?1",
                    params![stored.hedging.id, stored.display_name, stored.keyword],
                )
                .map_err(control_storage_error)?;
            if changed != 1 {
                return Err(ControlStateError::NotFound(format!(
                    "hedging {}",
                    stored.hedging.id
                )));
            }
            transaction.commit().map_err(control_storage_error)?;
            Ok(stored)
        })
        .await
    }

    async fn delete_hedging(&self, id: &str) -> Result<(), ControlStateError> {
        validate_control_identity(id, "hedging")?;
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            connection
                .execute("DELETE FROM hedgings WHERE id = ?1", params![id])
                .map_err(control_storage_error)?;
            Ok(())
        })
        .await
    }

    async fn load_card_funding_snapshot(
        &self,
    ) -> Result<Option<arb_domain::CardFundingSnapshot>, ControlStateError> {
        self.with_control_connection(|connection| {
            let payload: Option<String> = connection
                .query_row(
                    "SELECT payload_json FROM card_funding_snapshot WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(control_storage_error)?;
            payload
                .map(|payload| deserialize_control(&payload, "card funding snapshot"))
                .transpose()
        })
        .await
    }

    async fn save_card_funding_snapshot(
        &self,
        snapshot: Option<arb_domain::CardFundingSnapshot>,
    ) -> Result<(), ControlStateError> {
        self.with_control_connection(move |connection| {
            if let Some(snapshot) = snapshot {
                connection.execute("INSERT INTO card_funding_snapshot (id, payload_json) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET payload_json = excluded.payload_json", params![serialize_control(&snapshot)?]).map_err(control_storage_error)?;
            } else {
                connection.execute("DELETE FROM card_funding_snapshot", []).map_err(control_storage_error)?;
            }
            Ok(())
        }).await
    }

    async fn pause_card(&self, id: &str) -> Result<(), ControlStateError> {
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            if let Some(stored) = load_stored_hedging(&transaction, &id)?
                && stored.hedging.status != HedgingStatus::Disabled
            {
                card_commands::change_status(
                    &transaction,
                    &id,
                    revision(&transaction, &id)?,
                    CardCommand::Disable {},
                )?;
            }
            transaction.commit().map_err(control_storage_error)
        })
        .await
    }

    async fn load_card_checkpoint(
        &self,
        id: &str,
    ) -> Result<Option<arb_domain::CardCheckpoint>, ControlStateError> {
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let value: Option<String> = connection
                .query_row(
                    "SELECT payload_json FROM card_state WHERE hedging_id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(control_storage_error)?;
            value
                .map(|value| deserialize_control(&value, "card state"))
                .transpose()
        })
        .await
    }

    async fn save_card_checkpoint(
        &self,
        id: &str,
        value: arb_domain::CardCheckpoint,
    ) -> Result<(), ControlStateError> {
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            connection.execute("INSERT INTO card_state (hedging_id, payload_json) SELECT id, ?2 FROM hedgings WHERE id = ?1 ON CONFLICT(hedging_id) DO UPDATE SET payload_json = excluded.payload_json", params![id, serialize_control(&value)?]).map_err(control_storage_error)?;
            Ok(())
        }).await
    }

    async fn apply_card_adjustment(&self, id: &str, at_ms: i64) -> Result<(), ControlStateError> {
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(control_storage_error)?;
            if let Some(mut record) = load_hedging_record(&transaction, &id)?
                && record.execution.card_options.adjustment.is_some_and(|value| value.at_ms == at_ms)
                && record.apply_card_adjustment(at_ms.saturating_add(1)) {
                require_update(transaction.execute(
                    "UPDATE hedgings SET payload_json = ?2, settings_revision = settings_revision + 1
                     WHERE id = ?1 AND settings_revision = ?3",
                    params![id, serialize_control(&record.state.hedging)?, revision(&transaction, &id)?],
                ).map_err(control_storage_error)?)?;
                transaction.execute("UPDATE hedging_execution_settings SET payload_json = ?2 WHERE hedging_id = ?1", params![id, serialize_control(&record.execution)?]).map_err(control_storage_error)?;
            }
            transaction.commit().map_err(control_storage_error)
        }).await
    }

    async fn list_card_profits(
        &self,
        id: &str,
    ) -> Result<Vec<arb_domain::CardProfit>, ControlStateError> {
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let mut query = connection.prepare("SELECT payload_json FROM card_profits WHERE hedging_id = ?1 ORDER BY created_at_ms DESC, id").map_err(control_storage_error)?;
            let values = query.query_map(params![id], |row| row.get::<_, String>(0)).map_err(control_storage_error)?;
            values.map(|value| deserialize_control(&value.map_err(control_storage_error)?, "card profit")).collect()
        }).await
    }

    async fn insert_card_profit(
        &self,
        profit: arb_domain::CardProfit,
    ) -> Result<(), ControlStateError> {
        validate_control_identity(&profit.id, "profit")?;
        validate_control_identity(&profit.hedging, "hedging")?;
        self.with_control_connection(move |connection| {
            connection.execute("INSERT INTO card_profits (id, hedging_id, created_at_ms, payload_json) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(id) DO NOTHING", params![profit.id, profit.hedging, profit.created_at_ms, serialize_control(&profit)?]).map_err(control_storage_error)?;
            Ok(())
        }).await
    }

    async fn delete_card_profit(&self, id: &str, profit_id: &str) -> Result<(), ControlStateError> {
        let (id, profit_id) = (id.to_owned(), profit_id.to_owned());
        self.with_control_connection(move |connection| {
            connection
                .execute(
                    "DELETE FROM card_profits WHERE hedging_id = ?1 AND id = ?2",
                    params![id, profit_id],
                )
                .map_err(control_storage_error)?;
            Ok(())
        })
        .await
    }

    async fn load_hedging(&self, id: &str) -> Result<Option<HedgingRecord>, ControlStateError> {
        validate_control_identity(id, "hedging")?;
        let id = id.to_owned();
        self.with_control_connection(move |connection| load_hedging_record(connection, &id))
            .await
    }

    async fn list_hedgings(&self) -> Result<Vec<HedgingRecord>, ControlStateError> {
        self.with_control_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT h.payload_json, h.display_name, h.keyword, h.written_notional, e.payload_json
                     FROM hedgings h
                     JOIN hedging_execution_settings e ON e.hedging_id = h.id
                     ORDER BY h.created_at_ns DESC, h.id ASC",
                )
                .map_err(control_storage_error)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .map_err(control_storage_error)?;
            let mut records = Vec::new();
            for row in rows {
                let (payload, display_name, keyword, written_notional, execution) =
                    row.map_err(control_storage_error)?;
                let record = decode_hedging_record_parts(
                    &payload,
                    display_name,
                    keyword,
                    written_notional.as_deref(),
                    &execution,
                )?;
                if !record.is_valid() {
                    return Err(ControlStateError::CorruptData(format!(
                        "hedging {} is invalid",
                        record.state.hedging.id
                    )));
                }
                records.push(record);
            }
            Ok(records)
        })
        .await
    }

    async fn query_hedgings(&self, query: HedgingQuery) -> Result<HedgingPage, ControlStateError> {
        if !query.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "hedging query is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| query_hedging_page(connection, &query))
            .await
    }

    async fn write_hedging_target(
        &self,
        update: HedgingTargetUpdate,
    ) -> Result<bool, ControlStateError> {
        if !update.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "hedging target update is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            let Some(mut stored) = load_stored_hedging(&transaction, &update.hedging)? else {
                return Ok(false);
            };
            if stored.hedging.status != HedgingStatus::Running
                || stored.hedging.strategy != update.expected_strategy
            {
                return Ok(false);
            }
            stored.hedging.quantity = update.quantity;
            stored.written_notional = Some(update.written_notional);
            let changed = transaction
                .execute(
                    "UPDATE hedgings SET written_notional = ?2, payload_json = ?3, settings_revision = settings_revision + 1
                     WHERE id = ?1 AND status = 'running' AND strategy = ?4 AND settings_revision = ?5",
                    params![
                        update.hedging,
                        update.written_notional.to_string(),
                        serialize_control(&stored.hedging)?,
                        update.expected_strategy,
                        revision(&transaction, &update.hedging)?,
                    ],
                )
                .map_err(control_storage_error)?;
            if changed != 1 {
                return Ok(false);
            }
            insert_adjustment(&transaction, &update.adjustment)?;
            transaction.commit().map_err(control_storage_error)?;
            Ok(true)
        })
        .await
    }

    async fn apply_forced_hedging_reduction(
        &self,
        reduction: ForcedHedgingReduction,
    ) -> Result<Option<StoredHedging>, ControlStateError> {
        if !reduction.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "forced hedging reduction is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            if transaction
                .query_row(
                    "SELECT 1 FROM hedging_forced_reductions WHERE event_id = ?1 LIMIT 1",
                    params![reduction.event_id],
                    |_| Ok(()),
                )
                .optional()
                .map_err(control_storage_error)?
                .is_some()
            {
                return Ok(None);
            }
            let Some(mut stored) = load_stored_hedging(&transaction, &reduction.hedging)? else {
                return Ok(None);
            };
            if !stored.hedging.status.is_active() || stored.hedging.is_manual_close() {
                return Ok(None);
            }
            let remaining = reduction
                .target_quantity
                .checked_sub(reduction.quantity)
                .ok_or_else(|| {
                    ControlStateError::InvalidRequest(
                        "forced hedging reduction cannot be represented".into(),
                    )
                })?
                .round_dp_with_strategy(12, rust_decimal::RoundingStrategy::ToZero);
            stored.hedging.quantity = remaining.max(rust_decimal::Decimal::ZERO).normalize();
            stored.written_notional = None;
            if stored.hedging.status == HedgingStatus::Running {
                stored.hedging.status = HedgingStatus::ReduceOnly;
            }
            let changed = transaction
                .execute(
                    "UPDATE hedgings SET status = ?2, written_notional = NULL, payload_json = ?3, settings_revision = settings_revision + 1
                     WHERE id = ?1 AND status IN ('running', 'reduce-only') AND settings_revision = ?4",
                    params![
                        stored.hedging.id,
                        hedging_status_text(stored.hedging.status),
                        serialize_control(&stored.hedging)?,
                        revision(&transaction, &stored.hedging.id)?,
                    ],
                )
                .map_err(control_storage_error)?;
            if changed != 1 {
                return Ok(None);
            }
            transaction
                .execute(
                    "INSERT INTO hedging_forced_reductions
                     (event_id, hedging, timestamp_ns, payload_json) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        reduction.event_id,
                        reduction.hedging,
                        reduction.timestamp_ns,
                        serialize_control(&reduction)?
                    ],
                )
                .map_err(control_constraint_or_storage(
                    "forced hedging reduction already exists",
                ))?;
            transaction.commit().map_err(control_storage_error)?;
            Ok(Some(stored))
        })
        .await
    }

    async fn list_adjustments(
        &self,
        hedging: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Adjustment>, ControlStateError> {
        if !(1..=10_000).contains(&limit) {
            return Err(ControlStateError::InvalidRequest(
                "adjustment limit must be within 1..=10000".into(),
            ));
        }
        if let Some(hedging) = hedging {
            validate_control_identity(hedging, "hedging")?;
        }
        let hedging = hedging.map(str::to_owned);
        self.with_control_connection(move |connection| {
            let sql = if hedging.is_some() {
                "SELECT payload_json FROM adjustments WHERE hedging = ?1
                 ORDER BY timestamp_ns DESC, id DESC LIMIT ?2"
            } else {
                "SELECT payload_json FROM adjustments WHERE ?1 IS NULL
                 ORDER BY timestamp_ns DESC, id DESC LIMIT ?2"
            };
            let mut statement = connection.prepare(sql).map_err(control_storage_error)?;
            let rows = statement
                .query_map(params![hedging, limit], |row| row.get::<_, String>(0))
                .map_err(control_storage_error)?;
            let mut adjustments = Vec::new();
            for row in rows {
                let payload = row.map_err(control_storage_error)?;
                let adjustment = deserialize_control::<Adjustment>(&payload, "adjustment")?;
                if !adjustment.is_valid() {
                    return Err(ControlStateError::CorruptData(format!(
                        "adjustment {} is invalid",
                        adjustment.id
                    )));
                }
                adjustments.push(adjustment);
            }
            Ok(adjustments)
        })
        .await
    }

    async fn query_adjustments(
        &self,
        query: AdjustmentQuery,
    ) -> Result<AdjustmentPage, ControlStateError> {
        if !query.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "adjustment query is invalid".into(),
            ));
        }
        self.with_control_connection(move |connection| query_adjustment_page(connection, &query))
            .await
    }

    async fn insert_pair_definition(
        &self,
        definition: PairDefinition,
    ) -> Result<(), ControlStateError> {
        if !definition.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "pair definition is invalid".into(),
            ));
        }
        let payload = serde_json::to_string(&definition)
            .map_err(|error| ControlStateError::InvalidRequest(error.to_string()))?;
        self.with_connection(move |connection| {
            connection
                .execute(
                    "INSERT INTO pair_definitions (id, kind, created_at_ns, payload_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        definition.id,
                        match definition.kind {
                            arb_domain::PairDefinitionKind::Opportunity => "opportunity",
                            arb_domain::PairDefinitionKind::Strategy => "strategy",
                        },
                        definition.created_at_ns,
                        payload
                    ],
                )
                .map(|_| ())
                .map_err(|error| {
                    if is_constraint(&error) {
                        PersistenceError::Conflict("pair definition already exists".into())
                    } else {
                        PersistenceError::Storage(error.to_string())
                    }
                })
        })
        .await
        .map_err(persistence_to_control_error)
    }

    async fn update_pair_definition(
        &self,
        definition: PairDefinition,
    ) -> Result<(), ControlStateError> {
        if !definition.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "pair definition is invalid".into(),
            ));
        }
        let payload = serialize_control(&definition)?;
        self.with_control_connection(move |connection| {
            let changed = connection
                .execute(
                    "UPDATE pair_definitions
                     SET kind = ?2, created_at_ns = ?3, payload_json = ?4
                     WHERE id = ?1",
                    params![
                        definition.id,
                        match definition.kind {
                            arb_domain::PairDefinitionKind::Opportunity => "opportunity",
                            arb_domain::PairDefinitionKind::Strategy => "strategy",
                        },
                        definition.created_at_ns,
                        payload
                    ],
                )
                .map_err(control_storage_error)?;
            if changed == 0 {
                return Err(ControlStateError::NotFound(format!(
                    "pair definition {}",
                    definition.id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn list_pair_definitions(&self) -> Result<Vec<PairDefinition>, ControlStateError> {
        self.with_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT payload_json FROM pair_definitions ORDER BY created_at_ns ASC, id ASC",
                )
                .map_err(storage_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(storage_error)?;
            let mut definitions = Vec::new();
            for row in rows {
                let payload = row.map_err(storage_error)?;
                let definition = serde_json::from_str::<PairDefinition>(&payload)
                    .map_err(|error| PersistenceError::CorruptData(error.to_string()))?;
                if !definition.is_valid() {
                    return Err(PersistenceError::CorruptData(format!(
                        "pair definition {} is invalid",
                        definition.id
                    )));
                }
                definitions.push(definition);
            }
            Ok(definitions)
        })
        .await
        .map_err(persistence_to_control_error)
    }

    async fn delete_pair_definition(
        &self,
        id: &str,
        deleted_at_ns: i64,
    ) -> Result<(), ControlStateError> {
        validate_control_identity(id, "pair definition")?;
        if deleted_at_ns < 0 {
            return Err(ControlStateError::InvalidRequest(
                "pair definition deletion timestamp must be non-negative".into(),
            ));
        }
        let id = id.to_owned();
        self.with_control_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(control_storage_error)?;
            transaction
                .execute(
                    "DELETE FROM pair_targets WHERE definition_id = ?1",
                    params![&id],
                )
                .map_err(control_storage_error)?;
            transaction
                .execute("DELETE FROM pair_definitions WHERE id = ?1", params![&id])
                .map_err(control_storage_error)?;
            transaction
                .execute(
                    "INSERT INTO pair_definition_tombstones (id, deleted_at_ns)
                     VALUES (?1, ?2)
                     ON CONFLICT(id) DO UPDATE SET deleted_at_ns = excluded.deleted_at_ns",
                    params![id, deleted_at_ns],
                )
                .map_err(control_storage_error)?;
            transaction.commit().map_err(control_storage_error)
        })
        .await
    }

    async fn list_deleted_pair_definition_ids(&self) -> Result<Vec<String>, ControlStateError> {
        self.with_control_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id FROM pair_definition_tombstones ORDER BY deleted_at_ns ASC, id ASC",
                )
                .map_err(control_storage_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(control_storage_error)?;
            let mut ids = Vec::new();
            for row in rows {
                let id = row.map_err(control_storage_error)?;
                if id.trim().is_empty() {
                    return Err(ControlStateError::CorruptData(
                        "pair definition tombstone has an empty id".into(),
                    ));
                }
                ids.push(id);
            }
            Ok(ids)
        })
        .await
    }

    async fn upsert_pair_target(
        &self,
        target: PersistedPairTarget,
    ) -> Result<(), ControlStateError> {
        if !target.is_valid() {
            return Err(ControlStateError::InvalidRequest(
                "pair target is invalid".into(),
            ));
        }
        let payload = serde_json::to_string(&target)
            .map_err(|error| ControlStateError::InvalidRequest(error.to_string()))?;
        self.with_connection(move |connection| {
            let revision = i64::try_from(target.revision).map_err(|_| {
                PersistenceError::InvalidRequest("pair target revision exceeds SQLite range".into())
            })?;
            let changed = connection
                .execute(
                    "INSERT INTO pair_targets
                     (definition_id, revision, updated_at_ns, payload_json)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(definition_id) DO UPDATE SET
                       revision = excluded.revision,
                       updated_at_ns = excluded.updated_at_ns,
                       payload_json = excluded.payload_json
                     WHERE excluded.revision > pair_targets.revision
                        OR (excluded.revision = pair_targets.revision
                            AND excluded.payload_json = pair_targets.payload_json)",
                    params![
                        target.definition_id,
                        revision,
                        target.updated_at_ns,
                        payload
                    ],
                )
                .map_err(storage_error)?;
            if changed == 0 {
                return Err(PersistenceError::Conflict(
                    "pair target revision moved backwards or was reused".into(),
                ));
            }
            Ok(())
        })
        .await
        .map_err(persistence_to_control_error)
    }

    async fn load_pair_target(
        &self,
        definition_id: &str,
    ) -> Result<Option<PersistedPairTarget>, ControlStateError> {
        if definition_id.trim().is_empty() {
            return Err(ControlStateError::InvalidRequest(
                "pair target lookup requires an identity".into(),
            ));
        }
        let definition_id = definition_id.to_owned();
        self.with_connection(move |connection| {
            let payload = connection
                .query_row(
                    "SELECT payload_json FROM pair_targets WHERE definition_id = ?1",
                    params![definition_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?;
            payload
                .map(|payload| {
                    let target = serde_json::from_str::<PersistedPairTarget>(&payload)
                        .map_err(|error| PersistenceError::CorruptData(error.to_string()))?;
                    if !target.is_valid() {
                        return Err(PersistenceError::CorruptData(
                            "persisted pair target is invalid".into(),
                        ));
                    }
                    Ok(target)
                })
                .transpose()
        })
        .await
        .map_err(persistence_to_control_error)
    }
}

fn validate_coin_name_mapping(mapping: &CoinNameMapping) -> Result<(), ControlStateError> {
    validate_control_identity(&mapping.id, "coin name mapping")?;
    if mapping.is_valid() {
        Ok(())
    } else {
        Err(ControlStateError::InvalidRequest(
            "coin name mapping is invalid".into(),
        ))
    }
}

const fn coin_name_mapping_kind_text(kind: PairMarketKind) -> &'static str {
    match kind {
        PairMarketKind::Spot => "spot",
        PairMarketKind::Contract => "contract",
        PairMarketKind::Margin | PairMarketKind::Other => "invalid",
    }
}
