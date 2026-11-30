//! 进程级优雅退出信号的跨平台封装。
//!
//! 本模块把 Tokio 的 Ctrl-C 监听与 Unix SIGTERM 监听合并为一个可复用的等待点，输出
//! 哪一种停止信号先到达；非 Unix 平台只保留 Tokio 原有的 Ctrl-C 语义。它不触发取消、
//! 不负责组件 join，也不向交易或控制面传播额外状态，这些生命周期职责仍属于 Application。

use std::{future::Future, io, pin::Pin};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShutdownSignalKind {
    Interrupt,
    #[cfg(unix)]
    Terminate,
}

pub(crate) struct ShutdownSignal {
    ctrl_c: Pin<Box<dyn Future<Output = io::Result<()>> + Send>>,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

impl ShutdownSignal {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            ctrl_c: Box::pin(tokio::signal::ctrl_c()),
            #[cfg(unix)]
            terminate: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?,
        })
    }

    pub(crate) async fn recv(&mut self) -> io::Result<ShutdownSignalKind> {
        #[cfg(unix)]
        {
            tokio::select! {
                result = &mut self.ctrl_c => result.map(|()| ShutdownSignalKind::Interrupt),
                signal = self.terminate.recv() => match signal {
                    Some(()) => Ok(ShutdownSignalKind::Terminate),
                    None => Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "SIGTERM listener closed unexpectedly",
                    )),
                },
            }
        }

        #[cfg(not(unix))]
        self.ctrl_c
            .as_mut()
            .await
            .map(|()| ShutdownSignalKind::Interrupt)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::{ShutdownSignal, ShutdownSignalKind};
    #[cfg(unix)]
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    #[cfg(unix)]
    #[test]
    fn interrupt_and_unix_terminate_are_distinct_causes() {
        assert_ne!(ShutdownSignalKind::Interrupt, ShutdownSignalKind::Terminate);
    }

    #[cfg(unix)]
    #[test]
    fn sigterm_listener_receives_sigterm_in_an_isolated_child() {
        const CHILD_MARKER: &str = "ARBITERN_SHUTDOWN_SIGNAL_CHILD";
        const READY: &str = "shutdown-signal-ready";
        const RECEIVED: &str = "shutdown-signal-terminate";
        const TIMEOUT: Duration = Duration::from_secs(5);

        if std::env::var_os(CHILD_MARKER).is_some() {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build signal test runtime");
            runtime.block_on(async {
                let mut signal = ShutdownSignal::new().expect("install child signal listeners");
                println!("{READY}");
                std::io::stdout().flush().expect("flush readiness marker");
                assert_eq!(
                    signal.recv().await.expect("receive child signal"),
                    ShutdownSignalKind::Terminate
                );
                println!("{RECEIVED}");
                std::io::stdout().flush().expect("flush received marker");
            });
            return;
        }

        let mut child = Command::new(std::env::current_exe().expect("locate current test binary"))
            .arg("--exact")
            .arg("shutdown_signal::tests::sigterm_listener_receives_sigterm_in_an_isolated_child")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env(CHILD_MARKER, "1")
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn isolated signal test child");
        let stdout = child.stdout.take().expect("capture child stdout");
        let (line_tx, line_rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut lines = BufReader::new(stdout).lines();
            while let Some(Ok(line)) = lines.next() {
                if line_tx.send(line).is_err() {
                    break;
                }
            }
        });

        let ready = Instant::now() + TIMEOUT;
        let mut ready_seen = false;
        while Instant::now() < ready {
            let remaining = ready.saturating_duration_since(Instant::now());
            match line_rx.recv_timeout(remaining) {
                Ok(line) if line.contains(READY) => {
                    ready_seen = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        if !ready_seen {
            let _ = child.kill();
            let _ = child.wait();
            reader.join().expect("join child stdout reader");
            panic!("child did not confirm SIGTERM listener installation");
        }

        let kill_status = Command::new("/bin/kill")
            .args(["-TERM", &child.id().to_string()])
            .status();
        match kill_status {
            Ok(status) if status.success() => {}
            Ok(status) => {
                let _ = child.kill();
                let _ = child.wait();
                reader.join().expect("join child stdout reader");
                panic!("SIGTERM command failed: {status}");
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                reader.join().expect("join child stdout reader");
                panic!("send SIGTERM to isolated child: {error}");
            }
        }

        let received = line_rx
            .recv_timeout(TIMEOUT)
            .is_ok_and(|line| line.contains(RECEIVED));
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll isolated child") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                reader.join().expect("join child stdout reader");
                panic!("isolated child did not exit after SIGTERM");
            }
            thread::sleep(Duration::from_millis(10));
        };
        reader.join().expect("join child stdout reader");
        assert!(received, "child did not receive Terminate from SIGTERM");
        assert!(status.success(), "child exited unsuccessfully: {status}");
    }
}
