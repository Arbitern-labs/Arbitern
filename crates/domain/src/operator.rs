//! 运维日志、通知渠道和访问令牌的控制面领域记录与查询值对象。
//!
//! 本模块接收已脱敏的配置、记录、分页游标和更新时间，输出可序列化的状态投影；日志采集、外部
//! 通知投递、冷却调度、令牌明文签发/哈希和持久化实现不属于本模块。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

/// 卡片执行诊断的日志事件标识，由生产者和保留期清理共用。
pub const HEDGING_DIAGNOSTIC_LOG_EVENT: &str = "hedging.diagnostic";

pub const ACCESS_TOKEN_PREFIX: &str = "arbitern_";

pub const ALL_OPERATOR_LOG_LEVELS: [OperatorLogLevel; 6] = [
    OperatorLogLevel::Fatal,
    OperatorLogLevel::Error,
    OperatorLogLevel::Warn,
    OperatorLogLevel::Info,
    OperatorLogLevel::Debug,
    OperatorLogLevel::Trace,
];

#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OperatorLogLevel {
    Fatal,
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl OperatorLogLevel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fatal => "fatal",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "fatal" => Some(Self::Fatal),
            "error" => Some(Self::Error),
            "warn" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            "trace" => Some(Self::Trace),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct NewOperatorLogRecord {
    pub timestamp: i64,
    pub level: OperatorLogLevel,
    pub event: String,
    pub trace: Option<String>,
    pub message: String,
    pub data: Option<Value>,
}

impl NewOperatorLogRecord {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.timestamp >= 0
            && valid_log_event(&self.event)
            && self.trace.as_deref().is_none_or(|trace| !trace.is_empty())
            && !self.message.is_empty()
            && self.data.as_ref().is_none_or(Value::is_object)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct OperatorLogRecord {
    pub id: i64,
    pub timestamp: i64,
    pub level: OperatorLogLevel,
    pub event: String,
    pub trace: Option<String>,
    pub message: String,
    pub data: Option<Value>,
}

impl OperatorLogRecord {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.id > 0
            && self.timestamp >= 0
            && valid_log_event(&self.event)
            && self.trace.as_deref().is_none_or(|trace| !trace.is_empty())
            && !self.message.is_empty()
            && self.data.as_ref().is_none_or(Value::is_object)
    }
}

fn valid_log_event(event: &str) -> bool {
    !event.is_empty()
        && event.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
pub struct OperatorLogCursor {
    pub timestamp: i64,
    pub id: i64,
}

impl OperatorLogCursor {
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.timestamp >= 0 && self.id > 0
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct OperatorLogQuery {
    pub levels: Vec<OperatorLogLevel>,
    pub event: Option<String>,
    pub trace: Option<String>,
    pub cursor: Option<OperatorLogCursor>,
    pub limit: usize,
}

impl OperatorLogQuery {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.event.as_deref().is_none_or(valid_log_event)
            && self.trace.as_deref().is_none_or(|trace| !trace.is_empty())
            && self.cursor.is_none_or(OperatorLogCursor::is_valid)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct OperatorLogPage {
    pub items: Vec<OperatorLogRecord>,
    pub cursor: Option<OperatorLogCursor>,
}

pub const BARK_SOUNDS: [&str; 32] = [
    "alarm",
    "anticipate",
    "bell",
    "birdsong",
    "bloom",
    "calypso",
    "chime",
    "choo",
    "descent",
    "electronic",
    "fanfare",
    "glass",
    "gotosleep",
    "healthnotification",
    "horn",
    "ladder",
    "mailsent",
    "minuet",
    "multiwayinvitation",
    "newmail",
    "newsflash",
    "noir",
    "paymentsuccess",
    "shake",
    "sherwoodforest",
    "silence",
    "spell",
    "suspense",
    "telegraph",
    "tiptoes",
    "typewriters",
    "update",
];

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationChannel {
    Lark,
    Bark,
    Telegram,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BarkLevel {
    Active,
    TimeSensitive,
    Critical,
    Passive,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "channel",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum NotificationConfig {
    Lark {
        webhook_url: String,
    },
    Bark {
        push_url: String,
        level: BarkLevel,
        sound: String,
        call: bool,
        volume: u8,
    },
    Telegram {
        bot_token: String,
        chat_id: String,
        disable_notification: bool,
    },
}

impl NotificationConfig {
    #[must_use]
    pub const fn channel(&self) -> NotificationChannel {
        match self {
            Self::Lark { .. } => NotificationChannel::Lark,
            Self::Bark { .. } => NotificationChannel::Bark,
            Self::Telegram { .. } => NotificationChannel::Telegram,
        }
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Lark { webhook_url } => valid_url(webhook_url, true),
            Self::Bark {
                push_url,
                sound,
                volume,
                ..
            } => {
                valid_url(push_url, false) && BARK_SOUNDS.contains(&sound.as_str()) && *volume <= 10
            }
            Self::Telegram {
                bot_token, chat_id, ..
            } => valid_telegram_token(bot_token) && valid_telegram_chat(chat_id),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct Notification {
    pub id: String,
    pub alias: String,
    pub config: NotificationConfig,
    pub cooldown_ms: u64,
    pub disabled: bool,
}

impl Notification {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_id(&self.id) && valid_alias(&self.alias) && self.config.is_valid()
    }

    #[must_use]
    pub fn public_view(&self) -> NotificationView {
        NotificationView {
            id: self.id.clone(),
            channel: self.config.channel(),
            alias: self.alias.clone(),
            cooldown_ms: self.cooldown_ms,
            disabled: self.disabled,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct NotificationView {
    pub id: String,
    pub channel: NotificationChannel,
    pub alias: String,
    #[serde(rename = "cooldown")]
    pub cooldown_ms: u64,
    pub disabled: bool,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct NotificationUpdate {
    pub id: String,
    pub alias: String,
    #[serde(rename = "cooldown")]
    pub cooldown_ms: u64,
    pub disabled: bool,
}

impl NotificationUpdate {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_id(&self.id) && valid_alias(&self.alias)
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Deserialize, Serialize)]
pub enum AccessTokenScope {
    #[serde(rename = "read:catalog")]
    ReadCatalog,
    #[serde(rename = "read:markets")]
    ReadMarkets,
    #[serde(rename = "read:events")]
    ReadEvents,
    #[serde(rename = "read:cards")]
    ReadCards,
    #[serde(rename = "cmd:cards")]
    CommandCards,
}

/// Explicit resources an access-token identity may access in addition to its coarse scopes.
///
/// Empty sets are intentionally deny-by-default for the corresponding resource family. Read
/// event card grants and command card grants are deliberately separate: observing a card event
/// must never imply permission to mutate that card. The key in `symbol_keys` is the complete
/// `venue:market_type:instrument` identity, rather than a display symbol that could collide
/// across products or venues.
#[derive(Debug, Clone, Eq, PartialEq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AccessTokenGrant {
    #[serde(default, rename = "cardIds")]
    pub card_ids: BTreeSet<String>,
    #[serde(
        default,
        rename = "commandCardIds",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    pub command_card_ids: BTreeSet<String>,
    #[serde(default, rename = "symbolKeys")]
    pub symbol_keys: BTreeSet<String>,
}

impl AccessTokenGrant {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.card_ids.iter().all(|id| valid_id(id))
            && self.command_card_ids.iter().all(|id| valid_id(id))
            && self.symbol_keys.iter().all(|key| valid_symbol_key(key))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.card_ids.is_empty() && self.command_card_ids.is_empty() && self.symbol_keys.is_empty()
    }

    #[must_use]
    pub fn allows_card(&self, card_id: &str) -> bool {
        self.card_ids.contains(card_id)
    }

    #[must_use]
    pub fn allows_command_card(&self, card_id: &str) -> bool {
        self.command_card_ids.contains(card_id)
    }

    #[must_use]
    pub fn allows_symbol(&self, symbol_key: &str) -> bool {
        self.symbol_keys.contains(symbol_key)
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AccessTokenRecord {
    pub id: String,
    pub alias: String,
    pub token_hash: String,
    pub scopes: BTreeSet<AccessTokenScope>,
    pub grants: AccessTokenGrant,
    pub created_at_ns: i64,
    pub last_used_at_ns: Option<i64>,
}

impl AccessTokenRecord {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        valid_id(&self.id)
            && valid_alias(&self.alias)
            && !self.scopes.is_empty()
            && self.grants.is_valid()
            && self.token_hash.len() == 64
            && self.token_hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            && self.created_at_ns >= 0
            && self
                .last_used_at_ns
                .is_none_or(|timestamp| timestamp >= self.created_at_ns)
    }

    #[must_use]
    pub fn public_view(&self) -> AccessTokenView {
        AccessTokenView {
            id: self.id.clone(),
            alias: self.alias.clone(),
            scopes: self.scopes.clone(),
            grants: self.grants.clone(),
            created_at: self.created_at_ns / 1_000_000,
            last_used_at: self.last_used_at_ns.map(|timestamp| timestamp / 1_000_000),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct AccessTokenView {
    pub id: String,
    pub alias: String,
    pub scopes: BTreeSet<AccessTokenScope>,
    #[serde(default, skip_serializing_if = "AccessTokenGrant::is_empty")]
    pub grants: AccessTokenGrant,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "lastUsedAt")]
    pub last_used_at: Option<i64>,
}

fn valid_url(value: &str, https_only: bool) -> bool {
    !value.is_empty()
        && !value.chars().any(char::is_whitespace)
        && (value.starts_with("https://") || (!https_only && value.starts_with("http://")))
}

fn valid_telegram_token(value: &str) -> bool {
    let Some((id, secret)) = value.split_once(':') else {
        return false;
    };
    !id.is_empty()
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && (30..=64).contains(&secret.len())
        && secret
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_telegram_chat(value: &str) -> bool {
    if let Some(channel) = value.strip_prefix('@') {
        return !channel.is_empty()
            && channel
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    }
    value
        .strip_prefix('-')
        .unwrap_or(value)
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        && !value.is_empty()
        && value != "-"
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_symbol_key(value: &str) -> bool {
    value.len() <= 256 && crate::parse_market_pair(value).is_some()
}

fn valid_alias(value: &str) -> bool {
    !value.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_configs_match_arbitern_channel_validation() {
        assert!(
            NotificationConfig::Lark {
                webhook_url: "https://open.feishu.cn/open-apis/bot/v2/hook/demo".into(),
            }
            .is_valid()
        );
        assert!(
            !NotificationConfig::Lark {
                webhook_url: "http://example.test/hook".into(),
            }
            .is_valid()
        );
        assert!(
            !NotificationConfig::Lark {
                webhook_url: " https://example.test/hook".into(),
            }
            .is_valid()
        );
        assert!(
            NotificationConfig::Bark {
                push_url: "https://api.day.app/device-key".into(),
                level: BarkLevel::TimeSensitive,
                sound: "minuet".into(),
                call: false,
                volume: 5,
            }
            .is_valid()
        );
        assert!(
            NotificationConfig::Telegram {
                bot_token: format!("123456:{}", "a".repeat(30)),
                chat_id: "-1001234567890".into(),
                disable_notification: false,
            }
            .is_valid()
        );
    }

    #[test]
    fn public_views_never_expose_notification_or_token_secrets() {
        let notification = Notification {
            id: "notification-1".into(),
            alias: "值班".into(),
            config: NotificationConfig::Telegram {
                bot_token: format!("123456:{}", "a".repeat(30)),
                chat_id: "@ops".into(),
                disable_notification: true,
            },
            cooldown_ms: 60_000,
            disabled: false,
        };
        assert_eq!(
            notification.public_view().channel,
            NotificationChannel::Telegram
        );

        let token = AccessTokenRecord {
            id: "token-1".into(),
            alias: "agent".into(),
            token_hash: "a".repeat(64),
            scopes: [AccessTokenScope::ReadMarkets].into(),
            grants: AccessTokenGrant::default(),
            created_at_ns: 1,
            last_used_at_ns: None,
        };
        assert!(token.is_valid());
        assert_eq!(token.public_view().alias, "agent");
    }

    #[test]
    fn token_grants_require_full_symbol_keys_and_round_trip_wire_names() {
        let grants = AccessTokenGrant {
            card_ids: ["card-1".into()].into(),
            command_card_ids: ["card-command-1".into()].into(),
            symbol_keys: ["binance:spot:BTCUSDT".into()].into(),
        };
        assert!(grants.is_valid());
        assert!(valid_symbol_key("hyperliquid:futures:market:SYMBOL"));
        assert!(!valid_symbol_key("unknown:spot:SYMBOL"));
        assert!(grants.allows_card("card-1"));
        assert!(grants.allows_command_card("card-command-1"));
        assert!(!grants.allows_command_card("card-1"));
        assert!(grants.allows_symbol("binance:spot:BTCUSDT"));
        assert!(!grants.allows_symbol("BTCUSDT"));
        assert_eq!(
            serde_json::to_value(grants).unwrap(),
            serde_json::json!({
                "cardIds": ["card-1"],
                "commandCardIds": ["card-command-1"],
                "symbolKeys": ["binance:spot:BTCUSDT"]
            })
        );
    }

    #[test]
    fn command_card_scope_round_trips_without_aliasing_read_card_scope() {
        let scope = AccessTokenScope::CommandCards;
        assert_eq!(serde_json::to_value(scope).unwrap(), "cmd:cards");
        assert_eq!(
            serde_json::from_value::<AccessTokenScope>(serde_json::json!("cmd:cards")).unwrap(),
            scope
        );

        let read_grant = AccessTokenGrant {
            card_ids: ["card-read".into()].into(),
            ..AccessTokenGrant::default()
        };
        assert!(!read_grant.allows_command_card("card-read"));
    }

    #[test]
    fn operator_wire_shape_matches_arbitern_0_0_80() {
        let config = NotificationConfig::Telegram {
            bot_token: format!("123456:{}", "a".repeat(30)),
            chat_id: "@ops".into(),
            disable_notification: true,
        };
        assert_eq!(
            serde_json::to_value(config).unwrap(),
            serde_json::json!({
                "channel": "telegram",
                "botToken": format!("123456:{}", "a".repeat(30)),
                "chatId": "@ops",
                "disableNotification": true
            })
        );
        let view = AccessTokenRecord {
            id: "token-1".into(),
            alias: "agent".into(),
            token_hash: "a".repeat(64),
            scopes: [AccessTokenScope::ReadMarkets].into(),
            grants: AccessTokenGrant::default(),
            created_at_ns: 1_234_000_000,
            last_used_at_ns: Some(2_345_000_000),
        }
        .public_view();
        assert_eq!(
            serde_json::to_value(view).unwrap(),
            serde_json::json!({
                "id": "token-1",
                "alias": "agent",
                "scopes": ["read:markets"],
                "createdAt": 1_234,
                "lastUsedAt": 2_345
            })
        );
        let log = OperatorLogRecord {
            id: 7,
            timestamp: 1_234,
            level: OperatorLogLevel::Warn,
            event: "account.stream.reconnect".into(),
            trace: Some("trace-1".into()),
            message: "连接重试".into(),
            data: Some(serde_json::json!({"error": "timeout"})),
        };
        assert_eq!(
            serde_json::to_value(log).unwrap(),
            serde_json::json!({
                "id": 7,
                "timestamp": 1_234,
                "level": "warn",
                "event": "account.stream.reconnect",
                "trace": "trace-1",
                "message": "连接重试",
                "data": {"error": "timeout"}
            })
        );
    }

    #[test]
    fn log_query_accepts_empty_and_duplicate_levels_like_arbitern() {
        let valid = OperatorLogQuery {
            levels: vec![OperatorLogLevel::Error, OperatorLogLevel::Warn],
            event: Some("order.submit.failed".into()),
            trace: Some("trace-1".into()),
            cursor: Some(OperatorLogCursor {
                timestamp: 10,
                id: 2,
            }),
            limit: 100,
        };
        assert!(valid.is_valid());
        assert!(
            OperatorLogQuery {
                levels: vec![],
                event: None,
                trace: None,
                cursor: None,
                limit: 100,
            }
            .is_valid()
        );
        assert!(
            OperatorLogQuery {
                levels: vec![OperatorLogLevel::Info, OperatorLogLevel::Info],
                event: None,
                trace: None,
                cursor: None,
                limit: 100,
            }
            .is_valid()
        );
    }
}
