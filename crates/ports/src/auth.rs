//! 控制台认证的出站契约，涵盖 TOTP 注册、登录、会话验证及注销。
//! 调用方传入验证码、连接来源、会话和 CSRF 凭证，并取得验证结果或失败原因。
//! 上游访问控制、HTTP 响应、密钥和会话存储由调用方或具体实现负责。

use anyhow::Result;
use std::net::IpAddr;

#[async_trait::async_trait]
pub trait AuthPort: Send + Sync {
    fn standalone(&self) -> bool;

    async fn totp_enabled(&self) -> bool;

    async fn begin_totp_setup(&self) -> std::result::Result<(String, String), AuthFailure> {
        self.begin_totp_enrollment(None, std::net::Ipv4Addr::LOCALHOST.into())
            .await
    }

    async fn begin_totp_enrollment(
        &self,
        setup_code: Option<&str>,
        peer: IpAddr,
    ) -> std::result::Result<(String, String), AuthFailure>;

    async fn confirm_totp_enrollment(
        &self,
        code: &str,
        setup_code: Option<&str>,
        peer: IpAddr,
    ) -> std::result::Result<Option<LoginSession>, AuthFailure>;

    async fn login(
        &self,
        code: &str,
        peer: IpAddr,
    ) -> std::result::Result<LoginSession, AuthFailure>;

    async fn logout(&self, token: &str) -> Result<()>;

    async fn disable_totp(&self) -> std::result::Result<bool, AuthFailure>;

    async fn authenticate(
        &self,
        token: &str,
        csrf: Option<&str>,
        method: &str,
    ) -> std::result::Result<AuthenticatedSession, AuthFailure>;
}

#[derive(Debug, Clone)]
pub struct LoginSession {
    pub session_token: String,
    pub csrf_token: String,
}

#[derive(Debug, Clone)]
pub struct AuthenticatedSession {
    pub actor: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthFailure {
    SetupRequired,
    AlreadyInitialized,
    InvalidTotpCode,
    InvalidSession,
    InvalidCsrf,
    NoPendingTotp,
    InvalidSetupCode,
    TooManyAttempts,
    TotpRequired,
    Storage,
}
