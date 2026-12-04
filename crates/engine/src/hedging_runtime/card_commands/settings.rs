//! Console card settings use typed inputs and commit through the control-state port before updating runtime workers.
//! Callers supply catalog and leverage reads and translate validation failures into their own transport.

use super::HedgingRuntime;
use crate::{
    PairCatalogStore,
    runtime_support::{random_resource_id, unix_timestamp_ns},
};
use arb_domain::{
    AccountScope, EpisodeLeg, FuturesRatioConfig, Hedging, HedgingExecutionSettings, HedgingLeg,
    HedgingNotionalExecutionSettings, HedgingRecord, HedgingStatus, HedgingUpdate, LeverageLimits,
    MarketType, PairMarketKind, PositionSide, SPOT_RATIO_STRATEGY_ID,
    SPREAD_THRESHOLD_POSITION_STRATEGY_ID, StoredHedging, TradingMode, is_ratio_strategy,
};
use arb_ports::ControlStateError;
use rust_decimal::Decimal;

#[derive(Debug, thiserror::Error)]
pub enum CardSettingsError {
    #[error("{message}")]
    Invalid { code: &'static str, message: String },
    #[error("card {0} does not exist")]
    Missing(String),
    #[error("{message}")]
    Duplicate {
        message: String,
        legs: Option<Box<(HedgingLeg, HedgingLeg)>>,
    },
    #[error("the card has open positions, unknown positions, or pending orders")]
    PairNotFlat {
        long_pending: bool,
        short_pending: bool,
        long_quantity: Option<Decimal>,
        short_quantity: Option<Decimal>,
    },
    #[error("unknown market selection {0}")]
    UnknownWireMarket(String),
    #[error("{0}")]
    LeverageUnavailable(String),
    #[error("invalid projected market")]
    InvalidProjection,
    #[error(transparent)]
    Storage(#[from] ControlStateError),
    #[error(transparent)]
    Internal(anyhow::Error),
    #[error("invalid global card settings")]
    InvalidGlobalSettings,
    #[error("both legs use the same trading surface")]
    DuplicateLegs,
}

impl CardSettingsError {
    #[must_use]
    pub fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::Invalid {
            code,
            message: message.into(),
        }
    }
}

/// Read-only dependencies used to check a submitted card before applying it.
#[async_trait::async_trait]
pub trait CardSettingsQueries: Sync {
    /// Reads leverage limits for the selected account and market.
    ///
    /// # Errors
    /// Returns an error when the selected leg cannot provide leverage limits.
    async fn leverage_limits(&self, leg: &HedgingLeg) -> Result<LeverageLimits, CardSettingsError>;

    /// Checks that a persisted leg can be represented by the caller.
    ///
    /// # Errors
    /// Returns an error for a market outside the caller's representation.
    fn check_leg_projection(&self, leg: &HedgingLeg) -> Result<(), CardSettingsError>;
}

#[must_use]
pub const fn supports_leverage(market_type: MarketType) -> bool {
    matches!(
        market_type,
        MarketType::Futures
            | MarketType::Swap
            | MarketType::UsdmFutures
            | MarketType::CrossExFutures
    )
}

#[derive(Debug)]
#[allow(clippy::struct_excessive_bools, clippy::option_option)]
pub struct CreateCardSettings {
    pub card_options: arb_domain::CardOptions,
    pub name: String,
    pub long: Result<HedgingLeg, String>,
    pub short: Result<HedgingLeg, String>,
    pub max_position_notional: Decimal,
    pub min_order_notional: Decimal,
    pub max_order_notional: Decimal,
    pub entry_spread_bps: Decimal,
    pub exit_spread_bps: Decimal,
    pub futures_ratio: Option<FuturesRatioConfig>,
    pub position_ladder: Option<arb_domain::PositionLadder>,
    pub execution_mode: TradingMode,
    pub disable_open: bool,
    pub disable_close: bool,
    pub stop_loss: Option<Decimal>,
    pub full_to_disable_open: bool,
    pub stop_after_round: bool,
    pub ab_first: Option<EpisodeLeg>,
    pub mmr_forbid_open: Decimal,
    pub mmr_force_reduce: Decimal,
    pub liq_forbid_open: Decimal,
    pub liq_force_reduce: Decimal,
    pub enabled: bool,
    pub slippage_ticks: u32,
    pub long_leverage: Option<Decimal>,
    pub short_leverage: Option<Decimal>,
}

#[derive(Debug)]
#[allow(clippy::struct_excessive_bools, clippy::option_option)]
pub struct UpdateCardSettings {
    pub card_options: Option<arb_domain::CardOptions>,
    pub name: Option<String>,
    pub swap_legs: bool,
    pub long: Option<Result<HedgingLeg, String>>,
    pub short: Option<Result<HedgingLeg, String>>,
    pub scale: Decimal,
    pub quantity: Decimal,
    pub status: HedgingStatus,
    pub strategy: String,
    pub params: Vec<Option<Decimal>>,
    pub position_ladder: Option<Option<arb_domain::PositionLadder>>,
    pub execution_mode: Option<TradingMode>,
    pub disable_open: Option<bool>,
    pub disable_close: Option<bool>,
    pub stop_loss: Option<Option<Decimal>>,
    pub full_to_disable_open: Option<bool>,
    pub stop_after_round: Option<bool>,
    pub ab_first: Option<Option<EpisodeLeg>>,
    pub mmr_forbid_open: Option<Decimal>,
    pub mmr_force_reduce: Option<Decimal>,
    pub liq_forbid_open: Option<Decimal>,
    pub liq_force_reduce: Option<Decimal>,
    pub max_position_notional: Decimal,
    pub min_order_notional: Option<Decimal>,
    pub max_order_notional: Option<Decimal>,
    pub slippage_ticks: u32,
    pub long_leverage: Option<Decimal>,
    pub short_leverage: Option<Decimal>,
}

impl HedgingRuntime {
    /// Validates and persists a new card before starting its runtime.
    ///
    /// # Errors
    /// Returns validation, storage, or runtime synchronization errors.
    #[allow(clippy::too_many_lines)]
    pub async fn create_card(
        &self,
        catalog: &PairCatalogStore,
        queries: &dyn CardSettingsQueries,
        actor: &str,
        mut request: CreateCardSettings,
    ) -> Result<(), CardSettingsError> {
        // 先验证两条腿的结构和市场目录，再把记录持久化；交易方向完全由用户选择，控制面不根据
        // 产品类别猜测组合是否“合理”。只有持久化成功才同步 HedgingRuntime。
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
            return Err(CardSettingsError::invalid(
                "exit_spread_invalid",
                "平仓价差（bps）必须小于开仓价差（bps）。",
            ));
        }
        let long = request.long.map_err(CardSettingsError::UnknownWireMarket)?;
        let short = request
            .short
            .map_err(CardSettingsError::UnknownWireMarket)?;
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
        validate_hedging_combination(&long, &short)?;
        validate_amount_pair_assets(catalog, &long, &short).await?;
        let long_leverage = configured_leverage(&long, request.long_leverage, Some(Decimal::ONE))?;
        let short_leverage =
            configured_leverage(&short, request.short_leverage, Some(Decimal::ONE))?;
        // 旧客户端省略字段仍默认 1x；显式选择必须来自该账户产品的交易所范围。
        validate_selected_leverages(
            queries,
            &long,
            &short,
            request.long_leverage.and(long_leverage),
            request.short_leverage.and(short_leverage),
        )
        .await?;
        let record = HedgingRecord {
            state: StoredHedging {
                hedging: Hedging {
                    id: random_resource_id().map_err(CardSettingsError::Internal)?,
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
                    created_at_ns: unix_timestamp_ns().map_err(CardSettingsError::Internal)?,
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
        self.state
            .insert_hedging(record.clone())
            .await
            .map_err(|error| match error {
                ControlStateError::Conflict(message) => CardSettingsError::Duplicate {
                    message,
                    legs: None,
                },
                error => CardSettingsError::Storage(error),
            })?;
        tracing::info!(
            event = "hedging.status.persisted",
            hedging = %record.state.hedging.id,
            source = "control-create",
            actor = actor,
            previous_status = "missing",
            requested_status = record.state.hedging.status.as_str(),
            stored_status = record.state.hedging.status.as_str(),
            "Hedging 状态已持久化"
        );
        self.sync(&record.state.hedging.id, "control-create")
            .await
            .map_err(CardSettingsError::Internal)?;
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    /// Persists a complete settings edit and restores the old worker if a rebind fails.
    ///
    /// # Errors
    /// Returns validation, storage, or runtime synchronization errors.
    pub async fn update_card(
        &self,
        catalog: &PairCatalogStore,
        queries: &dyn CardSettingsQueries,
        id: &str,
        actor: &str,
        request: &UpdateCardSettings,
    ) -> Result<(), CardSettingsError> {
        // 稳定 ID/created_at 不变：先校验完整候选，交易面变化时停止旧运行时并检查新旧两组空仓，
        // 再一次持久化并同步新运行时；持久化前失败恢复旧运行时，不让草稿分两次请求部分生效。
        let (current, revision) = self
            .state
            .load_card_version(id)
            .await?
            .ok_or_else(|| CardSettingsError::Missing(id.to_owned()))?;
        let display_name = request
            .name
            .as_deref()
            .unwrap_or(&current.state.display_name)
            .to_owned();
        validate_hedging_display_name(&display_name)?;
        let (candidate_long, candidate_short) =
            resolve_update_legs(&current.state.hedging, request)?;
        let legs_supplied = request.swap_legs || request.long.is_some() || request.short.is_some();
        let long_changed = candidate_long != current.state.hedging.long;
        let short_changed = candidate_short != current.state.hedging.short;
        let legs_changed = long_changed || short_changed;
        if legs_supplied {
            validate_amount_pair_assets(catalog, &candidate_long, &candidate_short).await?;
        }
        let execution =
            update_execution_settings(request, &current, &candidate_long, &candidate_short)?;
        let maximum = request.max_position_notional;
        let ratio = if is_ratio_strategy(&request.strategy) {
            let config = FuturesRatioConfig::from_params(&request.params).ok_or_else(|| {
                CardSettingsError::invalid(
                    "futures_ratio_invalid",
                    "期汇需要正数开仓比值、比其大的平仓比值及正数持仓价值比例。",
                )
            })?;
            let inferred_strategy =
                validate_ratio_strategy(config, &candidate_long, &candidate_short)?;
            if inferred_strategy != request.strategy.as_str() {
                return Err(CardSettingsError::invalid(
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
            return Err(CardSettingsError::invalid(
                "position_ladder_mode_changed",
                "切换策略类型时必须明确替换或清除阶梯，避免沿用不同单位的阈值。",
            ));
        }
        let position_ladder = request
            .position_ladder
            .as_ref()
            .unwrap_or(&current.state.hedging.position_ladder);
        validate_position_ladder(position_ladder.as_ref(), ratio.is_some(), maximum)?;
        if (ratio.is_none()
            && (request.strategy != SPREAD_THRESHOLD_POSITION_STRATEGY_ID
                || request.scale != Decimal::ONE))
            || request.params.first().copied().flatten() != Some(maximum)
        {
            return Err(CardSettingsError::invalid(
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
            return Err(CardSettingsError::Storage(ControlStateError::CardClosing));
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
            request,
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
                queries,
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
        queries.check_leg_projection(&next.long)?;
        queries.check_leg_projection(&next.short)?;
        let keyword = hedging_keyword(&next, &display_name);
        if runtime_configuration_changed && !legs_supplied {
            // Preserve legacy updates' catalog/quote validation for the stored pair.
            validate_amount_pair_assets(catalog, &next.long, &next.short).await?;
        }
        let _settings = self.lock_card_settings().await;
        let stored = if runtime_configuration_changed {
            let update = HedgingUpdate {
                id: id.to_owned(),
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
                self.stop(id).await;
                if let Err(error) = self
                    .ensure_hedging_pair_can_swap(&current.state.hedging)
                    .await
                {
                    self.restore_hedging_after_failed_rebind(id).await;
                    return Err(error);
                }
                if let Err(error) = self.ensure_hedging_pair_can_swap(&next).await {
                    self.restore_hedging_after_failed_rebind(id).await;
                    return Err(error);
                }
            }
            match self.persist_hedging_update(update, keyword, revision).await {
                Ok(stored) => stored,
                Err(error) => {
                    if rebind_required {
                        self.restore_hedging_after_failed_rebind(id).await;
                    }
                    return Err(error);
                }
            }
        } else {
            self.state.rename_hedging(id, display_name, keyword).await?
        };
        if request.disable_open == Some(false) {
            // An explicit operator re-enable also ends an unfinished stop-loss close.
            let card = self.runtime_hedgings.card(id).await;
            let mut card = card.lock().await;
            card.disable_open = false;
            card.stop_loss_closing = false;
        }
        log_hedging_update(
            id,
            actor,
            previous_status,
            requested_status,
            &stored,
            swap_legs,
        );
        if rebind_required {
            self.runtime_hedgings.clear_closing_ratio(id).await;
        }
        if runtime_configuration_changed {
            self.sync_card_settings(id)
                .await
                .map_err(CardSettingsError::Internal)?;
        }
        Ok(())
    }

    /// Stops the current worker, verifies flatness and swaps the stored legs.
    ///
    /// # Errors
    /// Returns validation, storage, or runtime synchronization errors.
    pub async fn swap_card_legs(
        &self,
        catalog: &PairCatalogStore,
        id: &str,
        actor: &str,
    ) -> Result<(), CardSettingsError> {
        let _settings = self.lock_card_settings().await;
        let (current, revision) = self
            .state
            .load_card_version(id)
            .await?
            .ok_or_else(|| CardSettingsError::Missing(id.to_owned()))?;

        if current.state.hedging.is_manual_close() {
            return Err(CardSettingsError::Storage(ControlStateError::CardClosing));
        }
        // 先停止并 join 旧 Worker，确保不会在换腿检查与持久化之间继续产生旧方向订单。
        // stop 同时从共享运行快照移除本策略，因此独立补仓器也不会接手这段控制面变更窗口。
        self.stop(id).await;
        let swap_result = self.swap_stopped_hedging(catalog, current, revision).await;
        let stored = match swap_result {
            Ok(stored) => stored,
            Err(error) => {
                if let Err(sync_error) = self.sync(id, "control-swap-restore").await {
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
            actor = actor,
            long = %stored.hedging.long.storage_key(),
            short = %stored.hedging.short.storage_key(),
            "Hedging 两腿已互换并持久化"
        );
        self.sync(id, "control-swap")
            .await
            .map_err(CardSettingsError::Internal)?;
        Ok(())
    }

    async fn swap_stopped_hedging(
        &self,
        catalog: &PairCatalogStore,
        current: HedgingRecord,
        revision: i64,
    ) -> Result<StoredHedging, CardSettingsError> {
        let hedging = &current.state.hedging;
        self.ensure_hedging_pair_can_swap(hedging).await?;
        let mut next = hedging.clone();
        std::mem::swap(&mut next.long, &mut next.short);
        if is_ratio_strategy(&next.strategy) {
            let config = FuturesRatioConfig::from_params(&next.params).ok_or_else(|| {
                CardSettingsError::invalid(
                    "futures_ratio_invalid",
                    "比值策略参数不完整，不能互换两腿。",
                )
            })?;
            if validate_ratio_strategy(config, &next.long, &next.short)? != next.strategy.as_str() {
                return Err(CardSettingsError::invalid(
                    "ratio_strategy_market_invalid",
                    "SR 必须是 A 现货/B 合约，FR 必须是 A/B 合约，不能通过互换改变策略类型。",
                ));
            }
        }
        validate_amount_pair_assets(catalog, &next.long, &next.short).await?;
        let display_name = current.state.display_name;
        let keyword = hedging_keyword(&next, &display_name);
        let mut execution = current.execution;
        std::mem::swap(
            &mut execution.long_slippage_ticks,
            &mut execution.short_slippage_ticks,
        );
        std::mem::swap(&mut execution.long_leverage, &mut execution.short_leverage);
        self.state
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
                ControlStateError::Conflict(message) => CardSettingsError::Duplicate {
                    message,
                    legs: None,
                },
                error => CardSettingsError::Storage(error),
            })
    }

    async fn ensure_hedging_pair_can_swap(
        &self,
        hedging: &Hedging,
    ) -> Result<(), CardSettingsError> {
        let long_scope = AccountScope {
            venue: hedging.long.venue,
            account_id: hedging.long.account_id.clone(),
        };
        let short_scope = AccountScope {
            venue: hedging.short.venue,
            account_id: hedging.short.account_id.clone(),
        };
        let (long_pending, short_pending) = tokio::join!(
            self.accounts.has_pending_position_intents(
                &long_scope,
                hedging.long.market_type,
                &hedging.long.instrument,
            ),
            self.accounts.has_pending_position_intents(
                &short_scope,
                hedging.short.market_type,
                &hedging.short.instrument,
            ),
        );
        let (long_position, short_position) = tokio::join!(
            self.accounts
                .strategy_position(&hedging.id, &hedging.long, PositionSide::Long),
            self.accounts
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
            return Err(CardSettingsError::PairNotFlat {
                long_pending,
                short_pending,
                long_quantity: long_position.map(|position| position.quantity),
                short_quantity: short_position.map(|position| position.quantity),
            });
        }
        Ok(())
    }

    async fn restore_hedging_after_failed_rebind(&self, id: &str) {
        if let Err(sync_error) = self.sync(id, "control-rebind-restore").await {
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
        &self,
        update: HedgingUpdate,
        keyword: String,
        revision: i64,
    ) -> Result<StoredHedging, CardSettingsError> {
        let legs = (update.long.clone(), update.short.clone());
        self.state
            .update_card_settings(update, keyword, Some(revision))
            .await
            .map_err(|error| match error {
                ControlStateError::Conflict(message) => CardSettingsError::Duplicate {
                    message,
                    legs: Some(Box::new(legs)),
                },
                error => CardSettingsError::Storage(error),
            })
    }

    /// Deletes the persisted card before stopping and joining its worker.
    ///
    /// # Errors
    /// Returns a storage error when deletion fails.
    pub async fn delete_card(&self, id: &str) -> Result<(), CardSettingsError> {
        // 删除先落 ControlState，再停止 HedgingRuntime；停止是幂等的，之后新请求不会再从
        // 持久化定义恢复该 Hedging。
        self.state.delete_hedging(id).await?;
        self.stop(id).await;
        Ok(())
    }
}

/// Resolves the requested trading surfaces against the saved card.
///
/// # Errors
/// Returns an error for incomplete, ambiguous, or invalid leg selections.
pub fn resolve_update_legs(
    current: &Hedging,
    request: &UpdateCardSettings,
) -> Result<(HedgingLeg, HedgingLeg), CardSettingsError> {
    let explicit = request.swap_legs || request.long.is_some() || request.short.is_some();
    if request.swap_legs && (request.long.is_some() || request.short.is_some()) {
        return Err(CardSettingsError::invalid(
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
        (Some(_), None, _) | (None, Some(_), _) => Err(CardSettingsError::invalid(
            "hedging_legs_incomplete",
            "显式换腿必须同时提供 long 和 short 两腿。",
        )),
        (Some(_), Some(_), true) => unreachable!("swap with explicit legs was rejected above"),
        (Some(long), Some(short), false) => Ok((
            long.clone().map_err(CardSettingsError::UnknownWireMarket)?,
            short
                .clone()
                .map_err(CardSettingsError::UnknownWireMarket)?,
        )),
    }?;
    if explicit {
        validate_hedging_leg(&legs.0)?;
        validate_hedging_leg(&legs.1)?;
        validate_hedging_combination(&legs.0, &legs.1)?;
    }
    Ok(legs)
}

fn validate_ratio_strategy(
    config: FuturesRatioConfig,
    long: &HedgingLeg,
    short: &HedgingLeg,
) -> Result<&'static str, CardSettingsError> {
    if !config.is_valid() {
        return Err(CardSettingsError::invalid(
            "futures_ratio_invalid",
            "比值策略需要正数开仓比值、比其大的平仓比值及正数持仓价值比例；回归值留空或为正数。",
        ));
    }
    let strategy = arb_domain::ratio_strategy_for_markets(long.market_type, short.market_type)
        .ok_or_else(|| {
            CardSettingsError::invalid(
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
        return Err(CardSettingsError::invalid(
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

fn validate_card_options(record: &HedgingRecord) -> Result<(), CardSettingsError> {
    let options = record.execution.card_options;
    let h = &record.state.hedging;
    let ff = !is_ratio_strategy(&h.strategy)
        && PairMarketKind::from_market_type(h.long.market_type) == PairMarketKind::Contract
        && PairMarketKind::from_market_type(h.short.market_type) == PairMarketKind::Contract;
    if !options.is_valid() || (options.transfer.is_some() && !ff) {
        return Err(CardSettingsError::invalid(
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
            return Err(CardSettingsError::invalid(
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
) -> Result<(), CardSettingsError> {
    if stop_loss.is_some_and(|value| {
        if ratio_strategy {
            value <= Decimal::ZERO
        } else {
            !(-Decimal::from(1000)..=Decimal::from(1000)).contains(&value)
        }
    }) {
        return Err(CardSettingsError::invalid(
            "stop_loss_invalid",
            "普通止损须在 -1000 到 1000 bps 之间；比值止损必须大于 0。",
        ));
    }
    if percentages
        .into_iter()
        .any(|value| !(Decimal::ZERO..=Decimal::from(100_u32)).contains(&value))
    {
        return Err(CardSettingsError::invalid(
            "execution_risk_threshold_invalid",
            "风险阈值必须在 0 到 100 之间，0 表示禁用。",
        ));
    }
    let is_spot = |leg: &HedgingLeg| {
        PairMarketKind::from_market_type(leg.market_type) == PairMarketKind::Spot
    };
    if ab_first.is_some() && (ratio_strategy || !is_spot(long)) {
        return Err(CardSettingsError::invalid(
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
        return Err(CardSettingsError::invalid(
            "ab_first_invalid",
            "A/B 首腿偏好只支持 A 为现货的 SF 或 SS 策略。",
        ));
    }
    Ok(())
}

fn validate_hedging_combination(
    long: &HedgingLeg,
    short: &HedgingLeg,
) -> Result<(), CardSettingsError> {
    if long == short {
        return Err(CardSettingsError::DuplicateLegs);
    }
    Ok(())
}

#[must_use]
pub fn apply_hedging_update(
    current: &Hedging,
    request: &UpdateCardSettings,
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
) -> Result<(), CardSettingsError> {
    if ladder.is_some_and(|ladder| !ladder.is_valid(futures_ratio, maximum)) {
        return Err(CardSettingsError::invalid(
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

/// Validates the maximum position notional.
///
/// # Errors
/// Returns an error when the maximum is nonpositive.
pub fn validate_notional_execution(
    settings: HedgingNotionalExecutionSettings,
) -> Result<(), CardSettingsError> {
    if !settings.is_valid() {
        return Err(CardSettingsError::invalid(
            "notional_execution_invalid",
            "最大仓位金额必须大于 0。",
        ));
    }
    Ok(())
}

fn validate_order_notionals(minimum: Decimal, maximum: Decimal) -> Result<(), CardSettingsError> {
    if !(HedgingExecutionSettings {
        min_order_notional: minimum,
        max_order_notional: maximum,
        ..HedgingExecutionSettings::default()
    })
    .is_valid()
    {
        return Err(CardSettingsError::invalid(
            "order_notional_invalid",
            "单笔最小金额必须大于 0 且不超过单笔最大金额。",
        ));
    }
    Ok(())
}

/// Applies execution-setting edits to the stored defaults.
///
/// # Errors
/// Returns an error when the requested amounts, controls, or leverage are invalid.
pub fn update_execution_settings(
    request: &UpdateCardSettings,
    current: &HedgingRecord,
    long: &HedgingLeg,
    short: &HedgingLeg,
) -> Result<HedgingExecutionSettings, CardSettingsError> {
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

#[must_use]
pub fn existing_or_default_leverage(current: &HedgingRecord, leg: &HedgingLeg) -> Option<Decimal> {
    if leg == &current.state.hedging.long {
        current.execution.long_leverage
    } else if leg == &current.state.hedging.short {
        current.execution.short_leverage
    } else if supports_leverage(leg.market_type) {
        Some(Decimal::ONE)
    } else {
        None
    }
}

/// Resolves explicit or default leverage for a single leg.
///
/// # Errors
/// Returns an error for unsupported or invalid explicit leverage.
pub fn configured_leverage(
    leg: &HedgingLeg,
    requested: Option<Decimal>,
    fallback: Option<Decimal>,
) -> Result<Option<Decimal>, CardSettingsError> {
    if !supports_leverage(leg.market_type) {
        if requested.is_some() {
            return Err(CardSettingsError::invalid(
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
        return Err(CardSettingsError::invalid(
            "leverage_invalid",
            "杠杆倍数必须是大于等于 1 的整数。",
        ));
    }
    Ok(leverage)
}

async fn validate_selected_leverages(
    queries: &dyn CardSettingsQueries,
    long: &HedgingLeg,
    short: &HedgingLeg,
    long_leverage: Option<Decimal>,
    short_leverage: Option<Decimal>,
) -> Result<(), CardSettingsError> {
    async fn validate(
        queries: &dyn CardSettingsQueries,
        leg: &HedgingLeg,
        value: Option<Decimal>,
    ) -> Result<(), CardSettingsError> {
        let Some(value) = value else { return Ok(()) };
        let limits = queries.leverage_limits(leg).await?;
        if !limits.contains(value) {
            return Err(CardSettingsError::invalid(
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
        validate(queries, long, long_leverage),
        validate(queries, short, short_leverage)
    )?;
    Ok(())
}

async fn validate_amount_pair_assets(
    catalog: &PairCatalogStore,
    long: &HedgingLeg,
    short: &HedgingLeg,
) -> Result<(), CardSettingsError> {
    let long_pair = catalog
        .get(long.venue, long.market_type, &long.instrument)
        .await
        .ok_or_else(|| {
            CardSettingsError::invalid(
                "hedging_pair_not_found",
                format!("币对目录中找不到 {}。", long.instrument),
            )
        })?;
    let short_pair = catalog
        .get(short.venue, short.market_type, &short.instrument)
        .await
        .ok_or_else(|| {
            CardSettingsError::invalid(
                "hedging_pair_not_found",
                format!("币对目录中找不到 {}。", short.instrument),
            )
        })?;
    if arb_domain::position_amount_quote_unit(&long_pair.quote_asset, &short_pair.quote_asset)
        .is_none()
    {
        return Err(CardSettingsError::invalid(
            "hedging_quote_asset_mismatch",
            "两腿须有相同计价币，或同为 USD 稳定币（USDT/USDC/USD/FDUSD/USD1）；开平信号按实时汇率换算，金额仍按各腿原币计。",
        ));
    }
    Ok(())
}

/// Checks whether a leg is supported by the configured market capabilities.
///
/// # Errors
/// Returns an error for an unsupported market.
pub fn validate_hedging_leg(leg: &HedgingLeg) -> Result<(), CardSettingsError> {
    // 保存时只验证系统是否实现了该市场；账户当前是否就绪由运行时健康投影处理。Long/Short
    // 是用户选择的执行方向，不能再用产品类别为用户建立第二套组合准入规则。
    if arb_domain::arbitern_market_capabilities(leg.venue, leg.market_type).is_none() {
        return Err(CardSettingsError::invalid(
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

fn validate_hedging_display_name(display_name: &str) -> Result<(), CardSettingsError> {
    if display_name.trim() != display_name
        || display_name.is_empty()
        || display_name.chars().count() > 128
        || display_name.chars().any(char::is_control)
    {
        return Err(CardSettingsError::invalid(
            "hedging_name_invalid",
            "策略名字必须是 1-128 个字符，且首尾不能包含空格。",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    impl CardSettingsError {
        fn code(&self) -> &'static str {
            match self {
                Self::Invalid { code, .. } => code,
                error => panic!("expected a validation error, got {error:?}"),
            }
        }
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
                .code(),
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
            .code(),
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
        assert!(validate_hedging_combination(&long, &short).is_ok());
        assert!(validate_hedging_combination(&long, &long).is_err());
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
            .code(),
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
            .code(),
            "spot_ratio_position_value_ratio_invalid"
        );
        assert_eq!(
            validate_ratio_strategy(config, &contract, &spot)
                .unwrap_err()
                .code(),
            "futures_ratio_market_invalid"
        );
    }

    #[test]
    fn hedging_search_keyword_uses_display_name_instead_of_stable_id() {
        let hedging = Hedging {
            id: "7c8209cf-6d8f-4dd6-ab27-122f5c8301ba".into(),
            long: HedgingLeg {
                venue: arb_domain::Venue::Binance,
                market_type: MarketType::UsdmFutures,
                instrument: "BTCUSDT".into(),
                account_id: "main".into(),
            },
            short: HedgingLeg {
                venue: arb_domain::Venue::Okx,
                market_type: MarketType::Swap,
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
    fn configured_leverage_rejects_fractional_input_without_rounding_legacy_values() {
        let leg = HedgingLeg {
            venue: arb_domain::Venue::Bybit,
            market_type: MarketType::Futures,
            instrument: "BTCUSDT".into(),
            account_id: "test-account".into(),
        };
        let fractional = Decimal::new(125, 2);
        assert_eq!(
            configured_leverage(&leg, Some(fractional), None)
                .unwrap_err()
                .code(),
            "leverage_invalid"
        );
        // Omitted fields preserve legacy values; changing the policy must not round live settings.
        assert_eq!(
            configured_leverage(&leg, None, Some(fractional)).unwrap(),
            Some(fractional)
        );
    }
}
