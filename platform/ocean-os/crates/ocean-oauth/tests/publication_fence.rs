//! `PublicationFence::published` through the public API: it flips only on a
//! successful `persist` write. Closures only; no credentials, network or files.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use ocean_oauth::PublicationFence;

#[tokio::test]
async fn default_fence_is_unpublished() {
    assert!(!PublicationFence::default().published());
}

#[tokio::test]
async fn successful_write_marks_published_on_clones() {
    let fence = PublicationFence::default();
    let clone = fence.clone();
    assert_eq!(fence.persist(|| Ok(1)).await.unwrap(), 1);
    assert!(fence.published());
    assert!(clone.published());
}

#[tokio::test]
async fn failed_write_stays_unpublished() {
    let fence = PublicationFence::default();
    let err = fence
        .persist(|| -> anyhow::Result<()> { anyhow::bail!("disk full") })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("disk full"));
    assert!(!fence.published());
}

#[tokio::test]
async fn cancelled_fence_refuses_write_and_stays_unpublished() {
    let fence = PublicationFence::default();
    let clone = fence.clone();
    fence.cancel();
    let ran = Arc::new(AtomicBool::new(false));
    let ran_in_write = Arc::clone(&ran);
    let err = fence
        .persist(move || {
            ran_in_write.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    assert!(!ran.load(Ordering::SeqCst));
    assert!(!fence.published());
    assert!(!clone.published());
    fence.settle().await;
}
