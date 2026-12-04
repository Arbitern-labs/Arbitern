//! 全账户清理用例的应用装配与执行。
//!
//! 停止下单与账户任务，发现交易所当前清理范围，交由 Engine 只减仓清理，随后通知进程重启。
//! HTTP 校验、交易所协议和停机后的清库由各自的入口、Adapter 和 Application 负责。

use crate::{
    account_verifier::AccountVerifier,
    trading_reset::{FACTORY_PHASE, TradingReset, disable_strategies},
};
use anyhow::{Context, Result, bail};
use arb_domain::{
    AccountInstrument, AccountInstrumentKey, AccountScope, AccountSnapshotRequest, ExecutionQuote,
    InstrumentMetadata, MarketChannel, PairCatalogEntry, PairId, PairMarketKind, PositionKey,
    ReferenceData, Subscription,
};
use arb_engine_core::{
    AccountCleanup, AccountCleanupReport, MarketStore, cleanup_cash_asset, cleanup_read,
};
use arb_ports::{AccountCleanupMarketPort, AccountDataError, AccountPipelineFactory};
use arb_ports::{
    account_repository::RuntimeAccount,
    trading_reset::{ResetProductResult, ResetRestart, ResetStatus},
};
use async_trait::async_trait;
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub(crate) struct TradingResetCleanup {
    pub(crate) trading_reset: Arc<TradingReset>,
    pub(crate) hedging_runtime: Arc<arb_engine_core::hedging_runtime::HedgingRuntime>,
    pub(crate) control_state: Arc<dyn arb_ports::ControlStatePort>,
    pub(crate) accounts: Arc<dyn arb_ports::AccountRepositoryPort>,
    pub(crate) account_runtimes: Arc<arb_engine_core::AccountRuntimeManager>,
    pub(crate) pair_catalog: Arc<arb_engine_core::PairCatalogStore>,
    pub(crate) market_pipelines: Arc<crate::market_pipeline_runtime::MarketPipelineManager>,
    pub(crate) subscriptions: Arc<dyn arb_ports::SubscriptionCoordinator>,
    pub(crate) tick_store: Arc<arb_engine_core::TickStore>,
    pub(crate) ledger: arb_engine_core::LedgerService,
    pub(crate) shutdown: CancellationToken,
    pub(crate) task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl TradingResetCleanup {
    pub(crate) async fn join(&self) -> Result<()> {
        if let Some(task) = self.task.lock().await.take() {
            task.await.context("全账户清理任务异常退出")?;
        }
        Ok(())
    }

    pub(crate) async fn start(self: &Arc<Self>) -> Result<ResetStatus> {
        if self.trading_reset.active().await {
            return Ok(self.trading_reset.status().await);
        }
        self.join().await?;
        self.trading_reset
            .save(ResetStatus {
                phase: "running".into(),
                message: "正在停止策略与补仓，随后撤单、平仓。".into(),
                results: Vec::new(),
            })
            .await?;
        let initial = self.trading_reset.status().await;
        let state = Arc::clone(self);
        *self.task.lock().await = Some(tokio::spawn(async move {
            if let Err(error) = run(&state).await
                && let Err(save_error) = state
                    .trading_reset
                    .progress(
                        "failed",
                        arb_engine_core::account_runtime_error(&error.to_string()),
                    )
                    .await
            {
                tracing::error!(%save_error, "failed to save account reset result");
            }
        }));
        Ok(initial)
    }

    pub(crate) async fn factory_reset(&self) -> Result<Option<ResetStatus>> {
        if self.trading_reset.active().await {
            return Ok(None);
        }
        self.hedging_runtime.pause_for_reset().await;
        self.trading_reset
            .progress(
                FACTORY_PHASE,
                "正在初始化：停止后台任务并重启，启动时清空全部设置与数据。",
            )
            .await?;
        let status = self.trading_reset.status().await;
        self.trading_reset.request_restart(ResetRestart::Factory);
        Ok(Some(status))
    }
}

async fn run(state: &TradingResetCleanup) -> Result<()> {
    // Phase 1: stop all order producers and persist disabled strategy configurations before I/O.
    state.hedging_runtime.pause_for_reset().await;
    disable_strategies(state.control_state.as_ref()).await?;
    let accounts = state.accounts.runtime_accounts().await?;
    let views = state.accounts.list().await;
    for account in &accounts {
        state.account_runtimes.stop(&account.id).await?;
    }
    // Phase 2: reductions are sequential so wallet aliases observe prior product's authoritative result.
    let mut failed = false;
    for account in accounts {
        let view = views
            .iter()
            .find(|view| view.id == account.id)
            .context("账户清理范围已变化")?;
        let mut products = view.available_markets.clone();
        products.sort_by_key(|market| {
            PairMarketKind::from_market_type(*market) != PairMarketKind::Contract
        });
        if products.is_empty() {
            bail!("{} 未发现可核验产品，请先刷新账户能力。", view.alias);
        }
        for market in products {
            let route = account
                .account
                .route_with_profile(market, account.wallet_profile);
            state
                .trading_reset
                .progress(
                    "running",
                    format!("正在清理 {} / {}", view.alias, market.as_str()),
                )
                .await?;
            let result = cleanup_product(state, &route).await;
            let (succeeded, message) = match result {
                Ok(report) => (
                    true,
                    format!(
                        "撤单 {}，清仓订单 {}{}",
                        report.cancelled_orders,
                        report.submitted_orders,
                        if report.dust.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "；交易所最小单位以下零头：{}",
                                report
                                    .dust
                                    .iter()
                                    .map(|dust| format!("{} {}", dust.instrument, dust.quantity))
                                    .collect::<Vec<_>>()
                                    .join("、")
                            )
                        }
                    ),
                ),
                Err(error) => {
                    failed = true;
                    (
                        false,
                        arb_engine_core::account_runtime_error(&error.to_string()),
                    )
                }
            };
            let mut status = state.trading_reset.status().await;
            status.results.push(ResetProductResult {
                account: view.alias.clone(),
                market: market.as_str().into(),
                message,
                succeeded,
            });
            state.trading_reset.save(status).await?;
        }
    }
    if failed {
        bail!("部分账户产品尚未清理完成；未清空状态，策略保持停用。请处理列出的失败后重试。");
    }
    // Phase 3: Application owns final writer joins, database reset and fresh process execution.
    state
        .trading_reset
        .progress(
            "restarting",
            "交易所清理完成，正在停止后台写入并重置运行状态。",
        )
        .await?;
    state.trading_reset.request_restart(ResetRestart::Trading);
    Ok(())
}

fn instrument(entry: &PairCatalogEntry) -> AccountInstrument {
    AccountInstrument {
        key: AccountInstrumentKey {
            market_type: entry.market_type,
            instrument: entry.instrument.clone(),
        },
        base_asset: entry.base_asset.clone(),
        quote_asset: entry.quote_asset.clone(),
        settle_asset: None,
    }
}

async fn cleanup_product(
    state: &TradingResetCleanup,
    route: &RuntimeAccount,
) -> Result<AccountCleanupReport> {
    tokio::select! {
        () = state.shutdown.cancelled() => bail!("清理已中断；原单和进度保留。"),
        result = cleanup_product_inner(state, route) => result,
    }
}

#[allow(clippy::too_many_lines)] // Keep product discovery, exact metadata and final port binding in one ordered assembly.
async fn cleanup_product_inner(
    state: &TradingResetCleanup,
    route: &RuntimeAccount,
) -> Result<AccountCleanupReport> {
    let mut entries: Vec<_> = state
        .pair_catalog
        .entries()
        .await
        .1
        .into_iter()
        .filter(|entry| entry.venue == route.venue && entry.market_type == route.market_type)
        .collect();
    if entries.is_empty() {
        bail!("币对目录尚未就绪，无法确认此产品的完整清理范围。");
    }
    entries.sort_by_key(|entry| match entry.quote_asset.as_str() {
        "USDT" => 0,
        "USDC" => 1,
        "USD" => 2,
        _ => 3,
    });
    let catalog: Vec<_> = entries
        .iter()
        .map(|entry| entry.instrument.clone())
        .collect();
    let metadata_store = Arc::new(MarketStore::new());
    let verifier = AccountVerifier::new(metadata_store.clone());
    let mut probe = cleanup_read("账户初始化", || verifier.build_runtime(route)).await?;
    probe.request.instruments = entries.iter().map(instrument).collect();
    let execution = cleanup_read("原单恢复接口初始化", || {
        verifier.build_order_recovery(route, &[])
    })
    .await?
    .context("此产品尚未提供清理执行接口")?;
    let recovery = execution
        .recovery
        .as_ref()
        .context("此产品尚未提供原单恢复接口")?;
    let open = cleanup_read("清理范围订单查询", || async {
        recovery
            .list_open_orders(&catalog)
            .await
            .map_err(Into::into)
    })
    .await?;
    let mut required: HashSet<_> = open.iter().map(|order| order.instrument.clone()).collect();
    let mut has_derivative_positions = false;
    let mut cash_assets = HashSet::new();
    if PairMarketKind::from_market_type(route.market_type) == PairMarketKind::Contract {
        let positions = cleanup_read("清理范围仓位查询", || {
            probe.ports.snapshot.position_instruments()
        })
        .await?;
        has_derivative_positions = !positions.is_empty();
        required.extend(positions);
    } else {
        for entry in &entries {
            for asset in [&entry.base_asset, &entry.quote_asset] {
                if cleanup_cash_asset(asset)
                    && let Some(native) = execution
                        .preparation
                        .cash_balance_asset(&entry.instrument, asset)
                {
                    cash_assets.insert(native.into_owned());
                }
            }
        }
        let snapshot = cleanup_read("清理范围余额查询", || {
            probe.ports.snapshot.fetch_snapshot(&probe.request)
        })
        .await?;
        if !snapshot
            .covered_balance_markets
            .contains(&route.market_type)
        {
            bail!("账户未返回完整余额范围。");
        }
        for balance in snapshot.balances.iter().filter(|balance| {
            balance.key.market_type == route.market_type && !balance.total.is_zero()
        }) {
            if cash_assets.contains(&balance.key.asset) || cleanup_cash_asset(&balance.key.asset) {
                continue;
            }
            let entry = entries
                .iter()
                .find(|entry| {
                    cleanup_cash_asset(&entry.quote_asset)
                        && execution
                            .preparation
                            .cash_balance_asset(&entry.instrument, &entry.base_asset)
                            .is_some_and(|asset| asset == balance.key.asset)
                })
                .with_context(|| {
                    format!("{} 有余额但没有可用现金计价交易对。", balance.key.asset)
                })?;
            required.insert(entry.instrument.clone());
        }
    }
    for name in &required {
        if !entries.iter().any(|entry| entry.instrument == *name) {
            bail!("交易所持仓或订单 {name} 不在可执行币对目录中。");
        }
    }
    let selected: Vec<_> = entries
        .into_iter()
        .filter(|entry| required.contains(&entry.instrument))
        .collect();
    let mut metadata = Vec::new();
    for entry in &selected {
        metadata.push(
            cleanup_read("交易规则查询", || async {
                state
                    .market_pipelines
                    .fetch_instrument_metadata(&Subscription {
                        venue: entry.venue,
                        market_type: entry.market_type,
                        instrument: entry.instrument.clone(),
                        channel: MarketChannel::BestBidAsk,
                    })
                    .await
                    .map_err(cleanup_metadata_error)
            })
            .await?,
        );
    }
    metadata_store
        .reset(metadata.iter().map(|item| item.pair.clone()).collect())
        .await;
    for item in metadata {
        metadata_store
            .apply(ReferenceData::Instrument(Box::new(item)))
            .await;
    }
    let mut runtime = cleanup_read("清理账户绑定", || verifier.build_runtime(route)).await?;
    // Snapshot identity is supplied by the adapter factory; keep its authoritative account binding.
    runtime.request.instruments = selected.iter().map(instrument).collect();
    // Empty cash wallets still need a product marker for authoritative balance coverage,
    // but no trading rules or quote are needed when there is nothing to close.
    if runtime.request.instruments.is_empty()
        && PairMarketKind::from_market_type(route.market_type) != PairMarketKind::Contract
    {
        runtime.request.instruments = probe.request.instruments.into_iter().take(1).collect();
    }
    let names: Vec<_> = selected
        .iter()
        .map(|entry| entry.instrument.clone())
        .collect();
    let execution = if PairMarketKind::from_market_type(route.market_type)
        == PairMarketKind::Contract
        && !has_derivative_positions
    {
        cleanup_read("清理恢复接口绑定", || {
            verifier.build_order_recovery(route, &names)
        })
        .await?
    } else {
        cleanup_read("清理执行接口初始化", || {
            verifier.build_execution(route, &names)
        })
        .await?
    }
    .context("清理执行接口不可用")?;
    let cleanup = AccountCleanup {
        request: AccountSnapshotRequest {
            account: AccountScope {
                venue: route.venue,
                account_id: route.account_id.clone(),
            },
            instruments: runtime.request.instruments,
        },
        market_type: route.market_type,
        snapshots: runtime.ports.snapshot,
        preparation: execution.preparation,
        execution: execution.execution,
        recovery: execution.recovery.context("清理恢复接口不可用")?,
        markets: Arc::new(CleanupMarkets {
            subscriptions: state.subscriptions.clone(),
            ticks: state.tick_store.clone(),
            metadata: metadata_store,
        }),
        ledger: state.ledger.clone(),
        cash_assets,
    };
    Ok(cleanup
        .run(
            &catalog,
            || {
                crate::runtime_support::execution_client_order_id()
                    .map_err(|error| arb_engine_core::AccountCleanupError(error.to_string()))
            },
            &state.shutdown,
        )
        .await?)
}

// Public market ports preserve their concrete source error so HTTP/transport failures can be
// retried without treating an unsupported instrument or malformed configuration as a network error.
#[allow(clippy::needless_pass_by_value)] // Result::map_err passes the owned boxed source.
fn cleanup_metadata_error(error: anyhow::Error) -> AccountDataError {
    // anyhow's boxed-error wrapper exposes the inner error's source, not the inner error itself.
    let source: &(dyn std::error::Error + 'static) = error
        .downcast_ref::<Box<dyn std::error::Error + Send + Sync>>()
        .map_or_else(|| error.as_ref(), |boxed| boxed.as_ref());
    let mut causes = Some(source);
    while let Some(cause) = causes {
        if cause.is::<tokio::time::error::Elapsed>() {
            return AccountDataError::Transport("交易规则查询超时".into());
        }
        if let Some(request) = cause.downcast_ref::<reqwest::Error>() {
            if let Some(status) = request.status() {
                return AccountDataError::Rejected {
                    status: status.as_u16(),
                    code: "metadata_http".into(),
                    message: "交易规则 HTTP 请求失败".into(),
                };
            }
            if request.is_timeout()
                || request.is_connect()
                || request.is_request()
                || request.is_body()
                || request.is_decode()
            {
                return AccountDataError::Transport("交易规则网络请求失败".into());
            }
        }
        causes = cause.source();
    }
    AccountDataError::InvalidRequest(error.to_string())
}

struct CleanupMarkets {
    subscriptions: Arc<dyn arb_ports::SubscriptionCoordinator>,
    ticks: Arc<arb_engine_core::TickStore>,
    metadata: Arc<MarketStore>,
}

#[async_trait]
impl AccountCleanupMarketPort for CleanupMarkets {
    async fn closing_market(
        &self,
        position: &PositionKey,
    ) -> Result<(InstrumentMetadata, ExecutionQuote), AccountDataError> {
        let entry = PairCatalogEntry::unclassified(
            position.account.venue,
            position.market_type,
            position.instrument.clone(),
        );
        self.subscriptions
            .ensure_bbo(&entry)
            .await
            .map_err(|error| AccountDataError::Transport(error.to_string()))?;
        let pair = format!(
            "{}:{}:{}",
            entry.venue.as_str(),
            entry.market_type.as_str(),
            entry.instrument
        );
        let metadata = self
            .metadata
            .instrument(&pair)
            .await
            .ok_or_else(|| AccountDataError::InvalidRequest("清仓产品规则缺失".into()))?;
        let id = PairId::from_parts(
            entry.venue.as_str(),
            entry.market_type.as_str(),
            &entry.instrument,
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let now = crate::runtime_support::unix_timestamp_ns()
                .map_err(|error| AccountDataError::Transport(error.to_string()))?;
            if let Ok(quote) = self.ticks.fresh_pair_bbo(id, id, now).await {
                let quote = quote.first;
                return Ok((
                    (*metadata).clone(),
                    ExecutionQuote {
                        best_bid: quote.bid_price,
                        best_ask: quote.ask_price,
                        observed_at_ns: quote.received_at_ns,
                        valid_until_ns: quote.valid_until_ns,
                    },
                ));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(AccountDataError::Transport(
                    "等待清仓 WS 买卖盘口超时，请重试。".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

#[cfg(test)]
#[path = "trading_reset_cleanup_tests.rs"]
mod tests;

#[async_trait]
impl arb_ports::trading_reset::TradingResetControl for TradingResetCleanup {
    async fn status(&self) -> ResetStatus {
        self.trading_reset.status().await
    }

    async fn start(self: Arc<Self>) -> Result<ResetStatus> {
        Self::start(&self).await
    }

    async fn factory_reset(&self) -> Result<Option<ResetStatus>> {
        Self::factory_reset(self).await
    }

    async fn lock_mutations(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.trading_reset.writes.lock().await
    }

    async fn active(&self) -> bool {
        self.trading_reset.active().await
    }

    async fn incomplete(&self) -> bool {
        self.trading_reset.incomplete().await
    }
}
