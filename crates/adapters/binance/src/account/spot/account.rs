//! Binance Spot 账户同步适配器。
//!
//! 本模块实现账户运行时所需的两个端口：
//!
//! - [`AccountSnapshotPort`] 通过 Binance 签名接口 `GET /api/v3/account` 读取权威账户快照。
//! - [`AccountEventStreamPort`] 从 Binance 现货签名 WebSocket API 用户数据订阅中接收增量更新，
//!   归一化后转发给账户引擎。
//!
//! 本适配器只接受 [`MarketType::Spot`] 标的。协议签名、线格式解析和 WebSocket 会话处理保留在
//! `shared` 与账户共享模块中；本模块只负责产品校验、端点选择和统一领域快照的组装。断线重连由账户
//! 监督器统一负责，因此每次调用 [`AccountEventStreamPort::run_private_stream`] 只代表一条
//! WebSocket 会话。

use crate::account::shared::account_stream::run_binance_spot_private_stream;
use crate::shared::private::{
    BinanceCredentials, build_client, parse_cash, signed_get, unix_nanos, validate_account_request,
};
use arb_domain::{AccountSnapshot, AccountSnapshotRequest, MarketType};
use arb_ports::{AccountDataError, AccountEventSink, AccountEventStreamPort, AccountSnapshotPort};
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Binance 现货账户快照端口和私有数据流端口的统一实现。
///
/// 克隆实例共享不可变的凭据值和 Reqwest 连接池。本类型不保存可变的私有流会话状态；每次启动
/// 私有流都会创建一条彼此隔离的 WebSocket 会话。
#[derive(Clone)]
pub struct BinanceSpotAccountAdapter {
    /// 用于请求签名 REST 快照、内部带连接池的 HTTP 客户端。
    client: reqwest::Client,
    /// REST 与 WebSocket API 请求共用的 API Key 和 Secret。
    credentials: BinanceCredentials,
    /// Binance 签名 REST 请求允许的最大服务端与客户端时间偏差，单位为毫秒。
    recv_window_ms: u64,
}

impl BinanceSpotAccountAdapter {
    /// 创建一个 REST 接收窗口为 5 秒的 Binance 现货账户适配器。
    ///
    /// 构造过程不访问网络，也不发起认证；只有拉取快照或启动私有流时，Binance 才会校验凭据。
    ///
    /// # 错误
    ///
    /// HTTP 客户端创建失败时返回认证或配置错误。
    #[expect(
        clippy::missing_errors_doc,
        reason = "错误章节使用中文标题，Clippy 只能识别英文固定标题"
    )]
    pub fn new(credentials: BinanceCredentials) -> Result<Self, AccountDataError> {
        let client = build_client().map_err(AccountDataError::Authentication)?;
        Ok(Self {
            client,
            credentials,
            recv_window_ms: 5_000,
        })
    }
}

// 实现账户快照查询端口。
#[async_trait]
impl AccountSnapshotPort for BinanceSpotAccountAdapter {
    /// 拉取完整现货余额快照，并为每个请求的交易对推导持仓。
    ///
    /// `parse_cash` 会归一化接口返回的全部资产余额，并将每个请求标的的基础资产余额投影为单向
    /// 持仓。因此，即使某个标的推导出的数量为零，`covered_positions` 仍会包含该标的；同时，
    /// `covered_balance_markets` 声明本次结果可完整替换现货余额集合。
    async fn fetch_snapshot(
        &self,
        request: &AccountSnapshotRequest,
    ) -> Result<AccountSnapshot, AccountDataError> {
        // 在执行任何认证网络请求前拒绝错误的交易所或非现货标的。
        validate_account_request(request, |market| market == MarketType::Spot)?;

        // 公共请求辅助函数负责添加时间戳、接收窗口、HMAC 签名和 API Key 请求头，并将 Binance
        // 错误响应统一转换为 AccountDataError。
        let value = signed_get(
            &self.client,
            &self.credentials,
            "https://api.binance.com",
            "/api/v3/account",
            self.recv_window_ms,
        )
        .await?;

        // 同一原子快照内的所有事实共用一个本地观测时间；若响应包含交易所 updateTime，解析器会
        // 将其另存为 source_version。
        let observed_at_ns = unix_nanos().map_err(AccountDataError::Transport)?;
        let mut positions = Vec::new();
        let mut balances = Vec::new();

        // 解析严格留在协议边界：文本格式的十进制数量会先完成校验并转换为精确的 Decimal 领域值，
        // 然后才能离开适配器。
        parse_cash(
            &value,
            request,
            MarketType::Spot,
            "REST /api/v3/account",
            observed_at_ns,
            &mut positions,
            &mut balances,
        )?;

        Ok(AccountSnapshot {
            account: request.account.clone(),
            // 成功的 `/api/v3/account` 响应对全部请求现货标的都具有权威性，包括余额为零、因而未
            // 出现在非零余额中的标的。
            covered_positions: request
                .instruments
                .iter()
                .map(|instrument| instrument.key.clone())
                .collect(),
            // 该端点返回账户的完整资产列表，因此账户收敛可以替换整个现货余额集合，而不是只合并
            // 返回的非零记录。
            covered_balance_markets: vec![MarketType::Spot],
            positions,
            balances,
            risks: arb_domain::account_risks(
                &request.account,
                [MarketType::Spot],
                None,
                observed_at_ns,
                "Binance signed REST account snapshot",
            ),
            observed_at_ns,
            source: "Binance signed REST account snapshot".into(),
        })
    }
}

// 实现账户私有事件流端口。
#[async_trait]
impl AccountEventStreamPort for BinanceSpotAccountAdapter {
    /// 运行一条经过认证的现货用户数据 WebSocket 会话，直到收到关闭信号或发生错误。
    ///
    /// 公共会话实现负责签名 `userDataStream.subscribe.signature` 请求，将余额、订单和成交事件
    /// 归一化为账户领域事件并发送至 `sink`。传输或协议错误会返回给账户监督器，由它负责
    /// 带退避的重连。
    async fn run_private_stream(
        &self,
        request: AccountSnapshotRequest,
        sink: Arc<dyn AccountEventSink>,
        shutdown: CancellationToken,
    ) -> Result<(), AccountDataError> {
        // 防止无效产品请求打开 WebSocket，也避免凭据被发送到本适配器声明的现货边界之外。
        validate_account_request(&request, |market| market == MarketType::Spot)?;
        run_binance_spot_private_stream(&self.credentials, request, sink, shutdown).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{AccountInstrument, AccountInstrumentKey, AccountScope, Venue};

    #[test]
    fn rejects_cross_margin_market() {
        // 不同产品适配器必须保持隔离：即使 Binance 现货与全仓杠杆共享现金类线协议字段，全仓杠杆
        // 请求也不能进入现货端点。
        let request = AccountSnapshotRequest {
            account: AccountScope {
                venue: Venue::Binance,
                account_id: "main".into(),
            },
            instruments: vec![AccountInstrument {
                key: AccountInstrumentKey {
                    market_type: MarketType::CrossMargin,
                    instrument: "BTCUSDT".into(),
                },
                base_asset: "BTC".into(),
                quote_asset: "USDT".into(),
                settle_asset: None,
            }],
        };
        assert!(matches!(
            validate_account_request(&request, |market| market == MarketType::Spot),
            Err(AccountDataError::InvalidRequest(_))
        ));
    }
}
