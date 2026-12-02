//! 通知渠道查询、连通测试和带冷却的并发投递应用服务。
//!
//! 本模块通过状态 Port 读取渠道配置，将已格式化消息交给投递 Port，返回公开渠道视图、测试结果或投递计数；
//! Threshold 求值、消息业务文案、具体 HTTP 协议、数据库实现和后台调度不属于本模块。

use arb_domain::{NotificationConfig, NotificationView};
use arb_ports::{
    NotificationDeliveryError, NotificationDeliveryPort, NotificationStatePort, OperatorStateError,
};
use futures_util::future::join_all;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct NotificationSendReport {
    pub delivered: usize,
    pub failed: usize,
    pub cooled_down: usize,
    pub disabled: usize,
}

#[derive(Clone)]
pub struct NotificationService {
    state: Arc<dyn NotificationStatePort>,
    delivery: Arc<dyn NotificationDeliveryPort>,
    cooldowns: Arc<Mutex<HashMap<String, u64>>>,
}

impl NotificationService {
    #[must_use]
    pub fn new(
        state: Arc<dyn NotificationStatePort>,
        delivery: Arc<dyn NotificationDeliveryPort>,
    ) -> Self {
        Self {
            state,
            delivery,
            cooldowns: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Sends one message to every enabled channel while applying `arbitern`'s per-channel,
    /// per-complete-message cooldown. Individual delivery failures are counted and logged, never
    /// returned as strategy failures.
    ///
    /// # Errors
    ///
    /// Returns an error only when the configured notification resources cannot be loaded.
    pub async fn send(
        &self,
        message: Vec<String>,
    ) -> Result<NotificationSendReport, NotificationServiceError> {
        self.send_at(message, now_ms()?).await
    }

    /// Sends at a supplied wall-clock time for deterministic cooldown evaluation.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty message or unavailable notification state.
    pub async fn send_at(
        &self,
        message: Vec<String>,
        current_time_ms: u64,
    ) -> Result<NotificationSendReport, NotificationServiceError> {
        if message.is_empty() || message.iter().any(String::is_empty) {
            return Err(NotificationServiceError::InvalidRequest(
                "notification message lines must not be empty".into(),
            ));
        }
        let notifications = self.state.list_notifications().await?;
        let disabled = notifications.iter().filter(|item| item.disabled).count();
        let complete_message = message.join("\n");
        let mut eligible = Vec::new();
        let cooled_down;
        {
            let mut cooldowns = self.cooldowns.lock().await;
            cooldowns.retain(|_, expires_at| *expires_at > current_time_ms);
            let mut skipped = 0;
            for notification in notifications {
                if notification.disabled {
                    continue;
                }
                let key = format!("{}::{complete_message}", notification.id);
                if cooldowns
                    .get(&key)
                    .is_some_and(|expires_at| *expires_at > current_time_ms)
                {
                    skipped += 1;
                    continue;
                }
                cooldowns.insert(
                    key,
                    current_time_ms.saturating_add(notification.cooldown_ms),
                );
                eligible.push(notification);
            }
            cooled_down = skipped;
        }

        let results = join_all(eligible.iter().map(|notification| {
            let delivery = Arc::clone(&self.delivery);
            let message = &message;
            async move {
                let result = delivery.deliver(&notification.config, message).await;
                (notification.public_view(), result)
            }
        }))
        .await;
        let mut delivered = 0;
        let mut failed = 0;
        for (notification, result) in results {
            match result {
                Ok(()) => delivered += 1,
                Err(error) => {
                    failed += 1;
                    tracing::warn!(
                        notification_id = %notification.id,
                        notification_alias = %notification.alias,
                        error = %error,
                        "notification delivery failed"
                    );
                }
            }
        }
        Ok(NotificationSendReport {
            delivered,
            failed,
            cooled_down,
            disabled,
        })
    }

    /// Sends `arbitern`'s fixed two-line connectivity message without saving the configuration.
    ///
    /// # Errors
    ///
    /// Returns the delivery Adapter's validation, protocol or timeout error.
    pub async fn test(&self, config: &NotificationConfig) -> Result<(), NotificationDeliveryError> {
        self.delivery
            .deliver(
                config,
                &["测试通知".into(), "arbitern 通知渠道连通正常".into()],
            )
            .await
    }

    /// Lists public channel metadata without returning webhook or bot credentials.
    ///
    /// # Errors
    ///
    /// Returns an error when notification state cannot be read.
    pub async fn list(&self) -> Result<Vec<NotificationView>, NotificationServiceError> {
        Ok(self
            .state
            .list_notifications()
            .await?
            .iter()
            .map(arb_domain::Notification::public_view)
            .collect())
    }
}

fn now_ms() -> Result<u64, NotificationServiceError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| NotificationServiceError::Clock)?;
    u64::try_from(elapsed.as_millis()).map_err(|_| NotificationServiceError::Clock)
}

#[derive(Debug, Error)]
pub enum NotificationServiceError {
    #[error("invalid notification service request: {0}")]
    InvalidRequest(String),
    #[error("notification state failed: {0}")]
    State(#[from] OperatorStateError),
    #[error("system clock is outside the supported range")]
    Clock,
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{Notification, NotificationConfig, NotificationUpdate};
    use arb_ports::OperatorStateError;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct State {
        items: Vec<Notification>,
    }

    #[async_trait]
    impl NotificationStatePort for State {
        async fn insert_notification(
            &self,
            _notification: Notification,
        ) -> Result<(), OperatorStateError> {
            unreachable!()
        }

        async fn update_notification(
            &self,
            _update: NotificationUpdate,
        ) -> Result<(), OperatorStateError> {
            unreachable!()
        }

        async fn delete_notification(&self, _id: &str) -> Result<(), OperatorStateError> {
            unreachable!()
        }

        async fn load_notification(
            &self,
            _id: &str,
        ) -> Result<Option<Notification>, OperatorStateError> {
            unreachable!()
        }

        async fn list_notifications(&self) -> Result<Vec<Notification>, OperatorStateError> {
            Ok(self.items.clone())
        }
    }

    struct Delivery {
        calls: AtomicUsize,
        fail: bool,
    }

    #[async_trait]
    impl NotificationDeliveryPort for Delivery {
        async fn deliver(
            &self,
            _config: &NotificationConfig,
            _message: &[String],
        ) -> Result<(), NotificationDeliveryError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if self.fail {
                Err(NotificationDeliveryError::Delivery("fixture".into()))
            } else {
                Ok(())
            }
        }
    }

    fn notification(id: &str, disabled: bool, cooldown_ms: u64) -> Notification {
        Notification {
            id: id.into(),
            alias: id.into(),
            config: NotificationConfig::Lark {
                webhook_url: "https://example.test/hook".into(),
            },
            cooldown_ms,
            disabled,
        }
    }

    #[tokio::test]
    async fn cooldown_key_is_channel_id_plus_complete_message() {
        let delivery = Arc::new(Delivery {
            calls: AtomicUsize::new(0),
            fail: false,
        });
        let service = NotificationService::new(
            Arc::new(State {
                items: vec![notification("one", false, 1_000)],
            }),
            delivery.clone(),
        );

        assert_eq!(
            service
                .send_at(vec!["A".into(), "B".into()], 1_000)
                .await
                .unwrap(),
            NotificationSendReport {
                delivered: 1,
                failed: 0,
                cooled_down: 0,
                disabled: 0,
            }
        );
        assert_eq!(
            service
                .send_at(vec!["A".into(), "B".into()], 1_500)
                .await
                .unwrap()
                .cooled_down,
            1
        );
        assert_eq!(
            service
                .send_at(vec!["A".into(), "C".into()], 1_500)
                .await
                .unwrap()
                .delivered,
            1
        );
        assert_eq!(delivery.calls.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn disabled_and_delivery_failures_never_fail_the_sender() {
        let service = NotificationService::new(
            Arc::new(State {
                items: vec![
                    notification("disabled", true, 0),
                    notification("failing", false, 0),
                ],
            }),
            Arc::new(Delivery {
                calls: AtomicUsize::new(0),
                fail: true,
            }),
        );
        assert_eq!(
            service.send_at(vec!["message".into()], 10).await.unwrap(),
            NotificationSendReport {
                delivered: 0,
                failed: 1,
                cooled_down: 0,
                disabled: 1,
            }
        );
    }
}
