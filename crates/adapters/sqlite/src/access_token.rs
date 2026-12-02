//! 负责访问令牌记录及其按身份分离的读取/命令授权文档的持久化生命周期，并按哈希或身份查询；输入是令牌端口请求，输出是不含明文令牌的记录；不负责认证策略、令牌生成或 HTTP 路由。

use super::{
    AccessTokenRecord, AccessTokenStatePort, OperatorStateError, SqlitePersistenceAdapter,
    decode_access_token_row, operator_constraint_or_storage, operator_storage_error,
    validate_operator_alias, validate_operator_identity, validate_persisted_access_token,
    validate_token_hash,
};
use async_trait::async_trait;
use rusqlite::{OptionalExtension, params};

#[async_trait]
impl AccessTokenStatePort for SqlitePersistenceAdapter {
    async fn insert_access_token(
        &self,
        token: AccessTokenRecord,
    ) -> Result<(), OperatorStateError> {
        if !token.is_valid() {
            return Err(OperatorStateError::InvalidRequest(
                "access token is invalid".into(),
            ));
        }
        let scopes_json = serde_json::to_string(&token.scopes).map_err(operator_storage_error)?;
        let grants_json = serde_json::to_string(&token.grants).map_err(operator_storage_error)?;
        self.with_operator_connection(move |connection| {
            connection
                .execute(
                    "INSERT INTO access_tokens
                     (id, alias, token_hash, created_at_ns, last_used_at_ns, scopes_json, grants_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        token.id,
                        token.alias,
                        token.token_hash,
                        token.created_at_ns,
                        token.last_used_at_ns,
                        scopes_json,
                        grants_json,
                    ],
                )
                .map(|_| ())
                .map_err(operator_constraint_or_storage(
                    "access token identity, alias or hash already exists",
                ))
        })
        .await
    }

    async fn list_access_tokens(&self) -> Result<Vec<AccessTokenRecord>, OperatorStateError> {
        self.with_operator_connection(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT id, alias, token_hash, created_at_ns, last_used_at_ns, scopes_json,
                            grants_json
                     FROM access_tokens ORDER BY created_at_ns DESC, id DESC",
                )
                .map_err(operator_storage_error)?;
            statement
                .query_map([], decode_access_token_row)
                .map_err(operator_storage_error)?
                .map(|row| {
                    row.map_err(operator_storage_error)
                        .and_then(validate_persisted_access_token)
                })
                .collect()
        })
        .await
    }

    async fn find_access_token_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<AccessTokenRecord>, OperatorStateError> {
        validate_token_hash(token_hash)?;
        self.find_access_token("token_hash", token_hash).await
    }

    async fn find_access_token_by_id(
        &self,
        id: &str,
    ) -> Result<Option<AccessTokenRecord>, OperatorStateError> {
        validate_operator_identity(id, "access token")?;
        self.find_access_token("id", id).await
    }

    async fn rename_access_token(&self, id: &str, alias: &str) -> Result<(), OperatorStateError> {
        validate_operator_identity(id, "access token")?;
        validate_operator_alias(alias)?;
        let id = id.to_owned();
        let alias = alias.to_owned();
        self.with_operator_connection(move |connection| {
            connection
                .execute(
                    "UPDATE access_tokens SET alias = ?2 WHERE id = ?1",
                    params![id, alias],
                )
                .map(|_| ())
                .map_err(operator_constraint_or_storage(
                    "access token alias already exists",
                ))
        })
        .await
    }

    async fn touch_access_token(
        &self,
        id: &str,
        last_used_at_ns: i64,
    ) -> Result<(), OperatorStateError> {
        validate_operator_identity(id, "access token")?;
        if last_used_at_ns < 0 {
            return Err(OperatorStateError::InvalidRequest(
                "access token timestamp is invalid".into(),
            ));
        }
        let id = id.to_owned();
        self.with_operator_connection(move |connection| {
            connection
                .execute(
                    "UPDATE access_tokens SET last_used_at_ns = ?2 WHERE id = ?1",
                    params![id, last_used_at_ns],
                )
                .map(|_| ())
                .map_err(operator_storage_error)
        })
        .await
    }

    async fn revoke_access_token(&self, id: &str) -> Result<(), OperatorStateError> {
        validate_operator_identity(id, "access token")?;
        let id = id.to_owned();
        self.with_operator_connection(move |connection| {
            connection
                .execute("DELETE FROM access_tokens WHERE id = ?1", params![id])
                .map(|_| ())
                .map_err(operator_storage_error)
        })
        .await
    }
}

impl SqlitePersistenceAdapter {
    async fn find_access_token(
        &self,
        column: &'static str,
        value: &str,
    ) -> Result<Option<AccessTokenRecord>, OperatorStateError> {
        let value = value.to_owned();
        self.with_operator_connection(move |connection| {
            connection
                .query_row(
                    &format!(
                        "SELECT id, alias, token_hash, created_at_ns, last_used_at_ns, scopes_json,
                              grants_json
                              FROM access_tokens WHERE {column} = ?1"
                    ),
                    params![value],
                    decode_access_token_row,
                )
                .optional()
                .map_err(operator_storage_error)?
                .map(validate_persisted_access_token)
                .transpose()
        })
        .await
    }
}
