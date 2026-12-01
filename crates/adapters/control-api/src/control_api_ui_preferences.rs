//! 控制台界面语言偏好：在控制数据目录持久保存 `ui-preferences.json`，供 PWA 启动时读取。
//!
//! 输入是部署时可选的 `ARBITERN_LANGUAGE` 预设与浏览器首次选择/设置页修改；输出是公开的
//! `GET /api/v1/ui-preferences` 和受认证保护的 `PUT`。文件位于数据卷，镜像更新后继续沿用。
//! 本模块不翻译后端错误、日志或交易所文本，也不参与任何交易、账户或认证状态。

use super::{
    ApiError, ControlApiState, Deserialize, Json, JsonRejection, PathBuf, Result, Serialize, State,
    control_json, env,
};
use anyhow::Context;
use std::{fs, path::Path};
use tokio::sync::RwLock;

const LANGUAGE_ENV: &str = "ARBITERN_LANGUAGE";
const FILE_NAME: &str = "ui-preferences.json";

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum UiLanguage {
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}

impl UiLanguage {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "cn" | "chinese" => Some(Self::ZhCn),
            "en" | "en-us" | "english" => Some(Self::En),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(super) struct UiPreferencesView {
    /// `None` 表示尚未选择，PWA 会在首次打开时要求选择语言。
    language: Option<UiLanguage>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateUiPreferencesRequest {
    language: UiLanguage,
}

pub(super) struct UiPreferences {
    path: PathBuf,
    current: RwLock<UiPreferencesView>,
}

impl UiPreferences {
    /// 已保存的选择优先；没有文件时使用部署环境变量预设。已有账户的旧部署升级时
    /// 视为已经在用中文，避免升级后再弹出首次选择；全新部署才等待浏览器首次选择。
    pub(super) fn load(directory: &Path, existing_install: bool) -> anyhow::Result<Self> {
        let path = directory.join(FILE_NAME);
        let stored = match fs::read(&path) {
            Ok(bytes) => Some(
                serde_json::from_slice::<UiPreferencesView>(&bytes)
                    .with_context(|| format!("failed to parse {}", path.display()))?,
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        let current = stored.unwrap_or_else(|| UiPreferencesView {
            language: env::var(LANGUAGE_ENV)
                .ok()
                .and_then(|value| UiLanguage::parse(&value))
                .or(existing_install.then_some(UiLanguage::ZhCn)),
        });
        Ok(Self {
            path,
            current: RwLock::new(current),
        })
    }

    async fn view(&self) -> UiPreferencesView {
        *self.current.read().await
    }

    /// 首次选择前允许在 TOTP 登录前写入；选定后修改语言需要正常会话。
    pub(super) async fn chosen(&self) -> bool {
        self.current.read().await.language.is_some()
    }

    async fn set_language(&self, language: UiLanguage) -> anyhow::Result<UiPreferencesView> {
        let mut current = self.current.write().await;
        let next = UiPreferencesView {
            language: Some(language),
        };
        let temporary = self.path.with_extension("json.tmp");
        fs::write(&temporary, serde_json::to_vec_pretty(&next)?)?;
        fs::rename(&temporary, &self.path)?;
        *current = next;
        Ok(next)
    }
}

pub(super) async fn get_ui_preferences(
    State(state): State<ControlApiState>,
) -> Json<UiPreferencesView> {
    Json(state.ui_preferences.view().await)
}

pub(super) async fn update_ui_preferences(
    State(state): State<ControlApiState>,
    payload: Result<Json<UpdateUiPreferencesRequest>, JsonRejection>,
) -> Result<Json<UiPreferencesView>, ApiError> {
    let Json(request) = control_json(payload, "界面语言")?;
    state
        .ui_preferences
        .set_language(request.language)
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn saved_language_survives_reload() {
        let directory =
            std::env::temp_dir().join(format!("arbitern-ui-preferences-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let _ = fs::remove_file(directory.join(FILE_NAME));
        let preferences = UiPreferences::load(&directory, false).unwrap();
        assert!(!preferences.chosen().await);
        preferences.set_language(UiLanguage::En).await.unwrap();
        let reloaded = UiPreferences::load(&directory, false).unwrap();
        assert_eq!(reloaded.view().await.language, Some(UiLanguage::En));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn environment_aliases_parse() {
        assert_eq!(UiLanguage::parse(" EN "), Some(UiLanguage::En));
        assert_eq!(UiLanguage::parse("zh-CN"), Some(UiLanguage::ZhCn));
        assert_eq!(UiLanguage::parse("fr"), None);
    }
}
