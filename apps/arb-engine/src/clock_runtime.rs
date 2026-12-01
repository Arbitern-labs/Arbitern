//! 进程级交易所时钟校准任务的装配与生命周期管理。
//!
//! 启动时异步运行一次共享 polling 时钟校准，把成功的“交易所减本机”毫秒偏移写入
//! `RuntimeHedgingStore`；停机时由应用取消并 join 该任务。本模块不实现 NTP/HTTP 协议，
//! 也不把校准状态写入控制面或 `SQLite`。

use adapter_polling::clock::ClockCalibrationError;
use arb_engine_core::RuntimeHedgingStore;
use std::{sync::Arc, sync::atomic::Ordering};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub(crate) struct RunningClockCalibration {
    task: JoinHandle<()>,
}

/// Starts one cancellable calibration task owned by the application.
pub(crate) fn start_clock_calibration(
    runtime_hedgings: Arc<RuntimeHedgingStore>,
    shutdown: CancellationToken,
) -> RunningClockCalibration {
    let task = tokio::spawn(async move {
        tokio::select! {
            () = shutdown.cancelled() => {}
            result = adapter_polling::clock::calibrate_clock() => match result {
                Ok(Some(offset_ms)) => {
                    runtime_hedgings.clock_offset_ms.store(offset_ms, Ordering::Release);
                    tracing::info!(offset_ms, "exchange clock offset installed");
                }
                Ok(None) => tracing::warn!("exchange clock offset unavailable; retaining zero/current value"),
                Err(ClockCalibrationError::OffsetOutOfRange(offset_ms)) => {
                    tracing::error!(offset_ms, "exchange clock offset exceeds the accepted bound; stopping application");
                    // Trigger shutdown when the calibrated clock offset exceeds the 2222 ms bound.
                    // Cancellation keeps the Rust runtime's detached startup callback behavior
                    // while ensuring the running application cannot continue trading after the
                    // same fatal calibration result.
                    shutdown.cancel();
                }
                Err(error) => tracing::warn!(%error, "exchange clock calibration failed; retaining zero/current value"),
            }
        }
    });
    RunningClockCalibration { task }
}

impl RunningClockCalibration {
    pub(crate) async fn join(self) {
        let _ = self.task.await;
    }
}
