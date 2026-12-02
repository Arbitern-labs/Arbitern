//! 启动时读取部署身份清单及各自的 bearer 文件，并将身份装配到访问令牌服务。
//!
//! 清单只包含权限和文件位置。服务接收身份摘要，HTTP 授权和持久令牌管理由各自的模块负责。

use anyhow::{Context, Result};
use arb_domain::{AccessTokenGrant, AccessTokenScope};
use arb_engine_core::AccessTokenService;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeploymentIdentity {
    name: String,
    secret_file: PathBuf,
    scopes: BTreeSet<AccessTokenScope>,
    grants: AccessTokenGrant,
}

pub(crate) fn load(
    mut service: AccessTokenService,
    opportunities_file: Option<&Path>,
    identities_file: Option<&Path>,
) -> Result<AccessTokenService> {
    if let Some(path) = opportunities_file {
        match fs::read_to_string(path) {
            Ok(secret) => service = service.with_deployment_bearer(&secret)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("读取机会插件部署令牌文件失败"),
        }
    }
    if let Some(path) = identities_file {
        let manifest = fs::read(path).context("读取部署身份清单失败")?;
        let identities: Vec<DeploymentIdentity> =
            serde_json::from_slice(&manifest).map_err(|error| {
                anyhow::anyhow!("部署身份清单无效（{}:{}）", error.line(), error.column())
            })?;
        let directory = path.parent().unwrap_or_else(|| Path::new(""));
        for (index, identity) in identities.into_iter().enumerate() {
            let secret = fs::read_to_string(directory.join(&identity.secret_file))
                .with_context(|| format!("读取第 {} 个部署身份的令牌文件失败", index + 1))?;
            service = service.with_deployment_identity(
                &identity.name,
                &secret,
                identity.scopes,
                identity.grants,
            )?;
        }
    }
    Ok(service)
}

#[cfg(test)]
mod tests {
    use super::*;
    use adapter_sqlite::SqlitePersistenceAdapter;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::sync::Arc;

    #[tokio::test]
    async fn core_only_startup_accepts_missing_opportunities_file_and_no_manifest() {
        let directory = test_directory();
        let state =
            Arc::new(SqlitePersistenceAdapter::open(directory.join("ledger.sqlite3")).unwrap());
        let service = load(
            AccessTokenService::new(state),
            Some(&directory.join("missing")),
            None,
        )
        .unwrap();
        assert!(service.list().await.unwrap().is_empty());
        assert!(service.verify(&bearer(1), 1).await.unwrap().is_none());
        fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn manifest_loads_separate_files_alongside_opportunities() {
        let directory = test_directory();
        let state =
            Arc::new(SqlitePersistenceAdapter::open(directory.join("ledger.sqlite3")).unwrap());
        let files = ["legacy", "events", "catalog"];
        for (byte, file) in (1..).zip(files) {
            fs::write(directory.join(file), bearer(byte)).unwrap();
        }
        let manifest = directory.join("identities.json");
        fs::write(
            &manifest,
            r#"[
            {"name":"notifications","secretFile":"events","scopes":["read:events"],
             "grants":{"symbolKeys":["binance:spot:BTCUSDT"]}},
            {"name":"history","secretFile":"catalog","scopes":["read:catalog"],"grants":{}}
        ]"#,
        )
        .unwrap();
        let service = load(
            AccessTokenService::new(state.clone()),
            Some(&directory.join("legacy")),
            Some(&manifest),
        )
        .unwrap();
        let legacy = service.verify(&bearer(1), 1).await.unwrap().unwrap();
        let events = service.verify(&bearer(2), 1).await.unwrap().unwrap();
        let catalog = service.verify(&bearer(3), 1).await.unwrap().unwrap();
        assert_eq!(legacy.id, "deployment:opportunities");
        assert_eq!(events.id, "deployment:notifications");
        assert!(events.grants.allows_symbol("binance:spot:BTCUSDT"));
        assert_eq!(catalog.id, "deployment:history");
        assert_eq!(catalog.scopes, [AccessTokenScope::ReadCatalog].into());
        assert!(service.list().await.unwrap().is_empty());

        fs::write(directory.join("catalog"), bearer(2)).unwrap();
        assert!(
            load(
                AccessTokenService::new(state.clone()),
                None,
                Some(&manifest)
            )
            .is_err()
        );
        fs::remove_file(directory.join("catalog")).unwrap();
        assert!(load(AccessTokenService::new(state), None, Some(&manifest)).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    fn bearer(byte: u8) -> String {
        format!(
            "{}{}",
            arb_domain::ACCESS_TOKEN_PREFIX,
            URL_SAFE_NO_PAD.encode([byte; 32])
        )
    }

    fn test_directory() -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "arbitern-deployment-{}-{}",
            std::process::id(),
            crate::runtime_support::unix_timestamp_ns().unwrap()
        ));
        fs::create_dir(&directory).unwrap();
        directory
    }
}
