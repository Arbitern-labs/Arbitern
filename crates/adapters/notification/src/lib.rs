//! 将统一通知配置转换为 Lark、Bark 与 Telegram 的外部 HTTP 请求，并返回脱敏投递结果。
//! 输入是渠道配置和已格式化消息，输出成功或可诊断错误；阈值判断、冷却和通知持久化由上层负责。

use arb_domain::{BarkLevel, NotificationConfig};
use arb_ports::{NotificationDeliveryError, NotificationDeliveryPort};
use async_trait::async_trait;
use reqwest::Client;
use serde_json::{Value, json};
use std::time::Duration;

const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_PREVIEW_CHARS: usize = 200;
const TELEGRAM_API_BASE: &str = "https://api.telegram.org";

#[derive(Debug, Clone)]
pub struct NotificationHttpAdapter {
    client: Client,
    public_url: Option<String>,
    telegram_api_base: String,
}

impl NotificationHttpAdapter {
    /// Builds the three-channel HTTP delivery adapter used by arbitern 0.0.80.
    ///
    /// # Errors
    ///
    /// Returns an error when the process HTTP client cannot be constructed.
    pub fn new(public_url: Option<String>) -> Result<Self, NotificationDeliveryError> {
        let client = Client::builder()
            .timeout(DELIVERY_TIMEOUT)
            .build()
            .map_err(|_| {
                NotificationDeliveryError::Delivery(
                    "failed to construct notification HTTP client".into(),
                )
            })?;
        Ok(Self {
            client,
            public_url: public_url.map(|value| value.trim_end_matches('/').to_owned()),
            telegram_api_base: TELEGRAM_API_BASE.into(),
        })
    }

    async fn post_json(
        &self,
        url: &str,
        body: Value,
    ) -> Result<(u16, String), NotificationDeliveryError> {
        let response = self
            .client
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|_| {
                NotificationDeliveryError::Delivery("HTTP request failed or timed out".into())
            })?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(|_| {
            NotificationDeliveryError::Delivery(
                "notification response body could not be read".into(),
            )
        })?;
        Ok((status, text))
    }

    async fn deliver_lark(
        &self,
        webhook_url: &str,
        message: &[String],
    ) -> Result<(), NotificationDeliveryError> {
        let (status, text) = self.post_json(webhook_url, lark_payload(message)).await?;
        let payload =
            serde_json::from_str::<Value>(&text).map_err(|_| rejected("Lark", status, &text))?;
        if payload.get("code").and_then(Value::as_i64) == Some(0) {
            Ok(())
        } else {
            Err(rejected("Lark", status, &text))
        }
    }

    async fn deliver_bark(
        &self,
        push_url: &str,
        level: BarkLevel,
        sound: &str,
        call: bool,
        volume: u8,
        message: &[String],
    ) -> Result<(), NotificationDeliveryError> {
        let url = push_url.trim_end_matches('/');
        let (status, text) = self
            .post_json(
                url,
                bark_payload(
                    level,
                    sound,
                    call,
                    volume,
                    message,
                    self.public_url.as_deref(),
                ),
            )
            .await?;
        let payload =
            serde_json::from_str::<Value>(&text).map_err(|_| rejected("Bark", status, &text))?;
        if payload.get("code").and_then(Value::as_i64) == Some(200) {
            Ok(())
        } else {
            Err(rejected("Bark", status, &text))
        }
    }

    async fn deliver_telegram(
        &self,
        bot_token: &str,
        chat_id: &str,
        disable_notification: bool,
        message: &[String],
    ) -> Result<(), NotificationDeliveryError> {
        let url = format!(
            "{}/bot{bot_token}/sendMessage",
            self.telegram_api_base.trim_end_matches('/')
        );
        let (status, text) = self
            .post_json(
                &url,
                telegram_payload(chat_id, disable_notification, message),
            )
            .await?;
        let payload = serde_json::from_str::<Value>(&text)
            .map_err(|_| rejected("Telegram", status, &text))?;
        if payload.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(())
        } else {
            Err(rejected("Telegram", status, &text))
        }
    }
}

#[async_trait]
impl NotificationDeliveryPort for NotificationHttpAdapter {
    async fn deliver(
        &self,
        config: &NotificationConfig,
        message: &[String],
    ) -> Result<(), NotificationDeliveryError> {
        if !config.is_valid() || message.is_empty() || message.iter().any(String::is_empty) {
            return Err(NotificationDeliveryError::InvalidRequest(
                "notification config and every message line must be valid".into(),
            ));
        }
        match config {
            NotificationConfig::Lark { webhook_url } => {
                self.deliver_lark(webhook_url, message).await
            }
            NotificationConfig::Bark {
                push_url,
                level,
                sound,
                call,
                volume,
            } => {
                self.deliver_bark(push_url, *level, sound, *call, *volume, message)
                    .await
            }
            NotificationConfig::Telegram {
                bot_token,
                chat_id,
                disable_notification,
            } => {
                self.deliver_telegram(bot_token, chat_id, *disable_notification, message)
                    .await
            }
        }
    }
}

fn lark_payload(message: &[String]) -> Value {
    json!({
        "msg_type": "text",
        "content": { "text": message.join("\n") },
    })
}

fn bark_payload(
    level: BarkLevel,
    sound: &str,
    call: bool,
    volume: u8,
    message: &[String],
    public_url: Option<&str>,
) -> Value {
    let mut payload = json!({
        "title": message[0],
        "body": message[1..].join("\n"),
        "level": level,
        "sound": sound,
        "volume": volume,
    });
    let object = payload.as_object_mut().expect("Bark payload is an object");
    if call {
        object.insert("call".into(), Value::String("1".into()));
    }
    if let Some(public_url) = public_url {
        object.insert(
            "icon".into(),
            Value::String(format!("{public_url}/favicon.svg")),
        );
        object.insert("url".into(), Value::String(public_url.into()));
    }
    payload
}

fn telegram_payload(chat_id: &str, disable_notification: bool, message: &[String]) -> Value {
    let mut lines = Vec::with_capacity(message.len());
    lines.push(format!("<b>{}</b>", escape_html(&message[0])));
    lines.extend(message[1..].iter().map(|line| escape_html(line)));
    json!({
        "chat_id": chat_id,
        "text": lines.join("\n"),
        "parse_mode": "HTML",
        "disable_notification": disable_notification,
    })
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn rejected(channel: &str, status: u16, response: &str) -> NotificationDeliveryError {
    let preview = response
        .chars()
        .take(RESPONSE_PREVIEW_CHARS)
        .collect::<String>();
    NotificationDeliveryError::Delivery(format!(
        "{channel} rejected the request with HTTP {status}: {preview}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbitern_payload_shapes_are_preserved_and_telegram_is_escaped() {
        assert_eq!(
            lark_payload(&["标题".into(), "正文".into()]),
            json!({"msg_type":"text","content":{"text":"标题\n正文"}})
        );
        assert_eq!(
            bark_payload(
                BarkLevel::Active,
                "minuet",
                true,
                5,
                &["标题".into(), "正文".into()],
                None,
            ),
            json!({
                "title":"标题", "body":"正文", "level":"active", "sound":"minuet",
                "volume":5, "call":"1"
            })
        );
        assert_eq!(
            telegram_payload("@ops", true, &["<标题>".into(), "A&B".into()]),
            json!({
                "chat_id":"@ops", "text":"<b>&lt;标题&gt;</b>\nA&amp;B",
                "parse_mode":"HTML", "disable_notification":true
            })
        );
    }

    #[test]
    fn delivery_errors_truncate_untrusted_responses() {
        let error = rejected("Bark", 500, &"x".repeat(500)).to_string();
        assert!(error.len() < 300);
        assert!(!error.contains(&"x".repeat(201)));
    }
}
