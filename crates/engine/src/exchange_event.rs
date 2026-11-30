//! 统一交易所成交与运行告警的进程内发布、订阅和重复告警冷却 Hub。
//!
//! 输入是已归一化的 `ExchangeFillEvent` 或分阶段告警，输出独立消费者可接收的事件流；Adapter 私有
//! 会话、持久账本、Episode 归属、外部通知投递和跨进程可靠队列不属于本模块。

use arb_domain::{ExchangeAlert, ExchangeAlertStage, ExchangeFillEvent, HedgingLeg, TradeFill};
use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex, mpsc};

/// `arbitern` 0.0.80 suppresses repeated alerts for the same leg and stage for five seconds.
pub const EXCHANGE_ALERT_COOLDOWN_MS: i64 = 5_000;

/// Process-local live exchange streams. These are deliberately not durable history: `arbitern` exposes
/// them as unbounded `PubSub` streams while fills remain durable through the ledger separately.
#[derive(Default)]
pub struct ExchangeEventHub {
    fills: Mutex<Vec<mpsc::UnboundedSender<ExchangeFillEvent>>>,
    alerts: Mutex<Vec<mpsc::UnboundedSender<ExchangeAlert>>>,
    alert_cooldowns: Mutex<HashMap<(HedgingLeg, ExchangeAlertStage), i64>>,
}

impl ExchangeEventHub {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn subscribe_fills(&self) -> mpsc::UnboundedReceiver<ExchangeFillEvent> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.fills.lock().await.push(sender);
        receiver
    }

    pub async fn subscribe_alerts(&self) -> mpsc::UnboundedReceiver<ExchangeAlert> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.alerts.lock().await.push(sender);
        receiver
    }

    pub async fn publish_fill(&self, fill: TradeFill) {
        let leg = HedgingLeg {
            venue: fill.account.venue,
            market_type: fill.market_type,
            instrument: fill.instrument.clone(),
            account_id: fill.account.account_id.clone(),
        };
        let event = ExchangeFillEvent { fill, leg };
        self.fills
            .lock()
            .await
            .retain(|subscriber| subscriber.send(event.clone()).is_ok());
    }

    /// Returns true only when this alert passed `arbitern`'s `(leg, stage)` cooldown and was published.
    pub async fn publish_alert(
        &self,
        leg: HedgingLeg,
        stage: ExchangeAlertStage,
        reason: impl Into<String>,
    ) -> bool {
        self.publish_alert_at(leg, stage, reason.into(), unix_timestamp_ms())
            .await
    }

    async fn publish_alert_at(
        &self,
        leg: HedgingLeg,
        stage: ExchangeAlertStage,
        reason: String,
        timestamp_ms: i64,
    ) -> bool {
        let key = (leg.clone(), stage);
        let mut cooldowns = self.alert_cooldowns.lock().await;
        if cooldowns.get(&key).is_some_and(|previous| {
            timestamp_ms.saturating_sub(*previous) < EXCHANGE_ALERT_COOLDOWN_MS
        }) {
            return false;
        }
        cooldowns.insert(key, timestamp_ms);
        drop(cooldowns);

        let event = ExchangeAlert {
            leg,
            stage,
            reason,
            timestamp_ms,
        };
        self.alerts
            .lock()
            .await
            .retain(|subscriber| subscriber.send(event.clone()).is_ok());
        true
    }
}

fn unix_timestamp_ms() -> i64 {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountOrderCause, AccountScope, LiquidityRole, MarketType, Venue};
    use rust_decimal::Decimal;

    fn leg(account: &str) -> HedgingLeg {
        HedgingLeg {
            venue: Venue::Binance,
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            account_id: account.into(),
        }
    }

    fn fill() -> TradeFill {
        TradeFill {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            market_type: MarketType::UsdmFutures,
            instrument: "BTCUSDT".into(),
            fill_id: "fill-1".into(),
            venue_order_id: "order-1".into(),
            client_order_id: None,
            signed_quantity: Decimal::ONE,
            price: Decimal::from(100_u32),
            fee_asset: Some("USDT".into()),
            fee: Some(Decimal::new(1, 2)),
            liquidity: LiquidityRole::Taker,
            cause: AccountOrderCause::Regular,
            timestamp_ns: 1_000_000,
            source: "test".into(),
        }
    }

    #[tokio::test]
    async fn fill_stream_fans_out_and_hydrates_the_leg() {
        let hub = ExchangeEventHub::new();
        let mut first = hub.subscribe_fills().await;
        let mut second = hub.subscribe_fills().await;

        hub.publish_fill(fill()).await;

        for receiver in [&mut first, &mut second] {
            let event = receiver.recv().await.unwrap();
            assert_eq!(event.fill.fill_id, "fill-1");
            assert_eq!(event.leg, leg("main"));
        }
    }

    #[tokio::test]
    async fn alert_cooldown_is_scoped_to_leg_and_stage_and_resets_after_five_seconds() {
        let hub = ExchangeEventHub::new();
        let mut alerts = hub.subscribe_alerts().await;
        let target = leg("main");

        assert!(
            hub.publish_alert_at(
                target.clone(),
                ExchangeAlertStage::Book,
                "first".into(),
                10_000,
            )
            .await
        );
        assert!(
            !hub.publish_alert_at(
                target.clone(),
                ExchangeAlertStage::Book,
                "suppressed".into(),
                14_999,
            )
            .await
        );
        assert!(
            hub.publish_alert_at(
                target.clone(),
                ExchangeAlertStage::Prepare,
                "other stage".into(),
                14_999,
            )
            .await
        );
        assert!(
            hub.publish_alert_at(
                leg("secondary"),
                ExchangeAlertStage::Book,
                "other leg".into(),
                14_999,
            )
            .await
        );
        assert!(
            hub.publish_alert_at(
                target,
                ExchangeAlertStage::Book,
                "after cooldown".into(),
                15_000,
            )
            .await
        );

        let reasons = [
            alerts.recv().await.unwrap().reason,
            alerts.recv().await.unwrap().reason,
            alerts.recv().await.unwrap().reason,
            alerts.recv().await.unwrap().reason,
        ];
        assert_eq!(
            reasons,
            ["first", "other stage", "other leg", "after cooldown"]
        );
        assert!(alerts.try_recv().is_err());
    }
}
