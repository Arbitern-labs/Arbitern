//! 操作者明确触发的全账户清仓执行用例。
//!
//! 输入为已停止策略后的精确账户产品、完整订单目录、权威快照和 WS 盘口；先撤销交易所当前挂单，
//! 再复用只减仓计划与执行器清仓，输出完成数量及不可成交零头。本次未知订单保留原 ID，
//! 每次新单前后都核对账户事实；临时查询错误在原步骤退避，永久查询错误直接报告，提交超时仅确认原单。
//! 不读取历史未决 Intent；新单 ID 复用调用方的执行 ID 生成器，全部成功后的清库由外层负责。
//! 凭据、产品装配、UI 与全局任务启停不属于本模块。

use crate::{
    ASTRO_ORDER_CHECK_DELAY, AccountMirror, ExecutionLeg, HedgingLegRole, LedgerService,
    LegExecutionResult, LegPlanDecision, LegPlanningInput, PositionConvergenceExecutor, plan_leg,
};
use arb_domain::{
    AccountPosition, AccountSnapshot, AccountSnapshotRequest, ClientOrderId,
    ExchangeAcknowledgementFact, LedgerEvent, LedgerFact, MarketType, OrderIntentFact,
    OrderLocator, OrderSide, OrderState, OrderStateFact, OrderStatus, PairMarketKind, PositionKey,
    PositionSide,
};
use arb_ports::{
    AccountCleanupMarketPort, AccountDataError, AccountSnapshotPort, OrderExecutionPort,
    OrderPreparationPort, OrderRecoveryPort,
};
use rust_decimal::Decimal;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use thiserror::Error;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(300);
const READ_RETRY_SECONDS: [u64; 6] = [5, 10, 20, 40, 60, 60];
const CLEANUP_STRATEGY: &str = "operator-account-reset";

#[derive(Debug, Error)]
#[error("{0}")]
pub struct AccountCleanupError(pub String);

/// Retries an explicit cleanup's reads/initialization in place, preserving the caller's progress.
/// Each attempt constructs a fresh request/signature. The owning cleanup must select on shutdown.
/// Never wrap order submission: an unknown submission must be queried by its original id.
///
/// # Errors
/// Explicit authentication/invalid-request errors return immediately; read retries are bounded.
pub async fn cleanup_read<T, Request, RequestFuture>(
    stage: &str,
    mut request: Request,
) -> Result<T, AccountCleanupError>
where
    Request: FnMut() -> RequestFuture,
    RequestFuture: std::future::Future<Output = Result<T, AccountDataError>>,
{
    let mut delays = READ_RETRY_SECONDS.into_iter().enumerate();
    loop {
        let error = match timeout(REQUEST_TIMEOUT, request()).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(error)) => error,
            Err(_) => AccountDataError::Transport("请求超时".into()),
        };
        let Some((attempt, seconds)) = delays.next().filter(|_| error.is_retryable_read()) else {
            return Err(AccountCleanupError(format!("{stage}：{error}")));
        };
        tracing::warn!(
            stage,
            attempt = attempt + 1,
            retry_seconds = seconds,
            "cleanup query temporarily unavailable; retrying"
        );
        sleep(Duration::from_secs(seconds)).await;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CleanupDust {
    pub instrument: String,
    pub side: PositionSide,
    pub quantity: Decimal,
}

#[derive(Debug, Default, Clone)]
pub struct AccountCleanupReport {
    pub cancelled_orders: usize,
    pub submitted_orders: usize,
    pub dust: Vec<CleanupDust>,
}

/// Immutable product wiring. Each call is an explicit operator action; this service never starts
/// a recurring strategy or uses a card's allocation as evidence that an exchange account is flat.
pub struct AccountCleanup {
    pub request: AccountSnapshotRequest,
    pub market_type: MarketType,
    pub snapshots: Arc<dyn AccountSnapshotPort>,
    pub preparation: Arc<dyn OrderPreparationPort>,
    pub execution: Arc<dyn OrderExecutionPort>,
    pub recovery: Arc<dyn OrderRecoveryPort>,
    pub markets: Arc<dyn AccountCleanupMarketPort>,
    pub ledger: LedgerService,
    /// Native balance identities of the explicitly retained cash assets.
    pub cash_assets: HashSet<String>,
}

/// Quote cash is retained; arbitrary token balances and commodity tokens are never called cash.
#[must_use]
pub fn cleanup_cash_asset(asset: &str) -> bool {
    matches!(
        asset.to_ascii_uppercase().as_str(),
        "USD"
            | "USDT"
            | "USDC"
            | "USDE"
            | "FDUSD"
            | "DAI"
            | "TUSD"
            | "BUSD"
            | "USD1"
            | "USDD"
            | "EUR"
            | "EURC"
            | "GBP"
            | "JPY"
            | "CHF"
            | "AUD"
            | "CAD"
            | "ARS"
            | "CLP"
            | "COP"
            | "DKK"
            | "GEL"
            | "GHS"
            | "LKR"
            | "MXN"
            | "PLN"
            | "SEK"
            | "UGX"
            | "VND"
            | "XOF"
    )
}

/// Selects exactly one native pair per wallet asset. Locked funds, negative balances and assets
/// without a sellable cash pair prevent a reset; they are not silently dropped by catalog scope.
///
/// # Errors
/// Returns a concrete asset error when the whole wallet cannot be accounted for.
pub fn cleanup_cash_positions<S: std::hash::BuildHasher>(
    snapshot: &AccountSnapshot,
    request: &AccountSnapshotRequest,
    market_type: MarketType,
    preparation: &dyn OrderPreparationPort,
    cash_assets: &HashSet<String, S>,
) -> Result<Vec<AccountPosition>, AccountCleanupError> {
    let mut positions = Vec::new();
    for balance in &snapshot.balances {
        if balance.key.market_type != market_type || balance.total.is_zero() {
            continue;
        }
        if balance.total < Decimal::ZERO {
            return Err(AccountCleanupError(format!(
                "{} 存在借贷或负余额，尚未清理。",
                balance.key.asset
            )));
        }
        if cash_assets.contains(&balance.key.asset) || cleanup_cash_asset(&balance.key.asset) {
            continue;
        }
        let instrument = request
            .instruments
            .iter()
            .find(|instrument| {
                cleanup_cash_asset(&instrument.quote_asset)
                    && preparation
                        .cash_balance_asset(&instrument.key.instrument, &instrument.base_asset)
                        .is_some_and(|asset| asset == balance.key.asset)
            })
            .ok_or_else(|| {
                AccountCleanupError(format!(
                    "{} 有余额但没有可用的现金计价卖出交易对。",
                    balance.key.asset
                ))
            })?;
        if balance.available < balance.total {
            return Err(AccountCleanupError(format!(
                "{} 仍有冻结或不可用余额，尚未清理。",
                balance.key.asset
            )));
        }
        positions.push(AccountPosition {
            key: PositionKey {
                account: snapshot.account.clone(),
                market_type,
                instrument: instrument.key.instrument.clone(),
                side: PositionSide::OneWay,
            },
            net_side: Some(OrderSide::Buy),
            quantity: balance.total,
            entry_price: None,
            liquidation_price: None,
            leverage: None,
            risk_metrics: Vec::new(),
            source_version: balance.source_version,
            observed_at_ns: snapshot.observed_at_ns,
            source: snapshot.source.clone(),
        });
    }
    Ok(positions)
}

impl AccountCleanup {
    /// Cancels current exchange orders and closes authority-confirmed positions. Historical local
    /// pending records do not block this explicit reset; current-run unknown orders still must settle.
    ///
    /// # Errors
    /// Returns an actionable failure; already-completed reductions are not rolled back or repeated.
    pub async fn run(
        &self,
        catalog_instruments: &[String],
        next_client_id: impl FnMut() -> Result<ClientOrderId, AccountCleanupError> + Send,
        shutdown: &CancellationToken,
    ) -> Result<AccountCleanupReport, AccountCleanupError> {
        let operation = self.run_inner(catalog_instruments, next_client_id);
        tokio::select! {
            () = shutdown.cancelled() => Err(AccountCleanupError("清理已中断；再次重置会重新读取交易所挂单与仓位。".into())),
            result = operation => result,
        }
    }

    #[allow(clippy::too_many_lines)] // Sequential exchange cancellation and reduction are one operation.
    async fn run_inner(
        &self,
        catalog_instruments: &[String],
        mut next_client_id: impl FnMut() -> Result<ClientOrderId, AccountCleanupError> + Send,
    ) -> Result<AccountCleanupReport, AccountCleanupError> {
        let mut report = AccountCleanupReport::default();
        let open = cleanup_read("全量未完成订单查询", || async {
            self.recovery
                .list_open_orders(catalog_instruments)
                .await
                .map_err(Into::into)
        })
        .await?;
        for locator in open {
            self.check_locator(&locator)?;
            let state = match timeout(REQUEST_TIMEOUT, self.recovery.cancel_order(&locator)).await {
                Ok(Ok(state)) if terminal_for(&locator, &state) => state,
                Ok(Err(error)) => {
                    let error = AccountDataError::from(error);
                    if !error.is_retryable_read() {
                        return Err(cleanup_error(error));
                    }
                    self.wait_terminal(&locator).await?
                }
                // A lost cancellation response is resolved against the same original order.
                _ => self.wait_terminal(&locator).await?,
            };
            debug_assert!(terminal_for(&locator, &state));
            report.cancelled_orders += 1;
        }
        // An explicit reset starts from current exchange orders and positions. Historical local
        // intents (including invalid IDs) do not participate; the application clears them only
        // after every product succeeds. Unknown submissions made below remain bound to this run.
        let mut dust_keys = HashSet::new();
        let mut ceilings = HashMap::<PositionKey, Decimal>::new();
        loop {
            let positions = self.positions().await?;
            for position in &positions {
                if ceilings
                    .get(&position.key)
                    .is_some_and(|ceiling| position.quantity > *ceiling)
                {
                    return Err(AccountCleanupError(format!(
                        "{} 仓位在确认减仓后回升，停止清理，请确认账户变化后重试。",
                        position.key.instrument
                    )));
                }
            }
            let Some(position) = positions
                .into_iter()
                .find(|position| !dust_keys.contains(&position.key))
            else {
                self.verify_no_open_orders(catalog_instruments).await?;
                return Ok(report);
            };
            let client_order_id = next_client_id()?;
            let (metadata, quote) = cleanup_read("清仓规则与盘口查询", || {
                self.markets.closing_market(&position.key)
            })
            .await?;
            let role = if position.key.side == PositionSide::Short
                || position.key.side == PositionSide::OneWay
                    && position.net_side == Some(OrderSide::Sell)
            {
                HedgingLegRole::Short
            } else {
                HedgingLegRole::Long
            };
            let decision = plan_leg(LegPlanningInput {
                role,
                actual: position.clone(),
                target_quantity: Decimal::ZERO,
                max_order_quantity: metadata
                    .max_market_quantity
                    .filter(|quantity| *quantity > Decimal::ZERO),
                slippage_ticks: crate::DEFAULT_SLIPPAGE_TICKS,
                quote,
                metadata: &metadata,
                client_order_id,
                close_only: true,
                now_ns: crate::strategy_positions::timestamp_ns(),
            });
            let plan = match decision {
                LegPlanDecision::Ready(plan) => plan,
                LegPlanDecision::Noop => {
                    dust_keys.insert(position.key.clone());
                    ceilings.insert(position.key.clone(), position.quantity);
                    report.dust.push(CleanupDust {
                        instrument: position.key.instrument,
                        side: position.key.side,
                        quantity: position.quantity,
                    });
                    continue;
                }
                LegPlanDecision::Blocked(reason) => return Err(cleanup_error(reason)),
            };
            if let Some(reason) = self
                .preparation
                .instrument_execution_block(&plan.order.instrument)
            {
                return Err(AccountCleanupError(reason.into()));
            }
            let order = plan.order.clone();
            let locator = OrderLocator {
                venue: order.venue,
                market_type: order.market_type,
                instrument: order.instrument.clone(),
                venue_order_id: None,
                client_order_id: order.client_order_id.clone(),
            };
            self.record(
                LedgerFact::OrderIntent(OrderIntentFact {
                    order_type: plan.order.order_type,
                    quote_quantity: plan.order.quote_quantity,
                    account: self.request.account.clone(),
                    intent_id: order.client_order_id.to_string(),
                    strategy_id: Some(CLEANUP_STRATEGY.into()),
                    ownership: None,
                    market_type: order.market_type,
                    instrument: order.instrument.clone(),
                    side: order.side,
                    position_side: order.position_side,
                    quantity: order.quantity,
                    limit_price: order.limit_price,
                    time_in_force: order.time_in_force,
                    reduce_only: order.reduce_only,
                    client_order_id: order.client_order_id.clone(),
                }),
                "intent",
            )
            .await?;
            // This isolated mirror provides the same preflight/submit contract as strategy repair.
            // Only authoritative snapshots below decide whether another reduction is permissible.
            let (sender, _receiver) = tokio::sync::mpsc::channel(1);
            let mirror = AccountMirror::new(sender);
            let result = timeout(
                REQUEST_TIMEOUT,
                PositionConvergenceExecutor::new(&mirror).execute_single(ExecutionLeg {
                    decision: LegPlanDecision::Ready(plan),
                    leverage: None,
                    preparation: self.preparation.as_ref(),
                    execution: self.execution.as_ref(),
                }),
            )
            .await
            .unwrap_or_else(|_| {
                LegExecutionResult::SubmitFailed(arb_ports::OrderExecutionError::Indeterminate {
                    client_order_id: order.client_order_id.to_string(),
                    detail: "清仓提交超时；仅查询原单".into(),
                })
            });
            report.submitted_orders += 1;
            let state = match result {
                LegExecutionResult::Submitted(ack) => {
                    if ack.venue != order.venue
                        || ack.client_order_id != order.client_order_id
                        || ack.market_type != order.market_type
                        || ack.instrument != order.instrument
                        || ack.immediately_filled < Decimal::ZERO
                        || ack.immediately_filled > order.quantity
                    {
                        return Err(AccountCleanupError(
                            "清仓回报订单身份不匹配，保留原单。".into(),
                        ));
                    }
                    self.record(
                        LedgerFact::ExchangeAcknowledgement(ExchangeAcknowledgementFact {
                            account: self.request.account.clone(),
                            acknowledgement: ack.clone(),
                        }),
                        "ack",
                    )
                    .await?;
                    let locator = OrderLocator {
                        venue_order_id: Some(ack.venue_order_id.clone()),
                        ..locator
                    };
                    if ack.immediately_filled == order.quantity {
                        OrderState {
                            locator,
                            venue_order_id: Some(ack.venue_order_id),
                            status: OrderStatus::Filled,
                            requested_quantity: order.quantity,
                            filled_quantity: order.quantity,
                            average_fill_price: None,
                            source_version: None,
                            observed_at_ns: crate::strategy_positions::timestamp_ns(),
                        }
                    } else {
                        self.wait_terminal(&locator).await?
                    }
                }
                LegExecutionResult::SubmitFailed(
                    error @ (arb_ports::OrderExecutionError::InvalidOrder(_)
                    | arb_ports::OrderExecutionError::Authentication(_)
                    | arb_ports::OrderExecutionError::UnsupportedMarket { .. }),
                )
                | LegExecutionResult::PreparationFailed(error) => {
                    self.record_state(rejected_order(locator, order.quantity))
                        .await?;
                    return Err(cleanup_error(error));
                }
                LegExecutionResult::SubmitFailed(_) => self.wait_terminal(&locator).await?,
                other => {
                    self.record_state(rejected_order(locator, order.quantity))
                        .await?;
                    return Err(AccountCleanupError(format!("清仓未提交：{other:?}")));
                }
            };
            if state.filled_quantity < Decimal::ZERO || state.filled_quantity > order.quantity {
                return Err(AccountCleanupError(
                    "清仓回报成交量无效；保留原单等待核验。".into(),
                ));
            }
            self.record_state(state.clone()).await?;
            if state.filled_quantity <= Decimal::ZERO {
                return Err(AccountCleanupError(format!(
                    "{} 本次 IOC 未成交，请重试。",
                    order.instrument
                )));
            }
            let expected = (position.quantity - state.filled_quantity).max(Decimal::ZERO);
            self.wait_position(&position.key, expected).await?;
            ceilings.insert(position.key, expected);
        }
    }

    async fn verify_no_open_orders(
        &self,
        instruments: &[String],
    ) -> Result<(), AccountCleanupError> {
        let orders = cleanup_read("最终订单核验", || async {
            self.recovery
                .list_open_orders(instruments)
                .await
                .map_err(Into::into)
        })
        .await?;
        if !orders.is_empty() {
            return Err(AccountCleanupError("仍有未完成订单，不能重置。".into()));
        }
        Ok(())
    }

    fn check_locator(&self, locator: &OrderLocator) -> Result<(), AccountCleanupError> {
        if locator.venue != self.request.account.venue || locator.market_type != self.market_type {
            return Err(AccountCleanupError(
                "交易所返回了其他账户产品的订单。".into(),
            ));
        }
        Ok(())
    }

    async fn positions(&self) -> Result<Vec<AccountPosition>, AccountCleanupError> {
        if PairMarketKind::from_market_type(self.market_type) == PairMarketKind::Contract {
            let instruments = cleanup_read("全量仓位查询", || {
                self.snapshots.position_instruments()
            })
            .await?;
            if let Some(unknown) = instruments.iter().find(|instrument| {
                !self
                    .request
                    .instruments
                    .iter()
                    .any(|item| item.key.instrument == **instrument)
            }) {
                return Err(AccountCleanupError(format!(
                    "发现本次清理范围外的仓位 {unknown}，请重试刷新范围。"
                )));
            }
        }
        let snapshot = cleanup_read("清理仓位快照", || {
            self.snapshots.fetch_snapshot(&self.request)
        })
        .await?;
        if snapshot.account != self.request.account {
            return Err(AccountCleanupError("清理仓位快照的账户不匹配。".into()));
        }
        if PairMarketKind::from_market_type(self.market_type) == PairMarketKind::Contract {
            if self
                .request
                .instruments
                .iter()
                .any(|instrument| !snapshot.covered_positions.contains(&instrument.key))
            {
                return Err(AccountCleanupError("清理快照未覆盖全部请求仓位。".into()));
            }
            if snapshot.positions.iter().any(|position| {
                position.key.account != self.request.account
                    || position.key.market_type != self.market_type
                    || position.quantity < Decimal::ZERO
            }) {
                return Err(AccountCleanupError("清理快照仓位身份或数量无效。".into()));
            }
            Ok(snapshot
                .positions
                .into_iter()
                .filter(|position| position.quantity > Decimal::ZERO)
                .collect())
        } else {
            if !snapshot.covered_balance_markets.contains(&self.market_type) {
                return Err(AccountCleanupError("清理快照未确认完整余额范围。".into()));
            }
            cleanup_cash_positions(
                &snapshot,
                &self.request,
                self.market_type,
                self.preparation.as_ref(),
                &self.cash_assets,
            )
        }
    }

    async fn wait_position(
        &self,
        key: &PositionKey,
        expected: Decimal,
    ) -> Result<(), AccountCleanupError> {
        let deadline = Instant::now() + CONFIRM_TIMEOUT;
        loop {
            let quantity = self
                .positions()
                .await?
                .into_iter()
                .find(|position| &position.key == key)
                .map_or(Decimal::ZERO, |position| position.quantity);
            if quantity <= expected {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(AccountCleanupError(format!(
                    "{} 已有成交，但账户仓位尚未确认变化；未继续下单。",
                    key.instrument
                )));
            }
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn wait_terminal(
        &self,
        locator: &OrderLocator,
    ) -> Result<OrderState, AccountCleanupError> {
        timeout(CONFIRM_TIMEOUT, async {
            loop {
                sleep(ASTRO_ORDER_CHECK_DELAY).await;
                let state = cleanup_read("原单终态查询", || async {
                    self.recovery.query_order(locator).await.map_err(Into::into)
                })
                .await
                .map_err(|error| {
                    AccountCleanupError(format!(
                        "{} 原单 {} 查询失败：{error}；保留原单，未继续下单。",
                        locator.instrument, locator.client_order_id
                    ))
                })?;
                if terminal_for(locator, &state) {
                    return Ok(state);
                }
                if identity_matches(locator, &state) {
                    match timeout(REQUEST_TIMEOUT, self.recovery.cancel_order(locator)).await {
                        Ok(Ok(cancelled)) if terminal_for(locator, &cancelled) => {
                            return Ok(cancelled);
                        }
                        Ok(Err(error)) => {
                            let error = AccountDataError::from(error);
                            if !error.is_retryable_read() {
                                return Err(cleanup_error(error));
                            }
                        }
                        _ => {}
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            AccountCleanupError(format!(
                "{} 原单仍未确认终态；保留 ID，重试不会换单重发。",
                locator.instrument
            ))
        })?
    }

    async fn record_state(&self, state: OrderState) -> Result<(), AccountCleanupError> {
        self.record(
            LedgerFact::OrderState(OrderStateFact::from_recovery(
                self.request.account.clone(),
                state,
            )),
            "state",
        )
        .await
    }

    async fn record(&self, fact: LedgerFact, kind: &str) -> Result<(), AccountCleanupError> {
        let now = crate::strategy_positions::timestamp_ns();
        let client = fact.client_order_id().unwrap_or("external");
        self.ledger
            .record(LedgerEvent {
                event_id: format!(
                    "reset:{kind}:{}:{}:{client}:{now}",
                    self.request.account.venue.as_str(),
                    self.request.account.account_id
                ),
                occurred_at_ns: now,
                recorded_at_ns: now,
                source: CLEANUP_STRATEGY.into(),
                fact,
            })
            .await
            .map_err(cleanup_error)?;
        Ok(())
    }
}

fn rejected_order(locator: OrderLocator, quantity: Decimal) -> OrderState {
    OrderState {
        locator,
        venue_order_id: None,
        status: OrderStatus::Rejected,
        requested_quantity: quantity,
        filled_quantity: Decimal::ZERO,
        average_fill_price: None,
        source_version: None,
        observed_at_ns: crate::strategy_positions::timestamp_ns(),
    }
}

fn terminal_for(expected: &OrderLocator, state: &OrderState) -> bool {
    identity_matches(expected, state) && state.status.is_terminal()
}

fn identity_matches(expected: &OrderLocator, state: &OrderState) -> bool {
    expected.venue == state.locator.venue
        && expected.market_type == state.locator.market_type
        && expected.instrument == state.locator.instrument
        && expected.client_order_id == state.locator.client_order_id
        && expected.venue_order_id.as_ref().is_none_or(|id| {
            state
                .venue_order_id
                .as_ref()
                .or(state.locator.venue_order_id.as_ref())
                == Some(id)
        })
}

fn cleanup_error(error: impl std::fmt::Display) -> AccountCleanupError {
    AccountCleanupError(error.to_string())
}
