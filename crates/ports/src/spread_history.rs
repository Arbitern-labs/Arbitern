//! 双腿可执行价差历史的持久化端口。
//!
//! 输入是 owner 映射、通过 TTL 门禁的双腿样本及有界查询，输出聚合桶、关键点和清理计数；
//! 行情订阅、关键点判定、HTTP 协议与具体数据库表结构不属于本模块。

use arb_domain::{SpreadHistory, SpreadHistoryOwner, SpreadHistoryQuery, SpreadHistorySample};
use async_trait::async_trait;
use thiserror::Error;

#[async_trait]
pub trait SpreadHistoryPort: Send + Sync {
    /// 保存 owner 到组合的映射。旧映射保留，使资源删除后历史仍然存在。
    async fn register_owners(
        &self,
        owners: Vec<SpreadHistoryOwner>,
    ) -> Result<(), SpreadHistoryError>;

    /// 用一个存储事务更新一批样本所在的双方向基础桶，并写入其中的阈值越线关键点。
    async fn record_samples(
        &self,
        samples: Vec<SpreadHistorySample>,
    ) -> Result<(), SpreadHistoryError>;

    async fn record_sample(&self, sample: SpreadHistorySample) -> Result<(), SpreadHistoryError> {
        self.record_samples(vec![sample]).await
    }

    /// 按请求的当前 A/B 身份筛选 owner 映射；恰好反向的旧样本由适配器归一化后返回。
    async fn query(&self, query: SpreadHistoryQuery) -> Result<SpreadHistory, SpreadHistoryError>;

    /// 删除早于给定时间的桶和关键点；owner/组合定义保留用于后续继续记录。
    async fn prune_before(&self, cutoff_ns: i64) -> Result<u64, SpreadHistoryError>;

    /// 用户明确触发的全量历史清理；返回删除的桶与关键点总数。
    async fn clear(&self) -> Result<u64, SpreadHistoryError>;
}

#[derive(Debug, Error)]
pub enum SpreadHistoryError {
    #[error("invalid spread-history request: {0}")]
    InvalidRequest(String),
    #[error("spread-history storage error: {0}")]
    Storage(String),
    #[error("spread-history contains invalid persisted data: {0}")]
    CorruptData(String),
}
