//! 为公共行情与私有账户 WS 提供统一的有界控制帧写入。
//! 输入为调用方独占的 socket 与消息，输出传输结果；调用方负责取消、心跳与重连生命周期。
//! 本模块不处理交易所协议、凭据、订阅或业务事件。

use futures_util::{Sink, SinkExt};
use std::time::Duration;
use tokio::time;
use tokio_tungstenite::tungstenite::Message;

/// Default inbound deadline for sessions with frequent active heartbeats.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(45);

const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Sends one WS control message without allowing a stalled socket to block indefinitely.
///
/// # Errors
/// Returns the transport error, or a timed-out I/O error after the shared write deadline.
pub async fn send<S>(
    socket: &mut S,
    message: Message,
) -> Result<(), tokio_tungstenite::tungstenite::Error>
where
    S: Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    time::timeout(IO_TIMEOUT, socket.send(message))
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "websocket write timed out")
        })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::Error;

    #[tokio::test(start_paused = true)]
    async fn stalled_control_write_times_out_and_can_be_cancelled() {
        let mut sink = Box::pin(futures_util::sink::unfold((), |(), _: Message| async {
            std::future::pending::<Result<(), Error>>().await
        }));
        let started = time::Instant::now();
        let error = send(&mut sink, Message::Ping(Vec::new().into()))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Io(error) if error.kind() == std::io::ErrorKind::TimedOut));
        assert_eq!(started.elapsed(), IO_TIMEOUT);

        let shutdown = tokio_util::sync::CancellationToken::new();
        let cancel = shutdown.clone();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            cancel.cancel();
        });
        let started = time::Instant::now();
        assert!(
            shutdown
                .run_until_cancelled(send(&mut sink, Message::Pong(Vec::new().into())))
                .await
                .is_none()
        );
        assert!(started.elapsed() < IO_TIMEOUT);
    }
}
