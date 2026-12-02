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
    /// Builds the three-channel HTTP delivery adapter.
    ///
    /// # Errors
    ///
    /// Returns an error when the process HTTP client cannot be constructed.
    pub fn new(public_url: Option<String>) -> Result<Self, NotificationDeliveryError> {
        Self::with_client(public_url, Client::builder())
    }

    /// Builds a delivery adapter that sends only to the configured URLs, with redirects disabled.
    ///
    /// # Errors
    ///
    /// Returns an error when the process HTTP client cannot be constructed.
    pub fn without_redirects() -> Result<Self, NotificationDeliveryError> {
        Self::with_client(
            None,
            Client::builder().redirect(reqwest::redirect::Policy::none()),
        )
    }

    fn with_client(
        public_url: Option<String>,
        builder: reqwest::ClientBuilder,
    ) -> Result<Self, NotificationDeliveryError> {
        let client = builder.timeout(DELIVERY_TIMEOUT).build().map_err(|_| {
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

#[cfg(test)]
mod delivery_tests {
    use super::*;
    use adapter_sqlite::SqlitePersistenceAdapter;
    use arb_domain::Notification;
    use arb_notification_service::NotificationService;
    use arb_ports::NotificationStatePort;
    use axum::{Json, Router, extract::Path, routing::post};
    use std::sync::{Arc, Mutex};

    struct TlsListener(tokio::net::TcpListener, tokio_rustls::TlsAcceptor);

    impl axum::serve::Listener for TlsListener {
        type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
        type Addr = std::net::SocketAddr;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            loop {
                let (stream, addr) = self.0.accept().await.unwrap();
                if let Ok(stream) = self.1.accept(stream).await {
                    return (stream, addr);
                }
            }
        }

        fn local_addr(&self) -> std::io::Result<Self::Addr> {
            self.0.local_addr()
        }
    }

    async fn tls_fixture(
        router: Router,
    ) -> (String, reqwest::ClientBuilder, tokio::task::JoinHandle<()>) {
        let tls = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let lark_base = format!("https://localhost:{}", tls.local_addr().unwrap().port());
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let tls_config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
            )
            .unwrap();
        let server = tokio::spawn(async {
            axum::serve(TlsListener(tls, Arc::new(tls_config).into()), router)
                .await
                .unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_der(cert.der()).unwrap());
        (lark_base, client, server)
    }

    #[tokio::test]
    async fn fake_http_batch_covers_three_channels_cooldown_disabled_and_partial_failure() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let calls = seen.clone();
        let router = Router::new().route(
            "/{*path}",
            post(move |Path(path): Path<String>, Json(body): Json<Value>| {
                let calls = calls.clone();
                async move {
                    let response = match path.as_str() {
                        "lark" => json!({"code":0}),
                        "bark" => json!({"code":200}),
                        path if path.starts_with("bot") => json!({"ok":true}),
                        _ => json!({"code":1}),
                    };
                    calls.lock().unwrap().push((path, body));
                    Json(response)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let http_router = router.clone();
        let server = tokio::spawn(async { axum::serve(listener, http_router).await.unwrap() });
        let (lark_base, client, tls_server) = tls_fixture(router).await;
        let db = std::env::temp_dir().join(format!(
            "arbitern-notification-http-{}.sqlite3",
            std::process::id()
        ));
        let state = Arc::new(SqlitePersistenceAdapter::open(&db).unwrap());
        let mut adapter = NotificationHttpAdapter::with_client(None, client).unwrap();
        adapter.telegram_api_base.clone_from(&base);
        let lark = |path| NotificationConfig::Lark {
            webhook_url: format!("{lark_base}/{path}"),
        };
        for (id, config, disabled) in [
            ("lark", lark("lark"), false),
            (
                "bark",
                NotificationConfig::Bark {
                    push_url: format!("{base}/bark"),
                    level: BarkLevel::Active,
                    sound: "minuet".into(),
                    call: false,
                    volume: 5,
                },
                false,
            ),
            (
                "telegram",
                NotificationConfig::Telegram {
                    bot_token: format!("123456:{}", "x".repeat(35)),
                    chat_id: "@ops".into(),
                    disable_notification: true,
                },
                false,
            ),
            ("failing", lark("fail"), false),
            ("disabled", lark("disabled"), true),
        ] {
            state
                .insert_notification(Notification {
                    id: id.into(),
                    alias: id.into(),
                    config,
                    cooldown_ms: 1000,
                    disabled,
                })
                .await
                .unwrap();
        }
        let service = NotificationService::new(state, Arc::new(adapter));
        let lines = vec!["标题 <A>".into(), "正文 & B".into()];
        let report = service.send_at(lines.clone(), 100).await.unwrap();
        assert_eq!(
            (report.delivered, report.failed, report.disabled),
            (3, 1, 1)
        );
        assert_eq!(service.send_at(lines, 101).await.unwrap().cooled_down, 4);
        {
            let calls = seen.lock().unwrap();
            assert_eq!(calls.len(), 4);
            assert!(
                calls.iter().any(|(path, body)| path == "lark"
                    && body["content"]["text"] == "标题 <A>\n正文 & B")
            );
            assert!(calls.iter().any(|(path, body)| path == "bark"
                && body["title"] == "标题 <A>"
                && body["body"] == "正文 & B"));
            assert!(
                calls
                    .iter()
                    .any(|(path, body)| path.ends_with("/sendMessage")
                        && body["text"] == "<b>标题 &lt;A&gt;</b>\n正文 &amp; B")
            );
        }
        drop(service);
        std::fs::remove_file(db).unwrap();
        server.abort();
        tls_server.abort();
    }
}
