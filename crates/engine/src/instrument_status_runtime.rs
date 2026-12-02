//! 订阅品种的交易状态巡检、日志与通知。
//!
//! 后台任务每分钟读取 `MarketStore` 中当前订阅品种的规范化交易状态（由各 Adapter 从交易所原始
//! 状态映射），只在品种新进入“已停止交易”或恢复交易时发布事件、记一条日志，并经通知服务发送一条消息；
//! 以后接入的消息渠道直接复用这条路径。全局取消后退出，由 Application join。
//! 本模块不下单、不改策略状态，也不进入行情或 Tick 热路径：信号下单拦截由 Hedging Tick 前置检查
//! 负责，卡片提示由控制 API 直接读取 `MarketStore` 生成。

use crate::core_events::{EventSubject, Judgement};
use crate::{MarketStore, NotificationService, RuntimeHedgingStore};
use arb_domain::{HedgingLeg, InstrumentMetadata, InstrumentTradingStatus, ReferenceData};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

// 保留原有日志过滤目标和未指定 event 的默认标识。
const LOG_TARGET: &str = "arb_engine::instrument_status_runtime";

const SCAN_INTERVAL: Duration = Duration::from_secs(60);

/// 品种状态巡检的任务句柄。
pub struct InstrumentStatusRuntime {
    task: JoinHandle<()>,
}

impl InstrumentStatusRuntime {
    #[must_use]
    pub fn start(
        markets: Arc<MarketStore>,
        hedgings: Arc<RuntimeHedgingStore>,
        notifications: Arc<NotificationService>,
        events: crate::core_events::EventPublisher,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            task: tokio::spawn(async move {
                // pair -> 原始状态；进程启动后的第一次扫描也会对已停止交易的品种提醒一次。
                let mut halted = HashMap::<String, String>::new();
                loop {
                    let current = halted_instruments(&markets).await;
                    let records = hedgings.snapshot().await;
                    for (pair, metadata) in &current {
                        if !halted.contains_key(pair) {
                            let strategies = strategy_names(&records, metadata);
                            report(
                                &notifications,
                                &events,
                                halted_message(metadata, &strategies),
                            )
                            .await;
                        }
                    }
                    for pair in halted.keys() {
                        if let Some(metadata) = markets.instrument(pair).await
                            && !current.contains_key(pair)
                        {
                            report(&notifications, &events, resumed_message(&metadata)).await;
                        }
                    }
                    halted = current
                        .into_iter()
                        .map(|(pair, metadata)| (pair, metadata.status.clone()))
                        .collect();
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        () = tokio::time::sleep(SCAN_INTERVAL) => {}
                    }
                }
            }),
        }
    }

    pub async fn join(self) {
        let _ = self.task.await;
    }
}

async fn halted_instruments(markets: &MarketStore) -> HashMap<String, Arc<InstrumentMetadata>> {
    let mut halted = HashMap::new();
    for event in markets.snapshot().await.into_values() {
        if let ReferenceData::Instrument(metadata) = event.as_ref()
            && metadata.trading_status == InstrumentTradingStatus::Halted
        {
            halted.insert(metadata.pair.clone(), Arc::new(metadata.as_ref().clone()));
        }
    }
    halted
}

fn leg_matches(leg: &HedgingLeg, metadata: &InstrumentMetadata) -> bool {
    leg.venue == metadata.venue
        && leg.market_type == metadata.market_type
        && leg.instrument == metadata.instrument
}

fn strategy_names(
    records: &[arb_domain::HedgingRecord],
    metadata: &InstrumentMetadata,
) -> Vec<String> {
    records
        .iter()
        .filter(|record| {
            leg_matches(&record.state.hedging.long, metadata)
                || leg_matches(&record.state.hedging.short, metadata)
        })
        .map(|record| record.state.display_name.clone())
        .collect()
}

fn instrument_label(metadata: &InstrumentMetadata) -> String {
    format!(
        "{} {} {}",
        metadata.venue.label(),
        metadata.market_type.label(metadata.venue),
        metadata.instrument
    )
}

struct StatusReport {
    halted: bool,
    metadata: InstrumentMetadata,
    lines: Vec<String>,
}

fn halted_message(metadata: &InstrumentMetadata, strategies: &[String]) -> StatusReport {
    let mut lines = vec![format!(
        "合约已停止交易：{}（交易所状态 {}）",
        instrument_label(metadata),
        metadata.status
    )];
    lines.push(if strategies.is_empty() {
        "该品种在自选中，已停止更新行情；请从自选移除。".to_owned()
    } else {
        format!(
            "相关策略：{}。已不再按信号下单，请清仓或从自选移除。",
            strategies.join("、")
        )
    });
    StatusReport {
        halted: true,
        metadata: metadata.clone(),
        lines,
    }
}

fn resumed_message(metadata: &InstrumentMetadata) -> StatusReport {
    StatusReport {
        halted: false,
        metadata: metadata.clone(),
        lines: vec![format!(
            "合约恢复交易：{}（交易所状态 {}）",
            instrument_label(metadata),
            metadata.status
        )],
    }
}

async fn report(
    notifications: &NotificationService,
    events: &crate::core_events::EventPublisher,
    report: StatusReport,
) {
    let StatusReport {
        halted,
        metadata,
        lines,
    } = report;
    let trading_status = metadata.trading_status;
    events.publish_with_notification(
        EventSubject::Instrument {
            symbol: arb_domain::market_pair(
                metadata.venue,
                metadata.market_type,
                &metadata.instrument,
            ),
        },
        if halted {
            Judgement::Halted { trading_status }
        } else {
            Judgement::Resumed { trading_status }
        },
        Some(vec![lines[0].clone()]),
    );
    if halted {
        tracing::warn!(target: LOG_TARGET,
            event = "instrument.halted",
            venue = metadata.venue.as_str(),
            market_type = metadata.market_type.as_str(),
            instrument = %metadata.instrument,
            status = %metadata.status,
            "{}",
            lines.join(" ")
        );
    } else {
        tracing::info!(target: LOG_TARGET,
            event = "instrument.resumed",
            venue = metadata.venue.as_str(),
            market_type = metadata.market_type.as_str(),
            instrument = %metadata.instrument,
            status = %metadata.status,
            "{}",
            lines.join(" ")
        );
    }
    // 未配置渠道时只记日志；投递失败不影响巡检，下一次状态变化仍会再次发送。
    if let Err(error) = notifications.send(lines).await {
        tracing::warn!(target: LOG_TARGET, %error, "合约交易状态通知发送失败");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{InstrumentKind, MarketType, RiskLimitSource, Venue};

    fn metadata(status: &str, trading_status: InstrumentTradingStatus) -> InstrumentMetadata {
        InstrumentMetadata {
            pair: "binance:usdm_futures:1000000BOBUSDT".into(),
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "1000000BOBUSDT".into(),
            base_asset: "1000000BOB".into(),
            quote_asset: "USDT".into(),
            settle_asset: Some("USDT".into()),
            instrument_kind: InstrumentKind::Perpetual,
            contract_multiplier: None,
            contract_multiplier_asset: None,
            price_tick: None,
            quantity_step: None,
            min_quantity: None,
            max_market_quantity: None,
            min_notional: None,
            status: status.into(),
            trading_status,
            risk_limit_source: RiskLimitSource::ExchangeFiltersFallback,
            maintenance_margin_tiers: None,
            time: 0,
            timeliness: 0,
            source: "test".into(),
        }
    }

    #[test]
    fn halted_message_names_instrument_status_and_strategies() {
        let report = halted_message(
            &metadata("SETTLING", InstrumentTradingStatus::Halted),
            &["BOB - ETH".to_owned()],
        );
        assert!(report.halted);
        assert_eq!(
            report.lines[0],
            "合约已停止交易：Binance U 本位合约 1000000BOBUSDT（交易所状态 SETTLING）"
        );
        assert!(report.lines[1].contains("BOB - ETH"));
        let watch_only =
            halted_message(&metadata("SETTLING", InstrumentTradingStatus::Halted), &[]);
        assert!(watch_only.lines[1].contains("自选"));
    }

    #[tokio::test]
    async fn only_halted_instruments_are_collected() {
        let markets = MarketStore::new();
        markets
            .reset(
                [
                    "binance:usdm_futures:1000000BOBUSDT".to_owned(),
                    "binance:usdm_futures:BTCUSDT".to_owned(),
                ]
                .into(),
            )
            .await;
        markets
            .apply(ReferenceData::Instrument(Box::new(metadata(
                "SETTLING",
                InstrumentTradingStatus::Halted,
            ))))
            .await;
        let mut trading = metadata("TRADING", InstrumentTradingStatus::Trading);
        trading.pair = "binance:usdm_futures:BTCUSDT".into();
        trading.instrument = "BTCUSDT".into();
        markets
            .apply(ReferenceData::Instrument(Box::new(trading)))
            .await;
        let halted = halted_instruments(&markets).await;
        assert_eq!(halted.len(), 1);
        assert!(halted.contains_key("binance:usdm_futures:1000000BOBUSDT"));
    }
}
