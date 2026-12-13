//! No-op loop guard: detect a model stuck re-applying the same byte-identical
//! edit that changes nothing, and escalate to an error so it stops looping.

use crate::hash::compute_file_hash;
use std::collections::HashMap;
use std::fmt;

/// Default number of consecutive identical no-op edits tolerated before the
/// guard trips.
pub const DEFAULT_MAX_NOOP_REPEATS: usize = 2;

/// Raised when the same `(path, patch)` no-op has been observed too many times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoopLoopError {
    pub path: String,
    pub repeats: usize,
}

impl fmt::Display for NoopLoopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "This exact edit to {} has now been applied {} times with no change to the file. Stop re-issuing it; re-read the file or move on.",
            self.path, self.repeats
        )
    }
}

impl std::error::Error for NoopLoopError {}

/// Tracks consecutive byte-identical no-op edits per path.
pub struct NoopLoopGuard {
    max_repeats: usize,
    /// path -> (patch fingerprint, consecutive no-op count).
    state: HashMap<String, (String, usize)>,
}

impl Default for NoopLoopGuard {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_NOOP_REPEATS)
    }
}

impl NoopLoopGuard {
    /// Create a guard that trips after `max_repeats` consecutive identical
    /// no-op edits.
    pub fn new(max_repeats: usize) -> Self {
        NoopLoopGuard {
            max_repeats: max_repeats.max(1),
            state: HashMap::new(),
        }
    }

    /// Record that applying `patch_text` to `path` produced NO change to the
    /// file. Returns `Err` once the same no-op edit repeats `max_repeats` times
    /// in a row.
    ///
    /// A different patch for the same path resets the counter.
    pub fn observe_noop(&mut self, path: &str, patch_text: &str) -> Result<(), NoopLoopError> {
        let fingerprint = compute_file_hash(patch_text);
        let entry = self
            .state
            .entry(path.to_string())
            .or_insert_with(|| (fingerprint.clone(), 0));
        if entry.0 == fingerprint {
            entry.1 += 1;
        } else {
            entry.0 = fingerprint;
            entry.1 = 1;
        }
        if entry.1 >= self.max_repeats {
            return Err(NoopLoopError {
                path: path.to_string(),
                repeats: entry.1,
            });
        }
        Ok(())
    }

    /// Retained path and fingerprint bytes, excluding allocator overhead.
    pub fn total_bytes(&self) -> usize {
        self.state
            .iter()
            .map(|(path, (hash, _))| path.len() + hash.len())
            .sum()
    }

    /// A successful (changing) edit clears the guard state for `path`.
    pub fn reset(&mut self, path: &str) {
        self.state.remove(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATH: &str = "src/main.rs";

    #[test]
    fn new_clamps_zero_max_repeats_to_one() {
        let mut guard = NoopLoopGuard::new(0);
        // First observation already meets the clamped threshold.
        let err = guard
            .observe_noop(PATH, "patch")
            .expect_err("clamped guard must trip on the first no-op");
        assert_eq!(err.repeats, 1);
    }

    #[test]
    fn same_patch_ok_until_max_repeats_then_err() {
        let mut guard = NoopLoopGuard::new(DEFAULT_MAX_NOOP_REPEATS);
        assert!(
            guard.observe_noop(PATH, "patch").is_ok(),
            "first identical no-op must be tolerated"
        );
        let err = guard
            .observe_noop(PATH, "patch")
            .expect_err("second identical no-op must trip the guard");
        assert_eq!(
            err,
            NoopLoopError {
                path: PATH.to_string(),
                repeats: DEFAULT_MAX_NOOP_REPEATS,
            }
        );
        // The counter keeps climbing past the threshold.
        let err = guard
            .observe_noop(PATH, "patch")
            .expect_err("third identical no-op must still be an error");
        assert_eq!(err.repeats, DEFAULT_MAX_NOOP_REPEATS + 1);
    }

    #[test]
    fn different_patch_for_same_path_resets_count() {
        let mut guard = NoopLoopGuard::new(3);
        assert!(guard.observe_noop(PATH, "patch a").is_ok());
        assert!(guard.observe_noop(PATH, "patch a").is_ok());
        // A different patch resets the consecutive count to 1.
        guard
            .observe_noop(PATH, "patch b")
            .expect("changed patch must reset the counter");
    }

    #[test]
    fn different_paths_count_independently() {
        let mut guard = NoopLoopGuard::new(2);
        assert!(guard.observe_noop("a.rs", "patch").is_ok());
        // Second no-op on a.rs would trip; do it on b.rs instead.
        guard
            .observe_noop("b.rs", "patch")
            .expect("a different path must not inherit a.rs's count");
        assert!(
            guard.observe_noop("a.rs", "patch").is_err(),
            "a.rs reaches the threshold on its own second no-op"
        );
        assert!(
            guard.observe_noop("b.rs", "patch").is_err(),
            "b.rs reaches the threshold on its own second no-op"
        );
    }

    #[test]
    fn reset_clears_state_for_path() {
        let mut guard = NoopLoopGuard::new(2);
        assert!(guard.observe_noop(PATH, "patch").is_ok());
        assert!(guard.total_bytes() > 0);
        guard.reset(PATH);
        assert_eq!(guard.total_bytes(), 0, "reset must drop the path's state");
        // The count restarts from scratch after reset.
        guard
            .observe_noop(PATH, "patch")
            .expect("reset path must begin counting again at 1");
    }

    #[test]
    fn error_display_names_path_and_repeats() {
        let err = NoopLoopError {
            path: "src/lib.rs".to_string(),
            repeats: 3,
        };
        let text = err.to_string();
        assert!(
            text.contains("src/lib.rs"),
            "display must name the path: {text}"
        );
        assert!(
            text.contains('3'),
            "display must include the repeat count: {text}"
        );
    }

    #[test]
    fn total_bytes_sums_path_and_fingerprint_lengths() {
        let mut guard = NoopLoopGuard::new(2);
        assert_eq!(guard.total_bytes(), 0, "empty guard holds no bytes");
        let patch = "patch";
        assert!(guard.observe_noop(PATH, patch).is_ok());
        let fingerprint_len = compute_file_hash(patch).len();
        assert_eq!(guard.total_bytes(), PATH.len() + fingerprint_len);
        let path_b = "b.rs";
        assert!(guard.observe_noop(path_b, patch).is_ok());
        assert_eq!(
            guard.total_bytes(),
            PATH.len() + path_b.len() + 2 * fingerprint_len,
            "total_bytes sums path and fingerprint bytes per entry"
        );
    }
}
