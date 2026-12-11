//! Cooperative cancellation for blocking filesystem walks. An in-flight OS call
//! cannot be interrupted, but no further entries should be processed afterward.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

pub(super) const WALK_BUDGET: Duration = Duration::from_secs(30);

pub(super) struct CancelOnDrop(Arc<AtomicBool>);

pub(super) struct WalkControl {
    cancelled: Arc<AtomicBool>,
    started: Instant,
    budget: Duration,
}

impl WalkControl {
    pub(super) fn new(budget: Duration) -> (CancelOnDrop, Self) {
        let cancelled = Arc::new(AtomicBool::new(false));
        (
            CancelOnDrop(cancelled.clone()),
            Self {
                cancelled,
                started: Instant::now(),
                budget,
            },
        )
    }

    pub(super) fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err("filesystem walk cancelled".into())
        } else if self.started.elapsed() >= self.budget {
            Err("filesystem walk exceeded its time budget".into())
        } else {
            Ok(())
        }
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dropping_async_walk_stops_blocking_worker() {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let (_guard, control) = WalkControl::new(WALK_BUDGET);
            tokio::task::spawn_blocking(move || {
                started_tx.send(()).unwrap();
                while control.check().is_ok() {
                    std::thread::yield_now();
                }
                done_tx.send(()).unwrap();
            })
            .await
            .unwrap();
        });
        started_rx.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn async_deadline_stops_blocking_worker() {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let future = async move {
            let (_guard, control) = WalkControl::new(WALK_BUDGET);
            tokio::task::spawn_blocking(move || {
                while control.check().is_ok() {
                    std::thread::yield_now();
                }
                done_tx.send(()).unwrap();
            })
            .await
            .unwrap();
        };
        assert!(tokio::time::timeout(Duration::from_millis(20), future)
            .await
            .is_err());
        tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn budget_expires_even_while_async_owner_is_alive() {
        let (_guard, control) = WalkControl::new(Duration::ZERO);
        assert!(control.check().unwrap_err().contains("time budget"));
    }
}
