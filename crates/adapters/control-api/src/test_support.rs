//! control-api 測試共用的 Port fake；只保存測試需要的控制面與令牌狀態。
//!
//! fake 不模擬 SQLite schema 或交易所協議，輸入輸出均遵循 Ports 契約；具體存儲
//! adapter 的 schema/持久化驗證由 adapter 自身與應用集成測試負責。

use arb_domain::AccessTokenRecord;
use arb_engine_core::AccessTokenService;
use arb_ports::{AccessTokenStatePort, ControlStatePort, OperatorStateError};
use arb_test_support::ControlStateFake;
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Default)]
struct AccessTokenState {
    records: RwLock<Vec<AccessTokenRecord>>,
}

#[async_trait]
impl AccessTokenStatePort for AccessTokenState {
    async fn insert_access_token(
        &self,
        token: AccessTokenRecord,
    ) -> Result<(), OperatorStateError> {
        self.records.write().await.push(token);
        Ok(())
    }

    async fn list_access_tokens(&self) -> Result<Vec<AccessTokenRecord>, OperatorStateError> {
        Ok(self.records.read().await.clone())
    }

    async fn find_access_token_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<AccessTokenRecord>, OperatorStateError> {
        Ok(self
            .records
            .read()
            .await
            .iter()
            .find(|record| record.token_hash == token_hash)
            .cloned())
    }

    async fn find_access_token_by_id(
        &self,
        id: &str,
    ) -> Result<Option<AccessTokenRecord>, OperatorStateError> {
        Ok(self
            .records
            .read()
            .await
            .iter()
            .find(|record| record.id == id)
            .cloned())
    }

    async fn rename_access_token(&self, id: &str, alias: &str) -> Result<(), OperatorStateError> {
        if let Some(record) = self
            .records
            .write()
            .await
            .iter_mut()
            .find(|record| record.id == id)
        {
            record.alias = alias.to_owned();
        }
        Ok(())
    }

    async fn touch_access_token(
        &self,
        id: &str,
        last_used_at_ns: i64,
    ) -> Result<(), OperatorStateError> {
        if let Some(record) = self
            .records
            .write()
            .await
            .iter_mut()
            .find(|record| record.id == id)
        {
            record.last_used_at_ns = Some(last_used_at_ns);
        }
        Ok(())
    }

    async fn revoke_access_token(&self, id: &str) -> Result<(), OperatorStateError> {
        self.records.write().await.retain(|record| record.id != id);
        Ok(())
    }
}

/// Builds an isolated in-memory `AccessTokenService` for route/auth tests.
pub(crate) fn access_token_service() -> Arc<AccessTokenService> {
    Arc::new(AccessTokenService::new(Arc::new(
        AccessTokenState::default(),
    )))
}

/// Returns an isolated state fixture with a startup-configured monitor.
pub(crate) fn control_state() -> Arc<dyn ControlStatePort> {
    Arc::new(ControlStateFake::with_configured_pairs(vec![
        "startup".into(),
    ]))
}
