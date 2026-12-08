//! Sentry 错误上报：在 Tokio 运行时启动前初始化，覆盖 panic、ERROR 日志、请求追踪与日志。
//!
//! 默认开启；`ARBITERN_ERROR_REPORTING=off`（或 false/0/no/disabled）关闭前后端上报。
//! DSN 默认内置（arbitern-server 项目），`SENTRY_DSN` 可改用其他 DSN。不发送默认 PII（IP、Cookie、请求头）。
//! 环境名优先读 `SENTRY_ENVIRONMENT`，否则按 `ARBITERN_VERSION` 推断：
//! 未设置/`dev` → development，`-dev.` → dev，`-rc.` → rc，其余 → production。

use std::env;

const DEFAULT_DSN: &str = "https://f9eddcd032c2057b0d549b50fa23d000@o4512564911734784.ingest.us.sentry.io/4512565099102208";

/// 初始化 Sentry 客户端；返回的 guard 必须存活到进程退出，drop 时最多等待 2 秒发送剩余事件。
pub(crate) fn initialize() -> sentry::ClientInitGuard {
    // Sentry 传输层与交易所连接共用 ring 作为 rustls 提供者，须在首次发送前安装。
    let _ = rustls::crypto::ring::default_provider().install_default();
    if !arb_control_api::error_reporting_enabled() {
        return sentry::init(sentry::ClientOptions::new());
    }
    let dsn = env::var("SENTRY_DSN").unwrap_or_else(|_| DEFAULT_DSN.to_owned());
    let version = env::var("ARBITERN_VERSION").unwrap_or_else(|_| "dev".to_owned());
    let environment =
        env::var("SENTRY_ENVIRONMENT").unwrap_or_else(|_| environment_for(&version).to_owned());
    let traces_sample_rate = if environment == "development" {
        1.0
    } else {
        0.1
    };
    let mut options = sentry::ClientOptions::new()
        .release(format!("arbitern@{}", version.trim_start_matches('v')))
        .environment(environment)
        .traces_sample_rate(traces_sample_rate)
        .send_default_pii(false)
        .enable_logs(true);
    // 空值表示关闭上报；无法解析的 DSN 只打印提示，不让错误上报阻止引擎启动。
    match dsn.trim() {
        "" => {}
        value => match value.parse() {
            Ok(parsed) => options.dsn = Some(parsed),
            Err(error) => eprintln!("SENTRY_DSN 无效，错误上报已关闭：{error}"),
        },
    }
    sentry::init(options)
}

fn environment_for(version: &str) -> &'static str {
    if version == "dev" {
        "development"
    } else if version.contains("-dev.") {
        "dev"
    } else if version.contains("-rc.") {
        "rc"
    } else {
        "production"
    }
}

#[cfg(test)]
mod tests {
    use super::environment_for;

    #[test]
    fn environment_follows_release_channel() {
        assert_eq!(environment_for("dev"), "development");
        assert_eq!(environment_for("v1.4.0-dev.18"), "dev");
        assert_eq!(environment_for("v1.3.0-rc.2"), "rc");
        assert_eq!(environment_for("v1.3.0"), "production");
    }
}
