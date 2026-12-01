//! 公共资金费率报价查询契约。
//!
//! 输入统一订阅与目标时间，输出目标附近的资金费率和标记价格；具体交易所查询、超时和
//! 资源生命周期由实现方负责。本模块不决定资金费估算、重试策略或卡片持久化。

use arb_domain::{FundingRateQuote, Subscription};
use async_trait::async_trait;

/// Reads a public funding-rate quote near a target timestamp without owning a market pipeline.
#[async_trait]
pub trait FundingQuotePort: Send + Sync {
    async fn fetch_funding_quote(
        &self,
        subscription: &Subscription,
        target_ns: i64,
    ) -> anyhow::Result<Option<FundingRateQuote>>;
}
