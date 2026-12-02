//! Ordering-node authorization permits. This primitive is not yet connected to
//! the public room routes; the remote gate must stay closed until enrollment,
//! roster and policy writers and every read/stream consumer share this fence.
#![allow(dead_code)]

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
};
use tokio::sync::{watch, Mutex as AsyncMutex, OwnedRwLockReadGuard, RwLock};

const MAX_ACTIVE_PRINCIPALS: usize = 1024;
#[cfg(not(test))]
const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
#[cfg(test)]
const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

struct Principal {
    admission: AsyncMutex<()>,
    active: Arc<RwLock<()>>,
    cancellation: watch::Sender<u64>,
    connections: Mutex<Vec<Weak<crate::room_tls::ConnectionCloser>>>,
    blocked: AtomicBool,
}

impl Principal {
    fn new() -> Self {
        let (cancellation, _) = watch::channel(0);
        Self {
            admission: AsyncMutex::new(()),
            active: Arc::new(RwLock::new(())),
            cancellation,
            connections: Mutex::new(Vec::new()),
            blocked: AtomicBool::new(false),
        }
    }

    fn cancel(&self) -> anyhow::Result<()> {
        let current = *self.cancellation.borrow();
        let next = current
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("authority fence exhausted"))?;
        self.cancellation.send_replace(next);
        let mut connections = self
            .connections
            .lock()
            .map_err(|_| anyhow::anyhow!("authority connection registry unavailable"))?;
        connections.retain(|entry| entry.strong_count() != 0);
        for connection in connections.iter().filter_map(Weak::upgrade) {
            connection.close()?;
        }
        Ok(())
    }
}

/// All participants in an authority operation must share the same instance.
/// Idle entries are retired, except failed revocations remain blocked until
/// an operator retries them successfully.
#[derive(Default)]
pub(crate) struct AuthorityFence {
    principals: Mutex<HashMap<[u8; 32], Arc<Principal>>>,
    global_admission: AsyncMutex<()>,
    global_active: Arc<RwLock<()>>,
    global_blocked: AtomicBool,
}

/// A read or stream keeps this alive until all protected output is finished.
/// Dropping it admits a waiting revocation. A stream must select on
/// `cancelled()` even while idle, stop producing data, then drop this permit.
pub(crate) struct AuthorityPermit {
    _principal: Arc<Principal>,
    _guard: OwnedRwLockReadGuard<()>,
    _global_guard: OwnedRwLockReadGuard<()>,
    _connection: Option<Arc<crate::room_tls::ConnectionCloser>>,
    cancellation: watch::Receiver<u64>,
}

impl AuthorityPermit {
    pub(crate) async fn cancelled(&mut self) {
        let _ = self.cancellation.changed().await;
    }
}

impl AuthorityFence {
    fn principal(&self, pin: [u8; 32], admission: bool) -> anyhow::Result<Arc<Principal>> {
        let mut entries = self
            .principals
            .lock()
            .map_err(|_| anyhow::anyhow!("authority fence unavailable"))?;
        if let Some(principal) = entries.get(&pin) {
            return Ok(principal.clone());
        }
        entries.retain(|_, value| {
            Arc::strong_count(value) > 1 || value.blocked.load(Ordering::SeqCst)
        });
        anyhow::ensure!(
            !admission || entries.len() < MAX_ACTIVE_PRINCIPALS,
            "authority fence capacity exhausted"
        );
        let principal = Arc::new(Principal::new());
        entries.insert(pin, principal.clone());
        Ok(principal)
    }

    /// The current enrollment and roster must be checked in `validate` while
    /// this permit is held, after the connection certificate was verified.
    pub(crate) async fn acquire(
        &self,
        pin: [u8; 32],
        validate: impl FnOnce() -> bool,
    ) -> anyhow::Result<Option<AuthorityPermit>> {
        self.acquire_inner(pin, None, validate).await
    }

    /// Stream permits require the exact accepted connection closer, captured
    /// from the same TLS socket as the verified peer certificate.
    pub(crate) async fn acquire_stream(
        &self,
        pin: [u8; 32],
        connection: Arc<crate::room_tls::ConnectionCloser>,
        validate: impl FnOnce() -> bool,
    ) -> anyhow::Result<Option<AuthorityPermit>> {
        self.acquire_inner(pin, Some(connection), validate).await
    }

    async fn acquire_inner(
        &self,
        pin: [u8; 32],
        connection: Option<Arc<crate::room_tls::ConnectionCloser>>,
        validate: impl FnOnce() -> bool,
    ) -> anyhow::Result<Option<AuthorityPermit>> {
        let principal = self.principal(pin, true)?;
        let global_admission = self.global_admission.lock().await;
        let admission = principal.admission.lock().await;
        let global_guard = self.global_active.clone().read_owned().await;
        let guard = principal.active.clone().read_owned().await;
        let cancellation = principal.cancellation.subscribe();
        if self.global_blocked.load(Ordering::SeqCst)
            || principal.blocked.load(Ordering::SeqCst)
            || !validate()
        {
            return Ok(None);
        }
        if let Some(connection) = &connection {
            let mut connections = principal
                .connections
                .lock()
                .map_err(|_| anyhow::anyhow!("authority connection registry unavailable"))?;
            connections.retain(|entry| entry.strong_count() != 0);
            if !connections
                .iter()
                .filter_map(Weak::upgrade)
                .any(|existing| Arc::ptr_eq(&existing, connection))
            {
                anyhow::ensure!(
                    connections.len() < 1024,
                    "authority connection capacity exhausted"
                );
                connections.push(Arc::downgrade(connection));
            }
        }
        drop(admission);
        drop(global_admission);
        Ok(Some(AuthorityPermit {
            _principal: principal,
            _guard: guard,
            _global_guard: global_guard,
            _connection: connection,
            cancellation,
        }))
    }

    /// Fence changes affecting every principal, such as a shared factory rule
    /// or roster update. Existing readers must acknowledge cancellation before
    /// the mutation completes; new readers validate only after it commits.
    pub(crate) async fn revoke_all<T>(
        &self,
        revoke: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let _admission = self.global_admission.lock().await;
        self.global_blocked.store(true, Ordering::SeqCst);
        let principals: Vec<_> = self
            .principals
            .lock()
            .map_err(|_| anyhow::anyhow!("authority fence unavailable"))?
            .values()
            .cloned()
            .collect();
        for principal in principals {
            principal.cancel()?;
        }
        let _active = tokio::time::timeout(DRAIN_TIMEOUT, self.global_active.write())
            .await
            .map_err(|_| {
                anyhow::anyhow!("authority drain timed out; mutation was not committed")
            })?;
        let result = revoke();
        if result.is_ok() {
            self.global_blocked.store(false, Ordering::SeqCst);
        }
        result
    }

    /// Block new admissions, request cancellation of all existing streams,
    /// and wait for every permitted read/stream to finish before mutating the
    /// authority store. A disconnected or stuck reader can delay completion;
    /// it can never be ignored to report a successful revocation.
    pub(crate) async fn revoke<T>(
        &self,
        pin: [u8; 32],
        revoke: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let principal = self.principal(pin, false)?;
        let _admission = principal.admission.lock().await;
        principal.blocked.store(true, Ordering::SeqCst);
        principal.cancel()?;
        let _active = tokio::time::timeout(DRAIN_TIMEOUT, principal.active.write())
            .await
            .map_err(|_| {
                anyhow::anyhow!("authority drain timed out; mutation was not committed")
            })?;
        let result = revoke();
        if result.is_ok() {
            principal.blocked.store(false, Ordering::SeqCst);
        }
        result
    }
}

/// Hold a permit until the response stream is dropped. Every emission is
/// checked while the permit remains live, and revocation wakes an idle stream.
/// If the consumer stops polling, revocation waits for the stream to be dropped;
/// callers must never turn that wait into a successful revocation timeout.
pub(crate) fn guarded_stream<T, S, F>(
    source: S,
    mut permit: AuthorityPermit,
    mut validate: F,
) -> impl tokio_stream::Stream<Item = T> + Send
where
    T: Send + 'static,
    S: tokio_stream::Stream<Item = T> + Send + 'static,
    F: FnMut() -> bool + Send + 'static,
{
    use tokio_stream::StreamExt;
    async_stream::stream! {
        tokio::pin!(source);
        loop {
            tokio::select! {
                biased;
                _ = permit.cancelled() => break,
                item = source.next() => match item {
                    Some(item) if validate() => yield item,
                    _ => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn revoke_cancels_and_waits_for_ongoing_reader_before_commit() {
        let fence = Arc::new(AuthorityFence::default());
        let allowed = Arc::new(AtomicBool::new(true));
        let mut permit = fence
            .acquire([1; 32], || allowed.load(Ordering::SeqCst))
            .await
            .unwrap()
            .unwrap();
        let waiting_fence = fence.clone();
        let waiting_allowed = allowed.clone();
        let mut revoke = tokio::spawn(async move {
            waiting_fence
                .revoke([1; 32], || {
                    waiting_allowed.store(false, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .unwrap();
        });
        tokio::time::timeout(Duration::from_secs(1), permit.cancelled())
            .await
            .unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(25), &mut revoke)
            .await
            .is_err());
        assert!(allowed.load(Ordering::SeqCst));
        let admission_fence = fence.clone();
        let admission_allowed = allowed.clone();
        let mut late = tokio::spawn(async move {
            admission_fence
                .acquire([1; 32], || admission_allowed.load(Ordering::SeqCst))
                .await
                .unwrap()
        });
        assert!(tokio::time::timeout(Duration::from_millis(25), &mut late)
            .await
            .is_err());
        drop(permit);
        assert!(tokio::time::timeout(Duration::from_secs(1), late)
            .await
            .unwrap()
            .unwrap()
            .is_none());
        tokio::time::timeout(Duration::from_secs(1), revoke)
            .await
            .unwrap()
            .unwrap();
        assert!(fence
            .acquire([1; 32], || allowed.load(Ordering::SeqCst))
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn revocation_does_not_wait_on_other_principals() {
        let fence = AuthorityFence::default();
        let _other = fence.acquire([2; 32], || true).await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(1), fence.revoke([1; 32], || Ok(())))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn global_change_cancels_every_principal_and_waits_for_drain() {
        let fence = Arc::new(AuthorityFence::default());
        let allowed = Arc::new(AtomicBool::new(true));
        let mut alice = fence.acquire([1; 32], || true).await.unwrap().unwrap();
        let mut bob = fence.acquire([2; 32], || true).await.unwrap().unwrap();
        let task_fence = fence.clone();
        let task_allowed = allowed.clone();
        let mut revoke = tokio::spawn(async move {
            task_fence
                .revoke_all(|| {
                    task_allowed.store(false, Ordering::SeqCst);
                    Ok(())
                })
                .await
                .unwrap();
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(alice.cancelled(), bob.cancelled());
        })
        .await
        .unwrap();
        drop(alice);
        assert!(tokio::time::timeout(Duration::from_millis(25), &mut revoke)
            .await
            .is_err());
        assert!(allowed.load(Ordering::SeqCst));
        drop(bob);
        tokio::time::timeout(Duration::from_secs(1), revoke)
            .await
            .unwrap()
            .unwrap();
        assert!(fence
            .acquire([3; 32], || allowed.load(Ordering::SeqCst))
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn idle_stream_is_cancelled_before_revocation_returns() {
        use tokio_stream::StreamExt;
        let fence = Arc::new(AuthorityFence::default());
        let permit = fence.acquire([9; 32], || true).await.unwrap().unwrap();
        let stream = guarded_stream(tokio_stream::pending::<u8>(), permit, || true);
        let consumer = tokio::spawn(async move {
            tokio::pin!(stream);
            stream.next().await
        });
        tokio::task::yield_now().await;
        tokio::time::timeout(Duration::from_secs(1), fence.revoke([9; 32], || Ok(())))
            .await
            .unwrap()
            .unwrap();
        assert!(consumer.await.unwrap().is_none());
    }

    #[tokio::test]
    async fn stalled_stream_prevents_false_revocation_completion() {
        use tokio_stream::StreamExt;
        let fence = Arc::new(AuthorityFence::default());
        let permit = fence.acquire([9; 32], || true).await.unwrap().unwrap();
        let mut stream = Box::pin(guarded_stream(tokio_stream::iter([1u8, 2]), permit, || {
            true
        }));
        assert_eq!(stream.next().await, Some(1));
        let task_fence = fence.clone();
        let mut revoke =
            tokio::spawn(async move { task_fence.revoke([9; 32], || Ok(())).await.unwrap() });
        assert!(tokio::time::timeout(Duration::from_millis(25), &mut revoke)
            .await
            .is_err());
        assert_eq!(stream.next().await, None);
        drop(stream);
        tokio::time::timeout(Duration::from_secs(1), revoke)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn timed_out_revoke_blocks_new_admissions_until_successful_retry() {
        let fence = AuthorityFence::default();
        let permit = fence.acquire([5; 32], || true).await.unwrap().unwrap();
        let result: anyhow::Result<()> = fence
            .revoke([5; 32], || panic!("mutation must not execute before drain"))
            .await;
        assert!(result.is_err());
        drop(permit);
        assert!(fence.acquire([5; 32], || true).await.unwrap().is_none());
        fence.revoke([5; 32], || Ok(())).await.unwrap();
        assert!(fence.acquire([5; 32], || true).await.unwrap().is_some());
    }
}
