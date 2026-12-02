//! 插件控制面及安裝狀態端口，接收工作臺操作與面板訊息並返回脫敏資料。
//! 套件驗證、SQLite 實作和子進程生命週期由各自的實作者處理。

use anyhow::Result;
use arb_domain::{AccessTokenGrant, AccessTokenScope};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{collections::BTreeSet, pin::Pin};
use tokio::io::AsyncRead;

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginPermissions {
    pub net: BTreeSet<String>,
    pub core: PluginCorePermissions,
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginCorePermissions {
    pub scopes: BTreeSet<AccessTokenScope>,
    pub grants: AccessTokenGrant,
}

#[derive(Clone)]
pub struct PluginRow {
    pub id: String,
    pub version: String,
    pub enabled: bool,
    pub installed_at: i64,
    pub settings_json: String,
    pub approval_json: String,
    pub token_id: String,
    pub bundled: bool,
}

#[async_trait]
pub trait PluginStatePort: Send + Sync {
    async fn load_plugins(&self) -> Result<Vec<PluginRow>>;
    async fn save_plugin(&self, row: PluginRow) -> Result<()>;
    async fn delete_plugin(&self, id: String) -> Result<()>;
    async fn bundled_initialized(&self) -> Result<bool>;
    async fn mark_bundled_initialized(&self) -> Result<()>;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginUpdate {
    pub enabled: Option<bool>,
    pub approval: Option<PluginPermissions>,
    pub settings: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginPanelRequest {
    pub op: String,
    pub args: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("插件不存在")]
    Missing,
    #[error("插件操作衝突")]
    Conflict,
    #[error("插件暫不可用")]
    Unavailable,
    #[error("插件操作失敗")]
    Internal(#[from] anyhow::Error),
}

pub type PluginReader = Pin<Box<dyn AsyncRead + Send>>;

pub struct PluginAsset {
    pub content_type: &'static str,
    pub body: PluginReader,
}

#[async_trait]
pub trait PluginControlPort: Send + Sync {
    async fn list(&self) -> Value;
    async fn registry(&self) -> Value;
    async fn upload(&self, archive: PluginReader) -> Result<(), PluginError>;
    async fn update(&self, id: &str, update: PluginUpdate) -> Result<(), PluginError>;
    async fn delete(&self, id: &str) -> Result<(), PluginError>;
    async fn reinstall(&self, id: &str) -> Result<(), PluginError>;
    async fn panel(&self, id: &str, request: PluginPanelRequest) -> Result<Value, PluginError>;
    async fn asset(&self, id: &str, path: &str) -> Result<PluginAsset, PluginError>;
}
