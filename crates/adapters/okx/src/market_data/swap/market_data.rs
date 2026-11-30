//! 运行 OKX Swap 公共 WebSocket 生命周期，并协调同一订阅集合下的 REST 参考数据 poller。
//! 本模块也暴露不触碰实时队列或 Store 的一次性 REST 价格快照、闭合 1m K 线、溢价指数快照与已结算资金费率历史；输入是订阅命令与取消信号，输出有界 `MarketFrame` 队列和状态事件，账户、订单及 Store 消费不在本模块。

use super::{protocol, reference::OkxReferencePoller};
use adapter_polling::websocket::send as send_ws;
use arb_domain::{InstrumentMetadata, KlinePoint, MarketFrame, MarketType, Subscription, Venue};
use arb_ports::{
    AdapterCommand, AdapterState, AdapterStatus, MarketDataAdapter, MarketStoreWriter,
};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use protocol::{Inbound, Operation, parse_message, subscription_request};
use rust_decimal::Decimal;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH}, //？ 这个几个内部的：：分别介绍下。 这个是属于模块？
};
//解释：`::` 是路径分隔符，可以理解为“里面的”。`std::time::Duration` 就是 std 标准库的 time 模块里的 Duration 类型。
//解释：这里用 `{...}` 一次导入 std::time 中的四项：Duration 表示一段时长；Instant 表示适合计算耗时的单调时钟；SystemTime 表示系统现实时间；UNIX_EPOCH 表示 1970-01-01 00:00:00 UTC 这个时间基准。
use thiserror::Error;
use tokio::{
    sync::{mpsc, watch},
    time,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

// OKX 连接参数暂时直接放在 Adapter 内部，后续确实需要动态配置时再提取。
const WS_URL: &str = "wss://ws.okx.com:8443/ws/v5/public";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT_IDLE: Duration = Duration::from_secs(15);
const PONG_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_millis(500);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(30);
const MARKET_QUEUE_CAPACITY: usize = 8192;

pub struct OkxSwapMarketDataAdapter {
    // OKX 专属有界行情队列：允许多个生产点，但只允许一个 Consumer。
    market_tx: mpsc::Sender<MarketFrame>,
    market_rx: Mutex<Option<mpsc::Receiver<MarketFrame>>>,
    // 固定长度 MarketFrame 按值进入有界队列；队列满时生产者等待，不覆盖旧帧。
    // status 用来通知主程序：正在连接、已连接、已订阅或正在重连。
    status: mpsc::Sender<AdapterStatus>,
    // 订阅前从合约目录取得的 instId → ctVal；BBO 张数据此换算为基础币，跨重连保留。
    contract_multipliers: Mutex<HashMap<String, Decimal>>,
}
//疑问：impl的意思是给类型定义方法，那么这里的哪个是类型 哪个是方法？  pub struct 是什么意思？ 里面的pub是什么意思？
//解释：OkxSwapMarketDataAdapter 是类型；`struct` 用来定义带字段的数据类型，`pub struct` 表示该类型可以被模块外部使用。
//解释：`impl OkxSwapMarketDataAdapter` 表示为 OkxSwapMarketDataAdapter 添加功能。下面的 subscribe、report、session 是方法，因为它们接收 self；new 没有 self，严格来说是关联函数。
//解释：函数前的 `pub` 表示模块外部也能调用，例如 OkxSwapMarketDataAdapter::new(...) 和 adapter.subscribe()；没有 `pub` 的 report、session 只能在当前模块内使用。
//解释：struct 内的 market_tx 和 status 字段没有 `pub`，因此即使 OkxSwapMarketDataAdapter 类型是公开的，外部也不能直接读写这些字段。
//疑问：`pub struct` 表示该类型可以被模块外部使用。 你给我一个例子。
//解释：本项目的真实例子在 apps/arb-engine/src/main.rs：先写 `use adapter_okx::OkxSwapMarketDataAdapter;` 从 OKX crate 导入这个公开类型，再写 `OkxSwapMarketDataAdapter::new(status_tx)` 创建它。如果去掉 struct 前的 pub，这两处外部代码就无法使用 OkxSwapMarketDataAdapter。
impl OkxSwapMarketDataAdapter {
    /// 创建 OKX 公共行情 Adapter。
    #[must_use] // ？ fn new(status: mpsc::Sender<AdapterStatus>)  没看懂
    //解释：拆开读：`pub` 是外部可调用；`fn` 表示定义函数；`new` 是函数名；括号里声明一个名为 status 的参数；它的类型是“发送 AdapterStatus 的 mpsc 队列发送端”；`-> Self` 表示返回一个 OkxSwapMarketDataAdapter。
    //解释：new 里面先创建行情广播通道，得到发送端 market_tx；最后的 `Self { market_tx, status }` 用这两个字段组装并返回一个新的 OkxSwapMarketDataAdapter。
    pub fn new(status: mpsc::Sender<AdapterStatus>) -> Self {
        let (market_tx, market_rx) = mpsc::channel(MARKET_QUEUE_CAPACITY);
        Self {
            market_tx,
            market_rx: Mutex::new(Some(market_rx)),
            status,
            contract_multipliers: Mutex::new(HashMap::new()),
        }
    }

    // 尝试发送状态。状态队列满时直接丢弃，不能因为状态日志阻塞行情连接。
    fn report(&self, state: AdapterState) {
        //？let _ 是什么意思？  AdapterState 又是什么意思？
        //解释：`let _ = 表达式;` 表示执行表达式但主动丢弃它的返回值。try_send 会返回成功或失败，这里不处理结果，因此队列满了或关闭了也不会影响行情连接。
        //解释：AdapterState 是 arb_ports 中定义的枚举类型，表示 Adapter 当前状态，例如 Connecting、Connected、Subscribed、Reconnecting 和 Stopped。参数 `state: AdapterState` 表示这个参数名叫 state，类型是 AdapterState。
        let _ = self.status.try_send(AdapterStatus {
            venue: Venue::Okx,
            market_type: MarketType::Swap,
            state,
        });
    }

    async fn session(
        &self,
        socket: tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        desired: &mut HashSet<Subscription>,
        desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
        shutdown: &CancellationToken,
    ) -> Result<SessionExit, OkxError> {
        //？上面这个async没看懂 解释下。
        //解释：`async fn session` 定义异步方法。它在等待网络消息、命令或计时器时可以让出线程去做别的任务；调用它会得到一个 Future，需要 `.await` 才会继续等待并取得最终结果。
        //解释：这个方法借用当前 Adapter（&self），接收 WebSocket、连接代数、订阅集合、命令接收端和停止令牌。返回 `Result<SessionExit, OkxError>`：正常结束是 SessionExit，出错则是 OkxError。
        // 一个已经连接成功的 WebSocket 会话在这里运行，直到断线或收到停止命令。

        // WebSocket 被拆成写端和读端：writer 发消息，reader 收消息。
        let (mut writer, mut reader) = socket.split();
        // Cancellation covers subscription writes and frame-queue backpressure as well as reads.
        let result = shutdown.run_until_cancelled(async {

        // requested：已经向 OKX 发出请求的订阅。
        // active：OKX 已经确认成功的订阅。
        let mut requested = HashSet::new();
        let mut active = HashSet::new();
        let mut request_id = 1_u64;

        // 如果连接前主程序已经给出了订阅，连接成功后立即发送给 OKX。
        if !desired.is_empty() {
            self.ensure_contract_multipliers(desired.iter()).await?;
            send_operation(
                &mut writer,
                Operation::Subscribe,
                desired.iter(),
                &mut request_id,
            )
            .await?;
            requested.clone_from(desired);
        }

        // 每秒检查一次心跳状态。 //？：duration 是什么库？ 干嘛的额
        //解释：Duration 是 Rust 标准库 std::time 里的“时间长度”类型。`Duration::from_secs(1)` 创建一秒钟的时长，再交给 `tokio::time::interval` 创建每秒触发一次的异步定时器 heartbeat。
        let mut heartbeat = time::interval(Duration::from_secs(1));
        heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut last_received = Instant::now();

        // None 表示当前没有等待 pong；Some 表示已经发送 ping，正在等待 pong。
        let mut ping_sent_at: Option<Instant> = None;

        loop {
            // 同时等待停止命令、订阅命令、心跳时间点和 WebSocket 消息。
            tokio::select! {
                // 整个程序要求停止。
                () = shutdown.cancelled() => {

                    return Ok(SessionExit::Shutdown);
                }

                // 主程序要求改变订阅或停止 Adapter。
                changed = desired_rx.changed() => {
                    if changed.is_err() {

                        return Ok(SessionExit::Shutdown);
                    }
                    let next = okx_subscriptions(desired_rx.borrow_and_update().clone())?;

                    // 比较新旧集合，只退订被删除的，只订阅新增的。
                    let removed: Vec<_> = requested.difference(&next).cloned().collect();
                    let added: Vec<_> = next.difference(&requested).cloned().collect();

                    if !removed.is_empty() {
                        send_operation(
                            &mut writer,
                            Operation::Unsubscribe,
                            removed.iter(),
                            &mut request_id,
                        ).await?;
                    }
                    if !added.is_empty() {
                        self.ensure_contract_multipliers(added.iter()).await?;
                        send_operation(
                            &mut writer,
                            Operation::Subscribe,
                            added.iter(),
                            &mut request_id,
                        ).await?;
                    }

                    *desired = next;
                    requested.clone_from(desired);
                }

                // 长时间收不到数据时发 ping；发出 ping 后仍收不到响应就判定连接失效。
                _ = heartbeat.tick() => {
                    if let Some(sent_at) = ping_sent_at {
                        if sent_at.elapsed() >= PONG_TIMEOUT {
                            return Err(OkxError::HeartbeatTimeout);
                        }
                    } else if last_received.elapsed() >= HEARTBEAT_IDLE {
                        send_ws(&mut writer, Message::Text("ping".into())).await?;
                        ping_sent_at = Some(Instant::now());
                    }
                }

                // 读取 OKX 发来的下一条 WebSocket 消息。
                message = reader.next() => {
                    // Stream 返回 None 表示连接已经结束。
                    let Some(message) = message else {
                        return Err(OkxError::ConnectionClosed);
                    };

                    let message = message?;
                    last_received = Instant::now();
                    ping_sent_at = None;

                    match message {
                        // OKX 正常情况下发送文本 JSON。
                        Message::Text(text) => {
                            self.process_text(&text, &mut active).await?;
                        }

                        // 如果收到二进制消息，先按 UTF-8 转成文本再处理。
                        Message::Binary(bytes) => {
                            let text = std::str::from_utf8(&bytes)
                                .map_err(|error| OkxError::Protocol(error.to_string()))?;
                            self.process_text(text, &mut active).await?;
                        }

                        // WebSocket 协议层的 Ping 必须回复 Pong。
                        Message::Ping(payload) => {
                            send_ws(&mut writer, Message::Pong(payload)).await?;
                        }

                        // 对端主动关闭连接，把原因交给外层重连逻辑。
                        Message::Close(frame) => {
                            return Err(OkxError::RemoteClose(
                                frame.map_or_else(|| "without close frame".into(), |f| f.to_string()),
                            ));
                        }
                        Message::Pong(_) | Message::Frame(_) => {}
                    }
                }
            }
        }
        }).await.unwrap_or(Ok(SessionExit::Shutdown));
        let _ = time::timeout(Duration::from_secs(1), writer.send(Message::Close(None))).await;
        result
    }

    async fn process_text(
        &self,
        text: &str,
        active: &mut HashSet<Subscription>,
    ) -> Result<(), OkxError> {
        // OKX 应用层心跳响应是纯文本 "pong"，不需要交给 JSON 解析器。
        if text == "pong" {
            return Ok(());
        }

        // 记录本机收到消息的时间，便于后续计算行情延迟。
        let received_timestamp_ns = unix_timestamp_ns()?;

        // protocol.rs 把 OKX JSON 转成四种内部消息；锁只覆盖同步解析，不跨越队列等待。
        let inbound = {
            let multipliers = self
                .contract_multipliers
                .lock()
                .map_err(|_| OkxError::Protocol("contract multiplier lock poisoned".into()))?;
            parse_message(text, received_timestamp_ns, &multipliers)
                .map_err(|error| OkxError::Protocol(error.to_string()))?
        };
        for inbound in inbound {
            match inbound {
                // OKX 确认订阅成功。
                Inbound::Subscribed(subscription) => {
                    active.insert(subscription.clone());
                    self.report(AdapterState::Subscribed(subscription));
                }

                // OKX 确认退订成功。
                Inbound::Unsubscribed(subscription) => {
                    active.remove(&subscription);
                    self.report(AdapterState::Unsubscribed(subscription));
                }

                // OKX 返回协议错误，只报告状态，不直接终止连接。
                Inbound::Error(message) => {
                    self.report(AdapterState::ProtocolError(message));
                }

                // 正常行情已经被 protocol.rs 转成统一定长 MarketFrame，发送到 OKX 队列。
                Inbound::Market(event) => {
                    self.market_tx
                        .send(event)
                        .await
                        .map_err(|_| OkxError::MarketQueueClosed)?;
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
impl MarketDataAdapter for OkxSwapMarketDataAdapter {
    // 告诉调用方这个 Adapter 属于 OKX。
    fn venue(&self) -> Venue {
        Venue::Okx
    }

    fn market_type(&self) -> MarketType {
        MarketType::Swap
    }

    fn take_realtime_receiver(&self) -> Option<mpsc::Receiver<MarketFrame>> {
        self.market_rx.lock().ok()?.take()
    }

    async fn fetch_rest_snapshot(
        &self,
        subscription: &Subscription,
    ) -> Result<(InstrumentMetadata, Decimal), Box<dyn std::error::Error + Send + Sync>> {
        super::reference::fetch_rest_snapshot(subscription).await
    }

    async fn fetch_instrument_metadata(
        &self,
        subscription: &Subscription,
    ) -> Result<InstrumentMetadata, Box<dyn std::error::Error + Send + Sync>> {
        Ok(super::reference::fetch_instrument_metadata(subscription).await?)
    }

    async fn fetch_minute_candles(
        &self,
        subscription: &Subscription,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<KlinePoint>, Box<dyn std::error::Error + Send + Sync>> {
        if subscription.venue != Venue::Okx || subscription.market_type != MarketType::Swap {
            return Err("REST minute candle route mismatch".into());
        }
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(super::reference::fetch_minute_candles(&client, subscription, from_ns, to_ns).await?)
    }

    async fn fetch_funding_quote(
        &self,
        subscription: &Subscription,
        target_ns: i64,
    ) -> Result<Option<arb_domain::FundingRateQuote>, Box<dyn std::error::Error + Send + Sync>>
    {
        super::reference::fetch_funding_quote(subscription, target_ns).await
    }

    async fn fetch_rate_history(
        &self,
        subscription: &Subscription,
        kind: arb_ports::RateHistoryKind,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<arb_domain::HistoricalRatePoint>, Box<dyn std::error::Error + Send + Sync>>
    {
        if subscription.venue != Venue::Okx || subscription.market_type != MarketType::Swap {
            return Err("rate history route mismatch".into());
        }
        super::rate_history::fetch(subscription, kind, from_ns, to_ns).await
    }

    // Adapter supervisor：唯一更新订阅 watch，WS 与 REST 各自读取同一份状态。
    async fn run(
        self: Arc<Self>,
        mut commands: mpsc::Receiver<AdapterCommand>,
        market_store: Arc<dyn MarketStoreWriter>,
        shutdown: CancellationToken,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let reference_poller =
            OkxReferencePoller::new(self.market_tx.clone(), market_store, self.status.clone())?;
        self.report(AdapterState::ProtocolError(
            "OKX Swap ticker exposes rolling 24h base volume but no rolling 24h quote volume; QuoteVolume remains absent"
                .into(),
        ));
        let (watched_tx, watched_rx) = watch::channel(HashSet::new());
        let child_shutdown = shutdown.child_token();
        let websocket = Arc::clone(&self);
        let mut websocket_task =
            tokio::spawn(websocket.run_websocket(watched_rx.clone(), child_shutdown.clone()));
        let mut reference_task =
            tokio::spawn(reference_poller.run(watched_rx, child_shutdown.clone()));

        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                command = commands.recv() => {
                    match command {
                        Some(AdapterCommand::SetDesiredSubscriptions { subscriptions }) => {
                            watched_tx.send_replace(okx_subscriptions(subscriptions)?);
                        }
                        Some(AdapterCommand::Shutdown) | None => break,
                    }
                }
                result = &mut websocket_task => {
                    child_shutdown.cancel();
                    let _ = reference_task.await;
                    result.map_err(|error| OkxError::Task(error.to_string()))??;
                    self.report(AdapterState::Stopped);
                    return Ok(());
                }
                result = &mut reference_task => {
                    result.map_err(|error| OkxError::Task(error.to_string()))?;
                    child_shutdown.cancel();
                    let websocket_result = websocket_task
                        .await
                        .map_err(|error| OkxError::Task(error.to_string()))?;
                    if shutdown.is_cancelled() {
                        websocket_result?;
                        self.report(AdapterState::Stopped);
                        return Ok(());
                    }
                    return Err(Box::new(OkxError::RestPollerStopped));
                }
            }
        }

        child_shutdown.cancel();
        let websocket_result = websocket_task
            .await
            .map_err(|error| OkxError::Task(error.to_string()))?;
        reference_task
            .await
            .map_err(|error| OkxError::Task(error.to_string()))?;
        websocket_result?;
        self.report(AdapterState::Stopped);
        Ok(())
    }
}

impl OkxSwapMarketDataAdapter {
    /// 订阅前确保每个合约都有 ctVal；缺失时一次拉取完整 SWAP 目录，失败交给外层重连退避。
    async fn ensure_contract_multipliers<'a>(
        &self,
        subscriptions: impl Iterator<Item = &'a Subscription>,
    ) -> Result<(), OkxError> {
        let missing = |known: &HashMap<String, Decimal>, items: &[&'a Subscription]| {
            items
                .iter()
                .find(|item| !known.contains_key(&item.instrument))
                .map(|item| item.instrument.clone())
        };
        let items = subscriptions.collect::<Vec<_>>();
        let lock_error = || OkxError::Protocol("contract multiplier lock poisoned".into());
        if missing(
            &*self.contract_multipliers.lock().map_err(|_| lock_error())?,
            &items,
        )
        .is_none()
        {
            return Ok(());
        }
        let fetched = super::reference::fetch_contract_multipliers()
            .await
            .map_err(|error| OkxError::Protocol(format!("OKX Swap ctVal catalog: {error}")))?;
        let mut known = self.contract_multipliers.lock().map_err(|_| lock_error())?;
        known.extend(fetched);
        match missing(&known, &items) {
            Some(instrument) => Err(OkxError::Protocol(format!(
                "OKX Swap {instrument} has no ctVal; BBO size cannot be converted to base units"
            ))),
            None => Ok(()),
        }
    }

    async fn run_websocket(
        self: Arc<Self>,
        mut desired_rx: watch::Receiver<HashSet<Subscription>>,
        shutdown: CancellationToken,
    ) -> Result<(), OkxError> {
        // desired 必须跨重连保存，这样重新连接后可以自动恢复订阅。
        let mut desired = okx_subscriptions(desired_rx.borrow_and_update().clone())?;
        // 每次成功连接 epoch 加一，用来区分不同连接产生的行情。
        let mut epoch = 0_u64;
        let mut reconnect_delay = RECONNECT_INITIAL_DELAY;

        // 外层循环的每一轮代表一次连接尝试。
        loop {
            if shutdown.is_cancelled() {
                break;
            }

            self.report(AdapterState::Connecting);

            // connect_async 发起 WebSocket 连接，timeout 限制最长等待时间。
            let connect = time::timeout(CONNECT_TIMEOUT, connect_async(WS_URL));
            tokio::pin!(connect);

            // 连接尚未完成时，仍然读取共享订阅状态。
            let connection = loop {
                tokio::select! {
                    () = shutdown.cancelled() => break None,
                    changed = desired_rx.changed() => {
                        if changed.is_err() {
                            break None;
                        }
                        desired = okx_subscriptions(desired_rx.borrow_and_update().clone())?;
                    }
                    result = &mut connect => {
                        // 外层 Result 是 timeout，内层 Result 是 WebSocket 连接结果。
                        break Some(match result {
                            Ok(Ok((socket, _response))) => Ok(socket),
                            Ok(Err(error)) => Err(OkxError::WebSocket(error)),
                            Err(_) => Err(OkxError::ConnectTimeout),
                        });
                    }
                }
            };

            // None 表示连接期间收到了停止信号。
            let Some(connection) = connection else {
                break;
            };

            match connection {
                // 连接成功，进入 session 持续收发消息。
                Ok(socket) => {
                    epoch = epoch.saturating_add(1);
                    reconnect_delay = RECONNECT_INITIAL_DELAY;
                    self.report(AdapterState::Connected { epoch });
                    match self
                        .session(socket, &mut desired, &mut desired_rx, &shutdown)
                        .await
                    {
                        Ok(SessionExit::Shutdown) => break,
                        Err(error) => {
                            tracing::warn!(venue = "okx", %error, "websocket session ended");

                            // 会话异常结束，等待一段时间后重连。
                            if !self
                                .wait_before_reconnect(
                                    reconnect_delay,
                                    error.to_string(),
                                    &mut desired,
                                    &mut desired_rx,
                                    &shutdown,
                                )
                                .await?
                            {
                                break;
                            }
                        }
                    }
                }

                // 连接失败也进入相同的重连等待流程。
                Err(error) => {
                    tracing::warn!(venue = "okx", %error, "websocket connection failed");
                    if !self
                        .wait_before_reconnect(
                            reconnect_delay,
                            error.to_string(),
                            &mut desired,
                            &mut desired_rx,
                            &shutdown,
                        )
                        .await?
                    {
                        break;
                    }
                }
            }

            // 每次失败后等待时间翻倍，但不超过 30 秒。
            reconnect_delay = reconnect_delay.saturating_mul(2).min(RECONNECT_MAX_DELAY);
        }

        Ok(())
    }

    async fn wait_before_reconnect(
        &self,
        base_delay: Duration,
        reason: String,
        desired: &mut HashSet<Subscription>,
        desired_rx: &mut watch::Receiver<HashSet<Subscription>>,
        shutdown: &CancellationToken,
    ) -> Result<bool, OkxError> {
        // 在基础延迟上增加最多 25% 的随机抖动，避免多个连接同时重连。
        let jitter_max = u64::try_from(base_delay.as_nanos() / 4).unwrap_or(u64::MAX);
        let jitter_ns = fastrand::u64(0..=jitter_max);
        let delay = base_delay.saturating_add(Duration::from_nanos(jitter_ns));
        self.report(AdapterState::Reconnecting {
            delay_ns: u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX),
            reason,
        });

        let sleep = time::sleep(delay);
        tokio::pin!(sleep);

        // 等待重连期间也要继续读取共享订阅状态。
        loop {
            tokio::select! {
                // false 表示不再重连，true 表示等待结束，可以开始下一次连接。
                () = shutdown.cancelled() => return Ok(false),
                () = &mut sleep => return Ok(true),
                changed = desired_rx.changed() => {
                    if changed.is_err() {
                        return Ok(false);
                    }
                    *desired = okx_subscriptions(desired_rx.borrow_and_update().clone())?;
                }
            }
        }
    }
}

// 把订阅或退订请求编码成 OKX JSON，然后写入 WebSocket。
// S 表示 WebSocket 写端，I 表示一组 Subscription 的迭代器。
async fn send_operation<'a, S, I>(
    writer: &mut S,
    operation: Operation,
    subscriptions: I,
    request_id: &mut u64,
) -> Result<(), OkxError>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
    I: IntoIterator<Item = &'a Subscription>,
{
    let message = subscription_request(operation, subscriptions, *request_id)
        .map_err(|error| OkxError::Protocol(error.to_string()))?;

    // 每次请求使用不同 ID，方便匹配 OKX 的响应。
    *request_id = request_id.saturating_add(1);
    send_ws(writer, Message::Text(message.into())).await?;
    Ok(())
}

// Adapter 只接受 OKX 且 instrument 不为空的订阅。
fn okx_subscriptions(
    subscriptions: HashSet<Subscription>,
) -> Result<HashSet<Subscription>, OkxError> {
    if subscriptions.iter().any(|item| item.venue != Venue::Okx) {
        return Err(OkxError::InvalidSubscription(
            "OKX adapter received a subscription for another venue".into(),
        ));
    }
    if subscriptions
        .iter()
        .any(|item| item.instrument.trim().is_empty())
    {
        return Err(OkxError::InvalidSubscription(
            "instrument must not be empty".into(),
        ));
    }
    Ok(subscriptions)
}

// 获取 Unix 纳秒时间戳，作为本机收到行情的时间。
fn unix_timestamp_ns() -> Result<i64, OkxError> {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| OkxError::Clock(error.to_string()))?
        .as_nanos();
    i64::try_from(nanoseconds).map_err(|_| OkxError::Clock("timestamp does not fit i64".into()))
}

// session 正常退出的原因。目前只有程序主动停止。
#[derive(Debug)]
enum SessionExit {
    Shutdown,
}

// Adapter 运行期间可能出现的错误。
#[derive(Debug, Error)]
pub enum OkxError {
    #[error("invalid subscription: {0}")]
    InvalidSubscription(String),
    #[error("OKX connection timed out")]
    ConnectTimeout,
    #[error("OKX heartbeat timed out")]
    HeartbeatTimeout,
    #[error("OKX connection closed")]
    ConnectionClosed,
    #[error("OKX closed the connection: {0}")]
    RemoteClose(String),
    #[error("system clock error: {0}")]
    Clock(String),
    #[error("OKX protocol error: {0}")]
    Protocol(String),
    #[error("OKX realtime market queue closed")]
    MarketQueueClosed,
    #[error("OKX REST poller stopped unexpectedly")]
    RestPollerStopped,
    #[error("OKX background task failed: {0}")]
    Task(String),
    #[error(transparent)]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn websocket_session_cancels_under_queue_backpressure() {
        use arb_domain::{MarketChannel, MarketType, Venue};
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        {
            let market_type = MarketType::Swap;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let connect = tokio::spawn(connect_async(format!(
                "ws://{}",
                listener.local_addr().unwrap()
            )));
            let (stream, _) = listener.accept().await.unwrap();
            let mut peer = accept_async(stream).await.unwrap();
            let (socket, _) = connect.await.unwrap().unwrap();
            let (market_tx, market_rx) = mpsc::channel(1);
            let frame = adapter_polling::public_ws::bbo_frame(
                Venue::Okx,
                market_type,
                "BTC-USDT-SWAP",
                None,
                1,
                1,
                [100.into(), 1.into(), 101.into(), 1.into()],
            )
            .unwrap();
            market_tx.send(frame).await.unwrap();
            let (status_tx, _status_rx) = mpsc::channel(32);
            let mut desired = HashSet::from([Subscription {
                venue: Venue::Okx,
                market_type,
                instrument: "BTC-USDT-SWAP".into(),
                channel: MarketChannel::BestBidAsk,
            }]);
            let (_desired_tx, mut desired_rx) = watch::channel(desired.clone());
            let shutdown = CancellationToken::new();
            let task_shutdown = shutdown.clone();
            let mut session = OkxSwapMarketDataAdapter::new(status_tx);
            session.market_tx = market_tx;
            session
                .contract_multipliers
                .lock()
                .unwrap()
                .insert("BTC-USDT-SWAP".into(), Decimal::new(1, 2));
            let mut task = tokio::spawn(async move {
                session
                    .session(socket, &mut desired, &mut desired_rx, &task_shutdown)
                    .await
            });
            assert!(peer.next().await.unwrap().unwrap().is_text());
            peer.send(Message::Text(r#"{"arg":{"channel":"bbo-tbt","instId":"BTC-USDT-SWAP"},"data":[{"asks":[["101","1","0","1"]],"bids":[["100","1","0","1"]],"ts":"1720000000000","seqId":123}]}"#.into())).await.unwrap();
            assert!(
                time::timeout(Duration::from_millis(50), &mut task)
                    .await
                    .is_err()
            );
            shutdown.cancel();
            let result = time::timeout(Duration::from_secs(2), &mut task).await;
            if result.is_err() {
                task.abort();
                let _ = task.await;
            }
            assert!(
                result.is_ok(),
                "{market_type:?} WS did not cancel while its queue was full"
            );
            assert!(result.unwrap().unwrap().is_ok());
            assert_eq!(
                market_rx.len(),
                1,
                "cancellation must not replace the queued frame"
            );
        }
    }
}
