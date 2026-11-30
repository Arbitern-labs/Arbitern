//! Astro 整点估算资金费后台任务及应用生命周期。
//!
//! 启动恢复不足 60 秒的快照，随后按进程本地整点 +11ms 冻结卡片仓位，等待 45111ms 后
//! 通过公共行情 Port 查询并按小时共享成功结果，写入独立的卡片利润投影。全局取消中断等待和
//! 网络请求，Application join 后才允许清库；这里不下单，也不生成真实资金费账单。

use crate::{
    market_pipeline_runtime::MarketPipelineManager,
    runtime_support::{unix_timestamp_ns, wait_or_cancel},
};
use anyhow::{Context, Result};
use arb_domain::{
    AstroFundingCard, AstroFundingSnapshot, FundingRateQuote, MarketChannel, Subscription, Venue,
};
use arb_engine_core::{
    MarketStore, StrategyPositions, astro_funding_profit, astro_funding_snapshot,
};
use arb_ports::ControlStatePort;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub(crate) struct AstroFundingRuntime {
    task: JoinHandle<()>,
}

struct Estimator {
    state: Arc<dyn ControlStatePort>,
    positions: Arc<StrategyPositions>,
    markets: Arc<MarketStore>,
    pipelines: Arc<MarketPipelineManager>,
    shutdown: CancellationToken,
}

impl AstroFundingRuntime {
    pub(crate) fn start(
        state: Arc<dyn ControlStatePort>,
        positions: Arc<StrategyPositions>,
        markets: Arc<MarketStore>,
        pipelines: Arc<MarketPipelineManager>,
        shutdown: CancellationToken,
    ) -> Self {
        // All stores and control restoration are ready before this owner is spawned. The task
        // owns every request and write; cancellation drops network futures and join drains writes.
        let estimator = Estimator {
            state,
            positions,
            markets,
            pipelines,
            shutdown,
        };
        Self {
            task: tokio::spawn(async move {
                if let Err(error) = estimator.restore().await {
                    tracing::warn!(%error, "Astro funding cache recovery failed");
                }
                while !estimator.shutdown.is_cancelled() {
                    if let Err(error) = estimator.next_hour().await {
                        tracing::warn!(%error, "Astro hourly funding estimate failed");
                        if !wait_or_cancel(&estimator.shutdown, Duration::from_secs(60)).await {
                            break;
                        }
                    }
                }
            }),
        }
    }

    pub(crate) async fn join(self) {
        let _ = self.task.await;
    }
}

impl Estimator {
    async fn restore(&self) -> Result<()> {
        if let Some(snapshot) = self.state.load_astro_funding_snapshot().await? {
            if snapshot_is_recent(snapshot.timestamp_ns, unix_timestamp_ns()?) {
                self.settle(snapshot).await?;
            } else {
                self.state.save_astro_funding_snapshot(None).await?;
            }
        }
        Ok(())
    }

    async fn next_hour(&self) -> Result<()> {
        // Linux/macOS date reads the process TZ (or /etc/localtime) without unsafe localtime FFI
        // or a new timezone dependency. This only runs once per hour, outside every trading path.
        let offset = tokio::task::spawn_blocking(|| -> Result<i64> {
            let output = std::process::Command::new("date").arg("+%z").output()?;
            anyhow::ensure!(output.status.success(), "local timezone lookup failed");
            parse_offset(std::str::from_utf8(&output.stdout)?.trim())
        })
        .await??;
        let now = unix_timestamp_ns()?;
        let target = next_local_hour(now, offset);
        let delay = u64::try_from(target - now).context("invalid next-hour delay")?;
        if !wait_or_cancel(&self.shutdown, Duration::from_nanos(delay)).await {
            return Ok(());
        }
        let records = self.state.list_hedgings().await?;
        let snapshot =
            astro_funding_snapshot(&records, &self.positions, &self.markets, target).await;
        self.state
            .save_astro_funding_snapshot(Some(snapshot.clone()))
            .await?;
        if wait_or_cancel(&self.shutdown, Duration::from_millis(45_111)).await {
            self.settle(snapshot).await?;
        }
        Ok(())
    }

    async fn settle(&self, mut snapshot: AstroFundingSnapshot) -> Result<()> {
        // This map belongs to exactly one snapshot hour; old in-flight requests cannot pollute
        // the next hour, and cards/accounts sharing the same native product share one quote.
        let mut cache = HashMap::new();
        while let Some(card) = snapshot.cards.last().cloned() {
            if self.shutdown.is_cancelled() {
                return Ok(());
            }
            let quotes = self
                .card_quotes(&card, snapshot.timestamp_ns, &mut cache)
                .await;
            if self.shutdown.is_cancelled() {
                return Ok(());
            }
            if let Some(profit) = astro_funding_profit(&card, snapshot.timestamp_ns, &quotes) {
                self.state.insert_astro_profit(profit).await?;
            }
            snapshot.cards.pop();
            self.state
                .save_astro_funding_snapshot(Some(snapshot.clone()))
                .await?;
        }
        self.state.save_astro_funding_snapshot(None).await?;
        Ok(())
    }

    async fn card_quotes(
        &self,
        card: &AstroFundingCard,
        target_ns: i64,
        cache: &mut HashMap<Subscription, FundingRateQuote>,
    ) -> Vec<Option<FundingRateQuote>> {
        let mut quotes = Vec::new();
        for position in &card.legs {
            let leg = &position.leg;
            let subscription = Subscription {
                venue: leg.venue,
                market_type: leg.market_type,
                instrument: leg.instrument.clone(),
                channel: MarketChannel::BestBidAsk,
            };
            let quote = if let Some(quote) = cache.get(&subscription) {
                Some(*quote)
            } else {
                self.quote_with_retries(&subscription, target_ns).await
            };
            if let Some(quote) = quote {
                cache.insert(subscription, quote);
            }
            quotes.push(quote);
        }
        quotes
    }

    async fn quote_with_retries(
        &self,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Option<FundingRateQuote> {
        // Astro does not estimate Kraken funding. Native Kraken actual funding facts remain
        // handled by the existing account/history adapters.
        if subscription.venue == Venue::Kraken {
            return None;
        }
        let delayed = unix_timestamp_ns().ok()?.saturating_sub(target_ns) < 50_000_000_000;
        for delay in retry_delays(subscription.venue, delayed) {
            if !wait_or_cancel(&self.shutdown, Duration::from_millis(delay)).await {
                return None;
            }
            match self
                .pipelines
                .fetch_funding_quote(subscription, target_ns)
                .await
            {
                Ok(Some(quote)) if quote.is_valid_for(target_ns) => return Some(quote),
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!(venue = subscription.venue.as_str(), %error, "funding estimate quote unavailable");
                }
            }
        }
        None
    }
}

fn snapshot_is_recent(at: i64, now: i64) -> bool {
    at > 0 && now.saturating_sub(at) < 60_000_000_000
}

fn next_local_hour(now: i64, offset_seconds: i64) -> i64 {
    let hour = 3_600_000_000_000_i64;
    let offset = offset_seconds * 1_000_000_000;
    (now + offset).div_euclid(hour).saturating_add(1) * hour - offset + 11_000_000
}

fn parse_offset(value: &str) -> Result<i64> {
    anyhow::ensure!(
        value.len() == 5
            && matches!(value.as_bytes()[0], b'+' | b'-')
            && value.as_bytes()[1..].iter().all(u8::is_ascii_digit),
        "invalid local timezone offset"
    );
    let hours: i64 = value[1..3].parse()?;
    let minutes: i64 = value[3..5].parse()?;
    anyhow::ensure!(hours <= 23 && minutes < 60, "invalid local timezone offset");
    Ok((hours * 60 + minutes) * 60 * if value.starts_with('-') { -1 } else { 1 })
}

fn retry_delays(venue: Venue, delayed: bool) -> Vec<u64> {
    if !delayed {
        return vec![0, 0];
    }
    let mut delays = vec![0, 4_444, 5_555];
    if matches!(
        venue,
        Venue::Bitget | Venue::Aster | Venue::Gate | Venue::GateCrossEx
    ) {
        delays.push(3_333);
    }
    delays
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hourly_timing_recovery_and_retry_contract() {
        assert_eq!(
            next_local_hour(0, parse_offset("+0800").unwrap()),
            3_600_011_000_000
        );
        assert_eq!(
            next_local_hour(0, parse_offset("+0545").unwrap()),
            900_011_000_000
        );
        assert_eq!(parse_offset("-0330").unwrap(), -12_600);
        assert!(parse_offset("broken").is_err());
        assert!(snapshot_is_recent(1, 60_000_000_000));
        assert!(!snapshot_is_recent(1, 60_000_000_001));
        assert_eq!(
            retry_delays(Venue::Gate, true),
            vec![0, 4_444, 5_555, 3_333]
        );
        assert_eq!(retry_delays(Venue::Binance, true), vec![0, 4_444, 5_555]);
        assert_eq!(retry_delays(Venue::Gate, false), vec![0, 0]);
    }
}
