//! 控制台與 Core 共用卡片命令。序列化設定落庫和運行時同步，並登記單次再平衡。
//! 不釋放交易組合鎖、不提交訂單，也不處理 HTTP 授權與請求頭。

pub mod settings;

use super::{HedgingRuntime, validate_runtime_strategy};
use crate::{AccessTokenService, AccessTokenServiceError, unix_timestamp_ns};
use anyhow::{Result, anyhow};
use arb_domain::{AccessTokenScope, CardGlobalSettings};
use arb_domain::{CardRebalanceMode, FuturesRatioConfig, HedgingStatus};
use arb_ports::trading_reset::TradingResetControl;
use arb_ports::{
    ControlStateError,
    card_commands::{CardCommand, CardCommandReceipt, CardCommandRequest},
};
use rust_decimal::Decimal;
use settings::CardSettingsError;

#[derive(Debug, thiserror::Error)]
pub enum CardCommandError {
    #[error(transparent)]
    Storage(#[from] ControlStateError),
    #[error("card does not exist")]
    Missing,
    #[error("card is explicitly closing")]
    Closing,
    #[error("a rebalance is already queued")]
    RebalanceQueued,
    #[error(transparent)]
    Unavailable(anyhow::Error),
}

/// A decoded If-Match value, scoped to the command's card by the transport.
#[derive(Clone, Copy)]
pub enum CardPrecondition {
    Revision(i64),
    Any,
    Mismatch,
}

#[derive(Debug, thiserror::Error)]
pub enum CardAdmissionError {
    #[error(transparent)]
    Lookup(ControlStateError),
    #[error(transparent)]
    Token(#[from] AccessTokenServiceError),
    #[error("the token is no longer active for card commands")]
    InactiveToken,
    #[error(transparent)]
    Clock(anyhow::Error),
    #[error("account reset is in progress")]
    ResetInProgress,
    #[error("the command key identifies another request")]
    KeyReused,
    #[error(transparent)]
    Command(#[from] CardCommandError),
}

pub struct CardSnapshot {
    pub revision: i64,
    pub status: HedgingStatus,
    pub quantity: Decimal,
    pub closing: bool,
    pub stopped: bool,
}

pub struct GlobalCardSettingsSnapshot {
    pub settings: Option<CardGlobalSettings>,
    pub held_cost: Decimal,
}

impl HedgingRuntime {
    /// Reads persisted settings and their live projection within the settings boundary.
    ///
    /// # Errors
    /// Returns storage errors or a missing-card error.
    pub async fn card_snapshot(&self, id: &str) -> Result<Option<CardSnapshot>, ControlStateError> {
        let _settings = self.lock_card_settings().await;
        let Some((stored, revision)) = self.state.load_card_version(id).await? else {
            return Ok(None);
        };
        let current = self.current_record(id).await;
        let saved = &stored.state.hedging;
        let live = current
            .as_ref()
            .map_or(saved, |record| &record.state.hedging);
        let closing = saved.is_manual_close() || live.is_manual_close();
        Ok(Some(CardSnapshot {
            revision,
            status: if closing {
                HedgingStatus::ReduceOnly
            } else {
                live.status
            },
            quantity: if closing {
                Decimal::ZERO
            } else {
                live.quantity
            },
            closing,
            stopped: self.card_stopped(id).await,
        }))
    }

    /// Serializes admission with account reset, then applies or replays the durable command.
    ///
    /// # Errors
    /// Returns authorization, reset, receipt lookup or command admission errors.
    pub async fn admit_card_command(
        &self,
        reset: &dyn TradingResetControl,
        tokens: &AccessTokenService,
        mut request: CardCommandRequest,
        precondition: CardPrecondition,
    ) -> Result<CardCommandReceipt, CardAdmissionError> {
        let _guard = reset.lock_mutations().await;
        if !tokens
            .has_active_scope(&request.token_id, AccessTokenScope::CommandCards)
            .await?
        {
            return Err(CardAdmissionError::InactiveToken);
        }
        request.now_ms = unix_timestamp_ns().map_err(CardAdmissionError::Clock)? / 1_000_000;
        if reset.blocks_card_write().await {
            return Err(CardAdmissionError::ResetInProgress);
        }

        if let Some(receipt) = self
            .state
            .card_command_receipt(&request.token_id, &request.key, request.now_ms)
            .await
            .map_err(CardAdmissionError::Lookup)?
        {
            if receipt.fingerprint != request.fingerprint {
                return Err(CardAdmissionError::KeyReused);
            }
            if !request.action.is_rebalance() {
                self.recover_card_settings(&request.card_id, receipt.revision)
                    .await;
            }
            return Ok(receipt);
        }

        let (_, revision) = self
            .state
            .load_card_version(&request.card_id)
            .await
            .map_err(CardAdmissionError::Lookup)?
            .ok_or_else(|| {
                CardCommandError::Storage(ControlStateError::NotFound(format!(
                    "hedging {}",
                    request.card_id
                )))
            })?;
        let wildcard_close = matches!(request.action, CardCommand::Close {})
            && matches!(precondition, CardPrecondition::Any);
        if !wildcard_close
            && !matches!(precondition, CardPrecondition::Revision(expected) if expected == revision)
        {
            return Err(CardCommandError::Storage(ControlStateError::StaleCardSettings).into());
        }
        request.expected_revision = revision;
        Ok(self.execute_card_command(request, wildcard_close).await?)
    }

    /// Reads the configured global settings and the current held cost.
    pub async fn global_card_settings(&self) -> GlobalCardSettingsSnapshot {
        GlobalCardSettingsSnapshot {
            settings: self.runtime_hedgings.global_settings().await,
            held_cost: self
                .runtime_hedgings
                .held_cost(unix_timestamp_ns().unwrap_or_default())
                .await,
        }
    }

    /// Persists global card settings before applying them to the live card store.
    ///
    /// # Errors
    /// Returns invalid settings or storage errors.
    pub async fn save_global_card_settings(
        &self,
        settings: CardGlobalSettings,
    ) -> Result<GlobalCardSettingsSnapshot, CardSettingsError> {
        if !settings.is_valid() {
            return Err(CardSettingsError::InvalidGlobalSettings);
        }
        self.state.save_card_settings(settings).await?;
        self.runtime_hedgings
            .set_global_settings(Some(settings))
            .await;
        Ok(self.global_card_settings().await)
    }

    /// Shares the settings boundary with the background card persistence worker.
    async fn lock_card_settings(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.runtime_hedgings.card_persistence.lock().await
    }

    /// Persists the explicit zero target before handing closing to the independent repairer.
    ///
    /// # Errors
    /// Returns a storage or runtime synchronization error.
    pub async fn close_card(&self, id: &str) -> Result<(), CardCommandError> {
        let _settings = self.lock_card_settings().await;
        self.state.close_hedging(id).await?;
        self.sync_card_settings(id)
            .await
            .map_err(CardCommandError::Unavailable)
    }

    /// Synchronizes the runtime with committed card settings.
    ///
    /// # Errors
    /// Returns the runtime synchronization error.
    async fn sync_card_settings(&self, id: &str) -> Result<()> {
        self.sync(id, "control-update").await
    }

    /// Reconciles a durable settings command after an interrupted runtime installation.
    async fn recover_card_settings(&self, id: &str, revision: i64) {
        let _settings = self.lock_card_settings().await;
        if self.runtime_hedgings.current(id).await.is_none()
            && matches!(self.state.load_card_version(id).await, Ok(Some((_, version))) if version == revision)
        {
            self.sync_accepted_settings(id).await;
        }
    }

    async fn sync_accepted_settings(&self, id: &str) {
        if let Err(error) = self.sync_card_settings(id).await {
            tracing::error!(hedging = id, %error, "已受理的卡片設定尚未同步到運行時");
        }
    }

    /// Returns the command-facing runtime stop flag.
    async fn card_stopped(&self, id: &str) -> bool {
        self.runtime_hedgings.card(id).await.lock().await.stopped
    }

    /// Validates the current card, commits acceptance, and hands work to the existing runtime.
    ///
    /// # Errors
    /// Returns storage, version, closing, or rebalance admission failures.
    pub async fn execute_card_command(
        &self,
        mut request: CardCommandRequest,
        wildcard_close: bool,
    ) -> Result<CardCommandReceipt, CardCommandError> {
        let _settings = self.lock_card_settings().await;
        let id = request.card_id.clone();
        let action = request.action;
        let (mut stored, revision) = self
            .state
            .load_card_version(&id)
            .await?
            .ok_or_else(|| ControlStateError::NotFound(format!("hedging {id}")))?;
        if wildcard_close && matches!(action, CardCommand::Close {}) {
            request.expected_revision = revision;
        }
        if revision != request.expected_revision {
            return Err(ControlStateError::StaleCardSettings.into());
        }
        let closing_live = self
            .runtime_hedgings
            .current(&id)
            .await
            .is_some_and(|record| record.state.hedging.is_manual_close());
        let closing_stored = stored.state.hedging.is_manual_close();
        if !matches!(action, CardCommand::Close {}) && (closing_stored || closing_live) {
            return Err(CardCommandError::Closing);
        }
        match action {
            CardCommand::Enable {} => {
                stored.state.hedging.status = HedgingStatus::Running;
                validate_runtime_strategy(&stored).map_err(CardCommandError::Unavailable)?;
            }
            CardCommand::Rebalance { .. } => self.check_rebalance(&id).await?,
            CardCommand::Disable {} | CardCommand::Close {} => {}
        }

        let receipt = self.state.accept_card_command(request).await?;
        if let CardCommand::Rebalance { mode } = action {
            // A failed receipt write must leave no request for Tick to consume.
            self.queue_rebalance(&id, mode).await;
        } else if !(closing_stored && closing_live) {
            self.sync_accepted_settings(&id).await;
        }
        Ok(receipt)
    }

    /// Validates and queues one explicit rebalance for the next eligible market Tick.
    ///
    /// # Errors
    /// Returns an error if a rebalance cannot be queued for the current card.
    pub async fn request_rebalance(
        &self,
        id: &str,
        mode: CardRebalanceMode,
    ) -> Result<(), CardCommandError> {
        if self.current_record(id).await.is_none() && self.state.load_hedging(id).await?.is_none() {
            return Err(CardCommandError::Missing);
        }
        let _settings = self.lock_card_settings().await;
        self.check_rebalance(id).await?;
        self.queue_rebalance(id, mode).await;
        Ok(())
    }

    async fn check_rebalance(&self, id: &str) -> Result<(), CardCommandError> {
        let record = self
            .current_record(id)
            .await
            .ok_or_else(|| CardCommandError::Unavailable(anyhow!("card worker is unavailable")))?;
        let card = self.runtime_hedgings.card(id).await;
        if record.state.hedging.is_manual_close() {
            return Err(CardCommandError::Closing);
        }
        if record.state.hedging.status == HedgingStatus::ReduceOnly {
            return Err(CardCommandError::Unavailable(anyhow!(
                "card worker is unavailable"
            )));
        }
        if card.lock().await.rebalance.is_some() {
            return Err(CardCommandError::RebalanceQueued);
        }
        self.check_rebalance_difference(id, &record)
            .await
            .map_err(CardCommandError::Unavailable)
    }

    async fn check_rebalance_difference(
        &self,
        id: &str,
        record: &arb_domain::HedgingRecord,
    ) -> Result<()> {
        let h = &record.state.hedging;
        let a = self
            .accounts
            .strategy_positions
            .position(id, &h.long, arb_domain::EpisodeLeg::Long)
            .await;
        let b = self
            .accounts
            .strategy_positions
            .position(id, &h.short, arb_domain::EpisodeLeg::Short)
            .await;
        let difference = if arb_domain::is_ratio_strategy(&h.strategy) {
            let ratio = FuturesRatioConfig::from_params(&h.params)
                .ok_or_else(|| anyhow!("invalid ratio"))?
                .position_value_ratio;
            a.quantity * a.entry_price.unwrap_or_default()
                - ratio * b.quantity * b.entry_price.unwrap_or_default()
        } else {
            (a.quantity - b.quantity / h.scale)
                * a.entry_price.or(b.entry_price).unwrap_or_default()
        };
        if difference.abs() < Decimal::new(99, 1) {
            return Err(anyhow!("再平衡差额不足 9.9"));
        }
        Ok(())
    }

    async fn queue_rebalance(&self, id: &str, mode: CardRebalanceMode) {
        self.runtime_hedgings.card(id).await.lock().await.rebalance = Some(mode);
    }
}
