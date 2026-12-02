//! 控制面访问令牌的签发、摘要校验、元数据变更与撤销通知。
//!
//! 管理请求通过 `AccessTokenStatePort` 读写状态，签发时返回一次明文，验证时返回脱敏身份。
//! 同一验证入口也接收启动时注入的只读具名部署身份，其摘要只驻留内存。持久撤销后通知流式消费者。
//! 文件读取、HTTP 鉴权、会话和数据库实现由调用者负责。

use arb_domain::{
    ACCESS_TOKEN_PREFIX, AccessTokenGrant, AccessTokenRecord, AccessTokenScope, AccessTokenView,
};
use arb_ports::{AccessTokenStatePort, OperatorStateError};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};
use subtle::{ConditionallySelectable, ConstantTimeEq};
use thiserror::Error;
use tokio::sync::{Mutex, broadcast};

const DEPLOYMENT_ID_PREFIX: &str = "deployment:";
const OPPORTUNITIES: &str = "opportunities";

pub const ACCESS_TOKEN_LAST_USED_THROTTLE_NS: i64 = 60_000_000_000;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct IssuedAccessToken {
    pub item: AccessTokenView,
    pub token: String,
}

#[derive(Clone)]
pub struct AccessTokenService {
    state: Arc<dyn AccessTokenStatePort>,
    deployment: Arc<Vec<AccessTokenRecord>>,
    last_used_writes: Arc<Mutex<HashMap<String, i64>>>,
    revocations: broadcast::Sender<String>,
}

impl AccessTokenService {
    #[must_use]
    pub fn new(state: Arc<dyn AccessTokenStatePort>) -> Self {
        Self {
            state,
            deployment: Arc::default(),
            last_used_writes: Arc::new(Mutex::new(HashMap::new())),
            revocations: broadcast::channel(64).0,
        }
    }

    /// Registers the process-local deployment identity from a 32-byte URL-safe bearer.
    ///
    /// # Errors
    ///
    /// Returns an error when the bearer is malformed.
    pub fn with_deployment_bearer(self, token: &str) -> Result<Self, AccessTokenServiceError> {
        self.register_deployment_identity(
            OPPORTUNITIES,
            token,
            [AccessTokenScope::ReadMarkets, AccessTokenScope::ReadCatalog].into(),
            AccessTokenGrant::default(),
        )
    }

    /// Registers a named, process-local read identity with explicit subject grants.
    ///
    /// # Errors
    ///
    /// Rejects reserved or invalid names, invalid permissions, malformed tokens and duplicates.
    pub fn with_deployment_identity(
        self,
        name: &str,
        token: &str,
        scopes: BTreeSet<AccessTokenScope>,
        grants: AccessTokenGrant,
    ) -> Result<Self, AccessTokenServiceError> {
        if name == OPPORTUNITIES
            || name.is_empty()
            || !name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
            })
            || scopes.is_empty()
            || scopes.contains(&AccessTokenScope::CommandCards)
            || !grants.command_card_ids.is_empty()
            || !grants.is_valid()
        {
            return Err(AccessTokenServiceError::InvalidRequest(
                "invalid deployment identity name or permissions".into(),
            ));
        }
        self.register_deployment_identity(name, token, scopes, grants)
    }

    fn register_deployment_identity(
        mut self,
        name: &str,
        token: &str,
        scopes: BTreeSet<AccessTokenScope>,
        grants: AccessTokenGrant,
    ) -> Result<Self, AccessTokenServiceError> {
        let token = token.trim();
        if token
            .strip_prefix(ACCESS_TOKEN_PREFIX)
            .and_then(|secret| URL_SAFE_NO_PAD.decode(secret).ok())
            .is_none_or(|secret| secret.len() != 32)
        {
            return Err(AccessTokenServiceError::InvalidRequest(
                "invalid deployment bearer format".into(),
            ));
        }
        let id = format!("{DEPLOYMENT_ID_PREFIX}{name}");
        let token_hash = hash_token(token);
        if self.deployment.iter().any(|record| {
            record.id == id || bool::from(record.token_hash.as_bytes().ct_eq(token_hash.as_bytes()))
        }) {
            return Err(AccessTokenServiceError::InvalidRequest(
                "duplicate deployment identity name or bearer".into(),
            ));
        }
        Arc::make_mut(&mut self.deployment).push(AccessTokenRecord {
            id,
            alias: name.into(),
            scopes,
            grants,
            token_hash,
            created_at_ns: 0,
            last_used_at_ns: None,
        });
        Ok(self)
    }

    /// Issues a `arbitern`-compatible `arbitern_` token and persists only its SHA-256 digest.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid metadata, an empty scope set, entropy failure or storage conflict.
    pub async fn issue(
        &self,
        alias: String,
        scopes: BTreeSet<AccessTokenScope>,
        created_at_ns: i64,
    ) -> Result<IssuedAccessToken, AccessTokenServiceError> {
        self.issue_with_grants(alias, scopes, AccessTokenGrant::default(), created_at_ns)
            .await
    }

    /// Issues a token with explicit per-identity card and symbol grants.
    ///
    /// The original [`Self::issue`] entry point remains the compatibility path for callers that
    /// only need the coarse catalog/market scopes.  Grant values are persisted with the identity,
    /// never inferred from a global card or symbol list.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid metadata, grants, an empty scope set, entropy failure or
    /// storage conflict.
    pub async fn issue_with_grants(
        &self,
        alias: String,
        scopes: BTreeSet<AccessTokenScope>,
        grants: AccessTokenGrant,
        created_at_ns: i64,
    ) -> Result<IssuedAccessToken, AccessTokenServiceError> {
        if created_at_ns < 0 || alias.is_empty() {
            return Err(AccessTokenServiceError::InvalidRequest(
                "access token alias and timestamp are required".into(),
            ));
        }
        if scopes.is_empty() {
            return Err(AccessTokenServiceError::InvalidRequest(
                "at least one access token scope is required".into(),
            ));
        }
        if !grants.is_valid() {
            return Err(AccessTokenServiceError::InvalidRequest(
                "access token grants are invalid".into(),
            ));
        }
        let mut secret = [0_u8; 32];
        getrandom::fill(&mut secret).map_err(|_| AccessTokenServiceError::Entropy)?;
        let token = format!("{ACCESS_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(secret));
        let mut identity = [0_u8; 9];
        getrandom::fill(&mut identity).map_err(|_| AccessTokenServiceError::Entropy)?;
        let record = AccessTokenRecord {
            id: URL_SAFE_NO_PAD.encode(identity),
            alias,
            scopes,
            grants,
            token_hash: hash_token(&token),
            created_at_ns,
            last_used_at_ns: None,
        };
        let item = record.public_view();
        self.state.insert_access_token(record).await?;
        Ok(IssuedAccessToken { item, token })
    }

    /// Verifies one bearer token and throttles durable `lastUsedAt` writes to once per minute.
    ///
    /// # Errors
    ///
    /// Returns an error when token state cannot be read or updated.
    pub async fn verify(
        &self,
        token: &str,
        current_time_ns: i64,
    ) -> Result<Option<AccessTokenView>, AccessTokenServiceError> {
        if current_time_ns < 0 || !token.starts_with(ACCESS_TOKEN_PREFIX) {
            return Ok(None);
        }
        let hash = hash_token(token);
        // Compare every fixed-length digest before branching on the result.
        let mut matched = u64::MAX;
        for (index, record) in (0_u64..).zip(self.deployment.iter()) {
            let equal = record.token_hash.as_bytes().ct_eq(hash.as_bytes());
            matched = u64::conditional_select(&matched, &index, equal);
        }
        if let Some(record) = usize::try_from(matched)
            .ok()
            .and_then(|index| self.deployment.get(index))
        {
            return Ok(Some(record.public_view()));
        }
        let Some(mut record) = self.state.find_access_token_by_hash(&hash).await? else {
            return Ok(None);
        };
        let should_write = {
            let mut writes = self.last_used_writes.lock().await;
            let should_write = writes.get(&record.id).is_none_or(|last| {
                current_time_ns.saturating_sub(*last) >= ACCESS_TOKEN_LAST_USED_THROTTLE_NS
            });
            if should_write {
                writes.insert(record.id.clone(), current_time_ns);
            }
            should_write
        };
        if should_write {
            self.state
                .touch_access_token(&record.id, current_time_ns)
                .await?;
            record.last_used_at_ns = Some(current_time_ns);
        }
        Ok(Some(record.public_view()))
    }

    /// Lists public token metadata without returning token hashes or plaintext secrets.
    ///
    /// # Errors
    ///
    /// Returns an error when token state cannot be read.
    pub async fn list(&self) -> Result<Vec<AccessTokenView>, AccessTokenServiceError> {
        Ok(self
            .state
            .list_access_tokens()
            .await?
            .iter()
            .map(AccessTokenRecord::public_view)
            .collect())
    }

    /// Checks the current scope of one identity independently of token enumeration.
    ///
    /// # Errors
    ///
    /// Returns an error when token state cannot be read.
    pub async fn has_active_scope(
        &self,
        id: &str,
        scope: AccessTokenScope,
    ) -> Result<bool, AccessTokenServiceError> {
        if id.starts_with(DEPLOYMENT_ID_PREFIX) {
            return Ok(self
                .deployment
                .iter()
                .any(|record| record.id == id && record.scopes.contains(&scope)));
        }
        Ok(self
            .state
            .find_access_token_by_id(id)
            .await?
            .is_some_and(|record| record.scopes.contains(&scope)))
    }

    /// Renames a saved token.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid/conflicting alias or unavailable token state.
    pub async fn rename(&self, id: &str, alias: &str) -> Result<(), AccessTokenServiceError> {
        self.state.rename_access_token(id, alias).await?;
        Ok(())
    }

    /// Permanently revokes a saved token.
    ///
    /// # Errors
    ///
    /// Returns an error when token state cannot be updated.
    pub async fn revoke(&self, id: &str) -> Result<(), AccessTokenServiceError> {
        self.state.revoke_access_token(id).await?;
        let _ = self.revocations.send(id.to_owned());
        self.last_used_writes.lock().await.remove(id);
        Ok(())
    }
    /// Observes durable revocations. Consumers must revalidate after subscribing and on lag.
    #[must_use]
    pub fn subscribe_revocations(&self) -> broadcast::Receiver<String> {
        self.revocations.subscribe()
    }
}

#[must_use]
pub fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    hex::encode(digest)
}

#[derive(Debug, Error)]
pub enum AccessTokenServiceError {
    #[error("invalid access-token request: {0}")]
    InvalidRequest(String),
    #[error("secure random generation failed")]
    Entropy,
    #[error("access-token state failed: {0}")]
    State(#[from] OperatorStateError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::RwLock;

    #[derive(Default)]
    struct State {
        records: RwLock<Vec<AccessTokenRecord>>,
        touches: AtomicUsize,
    }

    #[async_trait]
    impl AccessTokenStatePort for State {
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

        async fn rename_access_token(
            &self,
            id: &str,
            alias: &str,
        ) -> Result<(), OperatorStateError> {
            if let Some(record) = self
                .records
                .write()
                .await
                .iter_mut()
                .find(|record| record.id == id)
            {
                record.alias = alias.into();
            }
            Ok(())
        }

        async fn touch_access_token(
            &self,
            id: &str,
            last_used_at_ns: i64,
        ) -> Result<(), OperatorStateError> {
            self.touches.fetch_add(1, Ordering::Relaxed);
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

    #[tokio::test]
    async fn deployment_identity_has_fixed_scopes_and_is_ephemeral() {
        let state = Arc::new(State::default());
        let token = format!("{ACCESS_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode([42; 32]));
        let service = AccessTokenService::new(state.clone())
            .with_deployment_bearer(&format!("{token}\n"))
            .unwrap();
        let identity = service.verify(&token, 1).await.unwrap().unwrap();
        let scopes = [AccessTokenScope::ReadMarkets, AccessTokenScope::ReadCatalog];
        assert_eq!(identity.scopes, scopes.into());
        assert!(identity.grants.is_empty());
        for scope in scopes {
            assert!(service.has_active_scope(&identity.id, scope).await.unwrap());
        }
        assert!(service.list().await.unwrap().is_empty());
        assert_eq!(state.touches.load(Ordering::Relaxed), 0);

        let restarted = AccessTokenService::new(state);
        assert!(restarted.verify(&token, 2).await.unwrap().is_none());
        assert!(
            !restarted
                .has_active_scope(&identity.id, scopes[0])
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn eligibility_requires_current_identity_and_scope() {
        let service = AccessTokenService::new(Arc::new(State::default()));
        let issued = service
            .issue("agent".into(), [AccessTokenScope::ReadMarkets].into(), 1)
            .await
            .unwrap();
        let id = &issued.item.id;
        let scope = AccessTokenScope::ReadMarkets;

        assert!(service.has_active_scope(id, scope).await.unwrap());
        assert!(
            !service
                .has_active_scope(id, AccessTokenScope::ReadCatalog)
                .await
                .unwrap()
        );
        assert!(!service.has_active_scope("missing", scope).await.unwrap());
        let mut revocations = service.subscribe_revocations();
        service.revoke(id).await.unwrap();
        assert_eq!(revocations.try_recv().unwrap(), *id);
        assert!(!service.has_active_scope(id, scope).await.unwrap());
    }

    #[tokio::test]
    async fn grants_are_identity_scoped_and_require_the_matching_scope() {
        let service = AccessTokenService::new(Arc::new(State::default()));
        let issued = service
            .issue_with_grants(
                "events-agent".into(),
                [
                    AccessTokenScope::ReadEvents,
                    AccessTokenScope::ReadCards,
                    AccessTokenScope::CommandCards,
                ]
                .into(),
                AccessTokenGrant {
                    card_ids: ["card-1".into()].into(),
                    command_card_ids: ["card-command-1".into()].into(),
                    symbol_keys: ["binance:spot:BTCUSDT".into()].into(),
                },
                1,
            )
            .await
            .unwrap();
        let identity = service.verify(&issued.token, 2).await.unwrap().unwrap();
        assert!(identity.grants.allows_card("card-1"));
        assert!(!identity.grants.allows_card("card-2"));
        assert!(identity.grants.allows_command_card("card-command-1"));
        assert!(!identity.grants.allows_command_card("card-1"));
        assert!(identity.scopes.contains(&AccessTokenScope::CommandCards));
        assert!(identity.grants.allows_symbol("binance:spot:BTCUSDT"));
        assert!(!identity.grants.allows_symbol("BTCUSDT"));
        service.revoke(&identity.id).await.unwrap();
        assert!(service.verify(&issued.token, 3).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn issuance_requires_at_least_one_scope() {
        let state = Arc::new(State::default());
        let service = AccessTokenService::new(state.clone());

        assert!(matches!(
            service.issue("agent".into(), BTreeSet::new(), 1).await,
            Err(AccessTokenServiceError::InvalidRequest(_))
        ));
        assert!(state.records.read().await.is_empty());
    }

    #[tokio::test]
    async fn plaintext_is_returned_once_and_last_used_write_is_throttled() {
        let state = Arc::new(State::default());
        let service = AccessTokenService::new(state.clone());
        let issued = service
            .issue("agent".into(), [AccessTokenScope::ReadMarkets].into(), 1)
            .await
            .unwrap();
        assert!(issued.token.starts_with(ACCESS_TOKEN_PREFIX));
        assert!(
            !state.records.read().await[0]
                .token_hash
                .contains(&issued.token)
        );

        assert!(service.verify(&issued.token, 100).await.unwrap().is_some());
        assert!(service.verify(&issued.token, 200).await.unwrap().is_some());
        assert_eq!(state.touches.load(Ordering::Relaxed), 1);
        assert!(
            service
                .verify(&issued.token, 100 + ACCESS_TOKEN_LAST_USED_THROTTLE_NS)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(state.touches.load(Ordering::Relaxed), 2);
        assert!(
            service
                .verify("arbitern_invalid", 1)
                .await
                .unwrap()
                .is_none()
        );
    }
}
