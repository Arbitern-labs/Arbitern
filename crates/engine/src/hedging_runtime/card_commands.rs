//! 控制台與 Core 共用卡片命令。序列化設定落庫和運行時同步，並登記單次再平衡。
//! 不釋放交易組合鎖、不提交訂單，也不處理 HTTP 授權與請求頭。

use super::{HedgingRuntime, validate_runtime_strategy};
use anyhow::{Result, anyhow};
use arb_domain::{CardRebalanceMode, FuturesRatioConfig, HedgingStatus};
use arb_ports::{
    ControlStateError,
    card_commands::{CardCommand, CardCommandReceipt, CardCommandRequest},
};
use rust_decimal::Decimal;

#[derive(Debug, thiserror::Error)]
pub enum CardCommandError {
    #[error(transparent)]
    Storage(#[from] ControlStateError),
    #[error("card is explicitly closing")]
    Closing,
    #[error("a rebalance is already queued")]
    RebalanceQueued,
    #[error(transparent)]
    Unavailable(anyhow::Error),
    #[error("the rebalance was queued but its receipt could not be finalized")]
    OutcomeUnknown,
}

impl HedgingRuntime {
    /// Shares the settings boundary with the background card persistence worker.
    pub async fn lock_card_settings(&self) -> tokio::sync::MutexGuard<'_, ()> {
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
    pub async fn sync_card_settings(&self, id: &str) -> Result<()> {
        self.sync(id, "control-update").await
    }

    /// Reconciles a durable settings command after an interrupted runtime installation.
    pub async fn recover_card_settings(&self, id: &str, revision: i64) {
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
    pub async fn card_stopped(&self, id: &str) -> bool {
        self.runtime_hedgings.card(id).await.lock().await.stopped
    }

    /// Validates the current card, commits acceptance, and hands work to the existing runtime.
    ///
    /// # Errors
    /// Returns storage, version, closing, or rebalance admission failures.
    pub async fn execute_card_command(
        &self,
        request: CardCommandRequest,
    ) -> Result<CardCommandReceipt, CardCommandError> {
        let _settings = self.lock_card_settings().await;
        let id = request.card_id.clone();
        let action = request.action;
        let (mut stored, revision) = self
            .state
            .load_card_version(&id)
            .await?
            .ok_or_else(|| ControlStateError::NotFound(format!("hedging {id}")))?;
        if revision != request.expected_revision {
            return Err(ControlStateError::StaleCardSettings.into());
        }
        if !matches!(action, CardCommand::Close {})
            && (stored.state.hedging.is_manual_close()
                || self
                    .runtime_hedgings
                    .current(&id)
                    .await
                    .is_some_and(|record| record.state.hedging.is_manual_close()))
        {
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

        let mut receipt = self.state.accept_card_command(request).await?;
        if let CardCommand::Rebalance { mode } = action {
            self.queue_rebalance(&id, mode).await;
            if let Err(error) = self.state.finish_card_command(&receipt.command_id).await {
                tracing::error!(command_id = receipt.command_id, %error, "已派送的再平衡回執更新失敗");
                return Err(CardCommandError::OutcomeUnknown);
            }
            receipt.pending = false;
        } else {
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
