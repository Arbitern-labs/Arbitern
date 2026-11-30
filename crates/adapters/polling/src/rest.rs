//! 公共 REST 请求的独立周期、退避与并发限制；输入既有订阅 watch 和请求函数。
//! 每个请求独立完成、发布及重试，订阅变化或退出会取消在途请求，不遗留后台任务。
//! 本模块不解析交易所协议、不产生行情、不创建订阅源，也不参与私有订单流程。

use crate::RetryBackoff;
use arb_domain::Subscription;
use futures_util::{StreamExt, stream};
use std::{collections::HashSet, future::Future, time::Duration};
use tokio::{
    sync::{Semaphore, watch},
    time::{Instant, sleep_until},
};
use tokio_util::sync::CancellationToken;

/// Runs one independent polling loop per request, with at most `concurrency` requests in flight.
///
/// `jobs` maps the existing desired subscriptions to endpoint/instrument or native batch keys.
/// `poll` must publish its response before returning success; `interval=None` fetches once per
/// subscription revision, retrying failures. No request overlaps itself or waits for its peers'
/// entire round. Permits are released before sleeping, so a slow symbol only occupies one slot.
#[expect(
    clippy::implicit_hasher,
    reason = "uses the adapters' existing subscription watch contract"
)]
pub async fn run_poll_jobs<K, Jobs, Poll, Request>(
    mut desired: watch::Receiver<HashSet<Subscription>>,
    jobs: Jobs,
    interval: Option<Duration>,
    concurrency: usize,
    shutdown: CancellationToken,
    poll: Poll,
) where
    Jobs: Fn(&HashSet<Subscription>) -> Vec<K>,
    Poll: Fn(K) -> Request,
    Request: Future<Output = bool>,
    K: Clone,
{
    // The caller joins this future with its other lanes. All network futures are owned below;
    // dropping the current set on change/shutdown cancels requests, permit waits and retry sleeps.
    let permits = Semaphore::new(concurrency.max(1));
    loop {
        if shutdown.is_cancelled() {
            return;
        }
        let keys = jobs(&desired.borrow_and_update());
        let work = stream::iter(keys).for_each_concurrent(None, |key| {
            let poll = &poll;
            let permits = &permits;
            async move {
                let mut backoff = RetryBackoff::new();
                let mut next = Instant::now();
                loop {
                    sleep_until(next).await;
                    let Ok(permit) = permits.acquire().await else {
                        return;
                    };
                    let started = Instant::now();
                    let success = poll(key.clone()).await;
                    drop(permit);
                    next = if success {
                        backoff.reset();
                        let Some(interval) = interval else { return };
                        started + interval
                    } else {
                        Instant::now() + backoff.next_delay()
                    };
                }
            }
        });
        tokio::pin!(work);
        tokio::select! {
            () = shutdown.cancelled() => return,
            changed = desired.changed() => if changed.is_err() { return; },
            () = &mut work => {
                // Empty sets and successful one-shot jobs stay idle until the existing watch
                // changes; do not turn an empty/completed request set into a busy loop.
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    changed = desired.changed() => if changed.is_err() { return; },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arb_domain::{MarketChannel, MarketType, Venue};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::{sync::mpsc, time::timeout};

    fn subscription(instrument: &str) -> Subscription {
        Subscription {
            venue: Venue::Binance,
            market_type: MarketType::Spot,
            instrument: instrument.into(),
            channel: MarketChannel::BestBidAsk,
        }
    }

    #[tokio::test]
    async fn slow_request_does_not_stop_fast_repeats_and_removal_cancels_requests() {
        let (desired_tx, desired) =
            watch::channel(HashSet::from([subscription("FAST"), subscription("SLOW")]));
        let shutdown = CancellationToken::new();
        let cancelled = shutdown.clone();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run_poll_jobs(
            desired,
            |set| set.iter().map(|s| s.instrument.clone()).collect(),
            Some(Duration::from_millis(10)),
            2,
            cancelled,
            move |symbol| {
                let tx = tx.clone();
                async move {
                    tx.send(symbol.clone()).unwrap();
                    if symbol == "SLOW" {
                        std::future::pending::<()>().await;
                    }
                    true
                }
            },
        ));
        timeout(Duration::from_secs(2), async {
            let (mut fast, mut slow) = (0, 0);
            while fast < 3 || slow < 1 {
                match rx.recv().await.unwrap().as_str() {
                    "FAST" => fast += 1,
                    "SLOW" => slow += 1,
                    _ => unreachable!(),
                }
                assert!(slow <= 1, "a pending request must not overlap itself");
            }
        })
        .await
        .unwrap();
        desired_tx.send_replace(HashSet::from([subscription("NEW")]));
        timeout(Duration::from_secs(2), async {
            while rx.recv().await.unwrap() != "NEW" {}
        })
        .await
        .unwrap();
        shutdown.cancel();
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn one_shot_jobs_are_idle_after_success_and_restart_on_change() {
        let (desired_tx, desired) = watch::channel(HashSet::from([subscription("ONE")]));
        let shutdown = CancellationToken::new();
        let count = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&count);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run_poll_jobs(
            desired,
            |set| set.iter().cloned().collect(),
            None,
            1,
            shutdown.clone(),
            move |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                tx.send(()).unwrap();
                async { true }
            },
        ));
        timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(timeout(Duration::from_millis(30), rx.recv()).await.is_err());
        assert_eq!(count.load(Ordering::SeqCst), 1);
        desired_tx.send_replace(HashSet::from([subscription("TWO")]));
        timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        shutdown.cancel();
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrency_limit_holds_and_cancellation_drops_inflight_requests() {
        struct Inflight(Arc<AtomicUsize>);
        impl Drop for Inflight {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let (_desired_tx, desired) = watch::channel(HashSet::from([
            subscription("ONE"),
            subscription("TWO"),
            subscription("THREE"),
        ]));
        let shutdown = CancellationToken::new();
        let active = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&active);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run_poll_jobs(
            desired,
            |set| set.iter().cloned().collect(),
            Some(Duration::from_millis(10)),
            2,
            shutdown.clone(),
            move |_| {
                let count = Arc::clone(&count);
                let tx = tx.clone();
                async move {
                    let _guard = Inflight(Arc::clone(&count));
                    assert!(count.fetch_add(1, Ordering::SeqCst) < 2);
                    tx.send(()).unwrap();
                    std::future::pending::<bool>().await
                }
            },
        ));
        for _ in 0..2 {
            timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(timeout(Duration::from_millis(30), rx.recv()).await.is_err());
        shutdown.cancel();
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }
}
