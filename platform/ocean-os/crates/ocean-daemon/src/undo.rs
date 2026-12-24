//! The daemon's care for the undo store, where turns record what they change.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ocean_runtime::undo::UndoStore;
use tokio_util::sync::CancellationToken;

/// How large the store may get. What the last day changed stays even beyond it.
const LIMIT: u64 = 2 * 1024 * 1024 * 1024;
/// Not at once: a daemon that is restarted often would pack projects each time.
const FIRST_CLEAN: Duration = Duration::from_secs(10 * 60);
const CLEAN_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long shutdown waits for calls that have just ended. The next start ends
/// the ones that are cut off.
const SETTLE: Duration = Duration::from_secs(5);

/// Opens the store. Without it turns run as usual, and nothing is recorded.
pub(crate) fn open(config_dir: &Path) -> Option<Arc<UndoStore>> {
    let folder = crate::device_actions::state_dir()?.join("undo");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    UndoStore::open(&folder, home.as_deref(), config_dir)
        .inspect_err(|error| tracing::warn!(%error, "what turns change is not recorded"))
        .ok()
}

/// Ends the calls that a stopped daemon left open, then drops old data once a
/// day until `cancel`.
pub(crate) async fn run_upkeep(store: Arc<UndoStore>, cancel: CancellationToken) {
    let upkeep = async {
        if let Err(error) = store.recover().await {
            tracing::warn!(%error, "calls that were left open could not be ended");
        }
        let mut delay = FIRST_CLEAN;
        loop {
            tokio::time::sleep(delay).await;
            delay = CLEAN_EVERY;
            match store.clean(LIMIT).await {
                Ok(bytes) => tracing::info!(bytes, "undo data cleaned"),
                Err(error) => tracing::warn!(%error, "undo data could not be cleaned"),
            }
        }
    };
    tokio::select! {
        () = cancel.cancelled() => {}
        () = upkeep => {}
    }
}

/// Gives calls that have just ended time to be written down.
pub(crate) async fn settle(store: Option<Arc<UndoStore>>) {
    let Some(store) = store else { return };
    if tokio::time::timeout(SETTLE, store.settle()).await.is_err() {
        tracing::warn!("some changes were not written down before shutdown");
    }
}
