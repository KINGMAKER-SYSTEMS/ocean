//! Per-session snapshot store: binds hashline section tags to the exact file
//! content that minted them, so a stale edit can be validated / recovered.
//!
//! Faithful to oh-my-pi `packages/hashline/src/snapshots.ts` (the in-memory
//! LRU store).
//!
//! The store uses a monotonic counter for `recorded_at` to order snapshots
//! by recency. The workspace forbids `Instant::now` and `Date.now` in some
//! contexts.
//!
//! The path-count (30), versions-per-path (4), and 64 MiB text-byte bounds
//! are enforced together.

use crate::hash::compute_file_hash;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Maximum number of distinct paths tracked at once (LRU eviction).
pub const DEFAULT_MAX_PATHS: usize = 30;
/// Maximum full-file text bytes retained across all paths and versions.
pub const DEFAULT_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Maximum full-file versions retained per path (oldest dropped first).
pub const DEFAULT_MAX_VERSIONS_PER_PATH: usize = 4;

/// One full-file version observed at a point in time.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// Canonicalized path this version belongs to.
    pub path: PathBuf,
    /// Full normalized (LF, no BOM) file text as observed.
    pub text: String,
    /// Content-derived tag for [`Snapshot::text`].
    pub hash: String,
    /// Monotonic recency counter (higher = more recent). NOT wall-clock.
    pub recorded_at: u64,
    /// 1-indexed line ranges a producer actually displayed under this tag,
    /// stored as merged `(start, end)` inclusive pairs. Empty means "no
    /// provenance recorded".
    pub seen_lines: Vec<(usize, usize)>,
}

impl Snapshot {
    /// Whether line `n` (1-indexed) was recorded as seen.
    pub fn has_seen(&self, n: usize) -> bool {
        self.seen_lines.iter().any(|&(s, e)| s <= n && n <= e)
    }

    /// Whether every line in `start..=end` was recorded as seen.
    pub fn has_seen_range(&self, start: usize, end: usize) -> bool {
        (start..=end).all(|n| self.has_seen(n))
    }
}

/// Merge inclusive `(start, end)` ranges into `ranges`, coalescing overlaps.
fn merge_ranges(
    ranges: &mut Vec<(usize, usize)>,
    incoming: impl IntoIterator<Item = (usize, usize)>,
) {
    for (s, e) in incoming {
        if s == 0 || e < s {
            continue;
        }
        ranges.push((s, e));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(s, e) in ranges.iter() {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + 1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    *ranges = merged;
}

/// In-memory snapshot store backed by an LRU of per-path version histories.
///
/// Recording byte-identical content refreshes recency and reuses the existing
/// tag (read fusion); recording new content pushes a fresh version onto the
/// front of the path history. Two distinct texts that collide on the short
/// 4-hex tag are retained as separate versions.
/// Cloning gives preflight callers an independent history and LRU view.
#[derive(Clone)]
pub struct SnapshotStore {
    /// Where relative paths start.
    folder: PathBuf,
    max_bytes: usize,
    max_paths: usize,
    max_versions_per_path: usize,
    /// Per-path version history; index 0 is the head (most recent).
    versions: std::collections::HashMap<PathBuf, Vec<Snapshot>>,
    /// LRU recency order: front = most-recently used.
    recency: VecDeque<PathBuf>,
    /// Monotonic counter feeding `recorded_at`.
    counter: u64,
}

impl Default for SnapshotStore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_PATHS, DEFAULT_MAX_VERSIONS_PER_PATH)
    }
}

impl SnapshotStore {
    /// Create a store with explicit bounds.
    pub fn new(max_paths: usize, max_versions_per_path: usize) -> Self {
        Self::with_byte_limit(max_paths, max_versions_per_path, DEFAULT_MAX_BYTES)
    }

    /// Create a store with explicit path, version and retained-text byte bounds.
    /// A version larger than `max_bytes` is not cached, but still returns its
    /// content tag; exact-tag edits remain valid without stale recovery.
    pub fn with_byte_limit(
        max_paths: usize,
        max_versions_per_path: usize,
        max_bytes: usize,
    ) -> Self {
        SnapshotStore {
            folder: PathBuf::new(),
            max_bytes,
            max_paths: max_paths.max(1),
            max_versions_per_path: max_versions_per_path.max(1),
            versions: std::collections::HashMap::new(),
            recency: VecDeque::new(),
            counter: 0,
        }
    }

    /// Fork temporary patch-validation history without evicting recovery inputs.
    ///
    /// Session limits must not discard original or intermediate tags while a
    /// single patch is still being validated. This private fork retains every
    /// staged version until dropped; its extra memory scales with the patch.
    /// Never publish it as the session store: record only committed writes in
    /// the original, bounded store instead.
    pub fn clone_for_preflight(&self) -> Self {
        let mut fork = self.clone();
        fork.max_paths = usize::MAX;
        fork.max_versions_per_path = usize::MAX;
        fork.max_bytes = usize::MAX;
        fork
    }

    /// From now on relative paths start in `folder`, so that a file has one history
    /// under all its names.
    pub fn resolve_in(&mut self, folder: &Path) {
        self.folder = folder.to_path_buf();
    }

    /// Canonicalize a path so `/tmp` vs symlinked spellings fuse. Falls back to the
    /// raw path when the filesystem lookup fails (e.g. the file does not exist yet).
    fn key(&self, path: &str) -> PathBuf {
        let path = self.folder.join(path);
        std::fs::canonicalize(&path).unwrap_or(path)
    }

    fn touch_recency(&mut self, key: &Path) {
        if let Some(pos) = self.recency.iter().position(|p| p == key) {
            self.recency.remove(pos);
        }
        self.recency.push_front(key.to_path_buf());
        while self.recency.len() > self.max_paths {
            if let Some(evicted) = self.recency.pop_back() {
                self.versions.remove(&evicted);
            }
        }
    }

    /// Record the full normalized text of `path` and return its content tag.
    /// `seen_lines` (optional) are inclusive 1-indexed ranges the producer
    /// displayed; they merge into the version's provenance across reads of
    /// identical text.
    pub fn record(
        &mut self,
        path: &str,
        full_text: &str,
        seen_lines: impl IntoIterator<Item = (usize, usize)>,
    ) -> String {
        let hash = compute_file_hash(full_text);
        if full_text.len() > self.max_bytes {
            return hash;
        }
        let key = self.key(path);
        self.counter += 1;
        let stamp = self.counter;

        let seen: Vec<(usize, usize)> = seen_lines.into_iter().collect();
        self.touch_recency(&key);
        let history = self.versions.entry(key.clone()).or_default();

        // Dedup requires full-text equality, not just tag equality.
        if let Some(pos) = history
            .iter()
            .position(|v| v.hash == hash && v.text == full_text)
        {
            let mut existing = history.remove(pos);
            existing.recorded_at = stamp;
            merge_ranges(&mut existing.seen_lines, seen);
            history.insert(0, existing);
            return hash;
        }

        let mut snap = Snapshot {
            path: key,
            text: full_text.to_string(),
            hash: hash.clone(),
            recorded_at: stamp,
            seen_lines: Vec::new(),
        };
        merge_ranges(&mut snap.seen_lines, seen);
        history.insert(0, snap);
        history.truncate(self.max_versions_per_path);
        // Reclaim least-recently-used paths first, oldest versions first within
        // a path. The just-recorded version always fits and survives.
        while self.total_bytes() > self.max_bytes {
            let key = self
                .recency
                .back()
                .expect("snapshot recency missing")
                .clone();
            let history = self
                .versions
                .get_mut(&key)
                .expect("snapshot history missing");
            history.pop();
            if history.is_empty() {
                self.versions.remove(&key);
                self.recency.pop_back();
            }
        }
        hash
    }

    /// Most-recently recorded version for `path`, or `None`.
    pub fn head(&self, path: &str) -> Option<&Snapshot> {
        let key = self.key(path);
        self.versions.get(&key).and_then(|h| h.first())
    }

    /// Recorded version for `path` whose tag equals `hash`, or `None`. When two
    /// distinct texts collide on the tag, returns the most-recently recorded.
    pub fn by_hash(&self, path: &str, hash: &str) -> Option<&Snapshot> {
        let key = self.key(path);
        self.versions
            .get(&key)
            .and_then(|h| h.iter().find(|v| v.hash == hash))
    }

    /// Recorded version for `path` whose text equals `full_text`, or `None`.
    pub fn by_content(&self, path: &str, full_text: &str) -> Option<&Snapshot> {
        let key = self.key(path);
        self.versions
            .get(&key)
            .and_then(|h| h.iter().find(|v| v.text == full_text))
    }

    /// Whether the store has ever seen `hash` for `path` (drives
    /// `hash_recognized` in a mismatch).
    pub fn recognizes(&self, path: &str, hash: &str) -> bool {
        self.by_hash(path, hash).is_some()
    }

    /// Drop the version history for a single path.
    pub fn invalidate(&mut self, path: &str) {
        let key = self.key(path);
        self.versions.remove(&key);
        if let Some(pos) = self.recency.iter().position(|p| p == &key) {
            self.recency.remove(pos);
        }
    }

    /// Drop every version history.
    pub fn clear(&mut self) {
        self.versions.clear();
        self.recency.clear();
    }

    /// Retained full-file text bytes (not allocator or metadata overhead).
    pub fn total_bytes(&self) -> usize {
        self.versions.values().flatten().map(|v| v.text.len()).sum()
    }

    /// Number of distinct paths currently tracked.
    pub fn tracked_paths(&self) -> usize {
        self.versions.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Component;

    #[test]
    fn merge_ranges_coalesces_inclusive_neighbors_and_sorts_disjoint_ranges() {
        let mut ranges = vec![(8, 9), (1, 2)];
        merge_ranges(&mut ranges, [(3, 5), (5, 7), (12, 12), (0, 4), (9, 8)]);
        assert_eq!(ranges, [(1, 9), (12, 12)]);
    }

    #[test]
    fn seen_queries_respect_inclusive_edges_and_empty_provenance() {
        let mut store = SnapshotStore::new(2, 4);
        store.record("seen.rs", "one\ntwo\nthree\nfour\nfive", [(2, 4)]);
        let snapshot = store.head("seen.rs").unwrap();
        assert!(snapshot.has_seen(2));
        assert!(snapshot.has_seen(4));
        assert!(!snapshot.has_seen(1));
        assert!(!snapshot.has_seen(5));
        assert!(snapshot.has_seen_range(2, 4));
        assert!(!snapshot.has_seen_range(1, 2));
        assert!(!snapshot.has_seen_range(4, 5));

        store.record("empty.rs", "text", []);
        let empty = store.head("empty.rs").unwrap();
        assert!(empty.seen_lines.is_empty());
        assert!(!empty.has_seen(1));
        assert!(!empty.has_seen_range(1, 1));
    }

    #[test]
    fn fifth_version_evicts_oldest_and_recorded_at_increases() {
        let mut store = SnapshotStore::new(2, 4);
        let mut stamps = Vec::new();
        for i in 0..4 {
            store.record("versions.rs", &format!("v{i}"), []);
            stamps.push(store.head("versions.rs").unwrap().recorded_at);
        }
        assert!(store.by_content("versions.rs", "v0").is_some());
        store.record("versions.rs", "v4", []);
        stamps.push(store.head("versions.rs").unwrap().recorded_at);
        assert!(stamps.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(store.by_content("versions.rs", "v0").is_none());
        for version in 1..=4 {
            assert!(store
                .by_content("versions.rs", &format!("v{version}"))
                .is_some());
        }
        assert_eq!(store.head("versions.rs").unwrap().text, "v4");
    }

    #[test]
    fn path_limit_evicts_least_recently_recorded_path() {
        let mut store = SnapshotStore::new(2, 4);
        store.record("old.rs", "old", []);
        store.record("recent.rs", "recent", []);
        store.record("old.rs", "old refreshed", []);
        store.record("new.rs", "new", []);
        assert!(store.head("recent.rs").is_none());
        assert!(store.head("old.rs").is_some());
        assert!(store.head("new.rs").is_some());
        assert_eq!(store.tracked_paths(), 2);
    }

    #[test]
    fn byte_limit_evicts_old_versions_until_within_bound() {
        let mut store = SnapshotStore::with_byte_limit(4, 4, 8);
        store.record("a.rs", "aaa", []);
        store.record("a.rs", "bbbb", []);
        store.record("a.rs", "ccccc", []);
        assert!(store.total_bytes() <= 8);
        assert!(store.by_content("a.rs", "aaa").is_none());
        assert!(store.by_content("a.rs", "bbbb").is_none());
        assert_eq!(store.head("a.rs").unwrap().text, "ccccc");
        assert_eq!(store.total_bytes(), 5);
    }

    #[test]
    fn invalidate_and_clear_update_entries_and_accounting() {
        let mut store = SnapshotStore::new(4, 4);
        store.record("a.rs", "aaa", []);
        store.record("b.rs", "bbbb", []);
        store.invalidate("a.rs");
        assert!(store.head("a.rs").is_none());
        assert_eq!(store.tracked_paths(), 1);
        assert_eq!(store.total_bytes(), 4);
        store.clear();
        assert!(store.head("b.rs").is_none());
        assert_eq!(store.tracked_paths(), 0);
        assert_eq!(store.total_bytes(), 0);
    }

    /// Unique scratch directory under the system temp dir, mirroring the
    /// ocean-oauth store test fixture pattern. `tag` keeps parallel tests
    /// from colliding; the process id keeps concurrent runs apart.
    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ocean-hashline-snapshot-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[cfg(unix)]
    #[test]
    fn key_fuses_symlink_spelling_with_real_file() {
        let dir = scratch_dir("symlink");
        let real = dir.join("real.rs");
        fs::write(&real, "text").expect("write real file");
        let link = dir.join("link.rs");
        std::os::unix::fs::symlink(&real, &link).expect("create symlink");
        assert_eq!(
            SnapshotStore::default().key(link.to_str().unwrap()),
            SnapshotStore::default().key(real.to_str().unwrap())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_fuses_dir_dotdot_spelling_with_direct_path() {
        let dir = scratch_dir("dotdot");
        fs::create_dir_all(dir.join("sub")).expect("create subdirectory");
        let direct = dir.join("file.rs");
        fs::write(&direct, "text").expect("write file");
        let dotted = dir.join("sub").join("..").join("file.rs");
        assert!(dotted.components().any(|c| c == Component::ParentDir));
        let key = SnapshotStore::default().key(dotted.to_str().unwrap());
        assert_eq!(key, SnapshotStore::default().key(direct.to_str().unwrap()));
        assert!(!key.components().any(|c| c == Component::ParentDir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_relative_and_an_absolute_name_share_one_history() {
        let dir = std::env::temp_dir();
        let name = format!("ocean-hashline-names-{}", std::process::id());
        let mut store = SnapshotStore::default();
        store.resolve_in(&dir);
        store.record(&name, "text\n", [(1, 1)]);
        let absolute = dir.join(&name);
        let head = store.head(absolute.to_str().unwrap()).unwrap();
        assert_eq!(head.text, "text\n");
    }

    #[test]
    fn key_missing_path_falls_back_to_raw_path() {
        let dir = scratch_dir("missing");
        let missing = dir.join("never-created.rs");
        let raw = missing.to_str().unwrap();
        assert_eq!(SnapshotStore::default().key(raw), PathBuf::from(raw));
        let _ = fs::remove_dir_all(&dir);
    }

    fn lru_order(names: &[&str]) -> std::collections::VecDeque<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn touch_recency_retouch_moves_path_to_front_without_duplicates() {
        let mut store = SnapshotStore::new(2, 4);
        store.touch_recency(Path::new("lru-a.rs"));
        store.touch_recency(Path::new("lru-b.rs"));
        store.touch_recency(Path::new("lru-a.rs"));
        assert_eq!(store.recency, lru_order(&["lru-a.rs", "lru-b.rs"]));
    }

    #[test]
    fn touch_recency_past_max_paths_evicts_oldest_path_versions() {
        let mut store = SnapshotStore::new(2, 4);
        store.record("lru-a.rs", "a", []);
        store.record("lru-b.rs", "b", []);
        store.touch_recency(Path::new("lru-a.rs"));
        assert_eq!(store.recency, lru_order(&["lru-a.rs", "lru-b.rs"]));

        store.touch_recency(Path::new("lru-c.rs"));
        assert_eq!(store.recency, lru_order(&["lru-c.rs", "lru-a.rs"]));
        assert!(store.versions.contains_key(Path::new("lru-a.rs")));
        assert!(!store.versions.contains_key(Path::new("lru-b.rs")));
    }

    #[test]
    fn touch_recency_zero_max_paths_clamps_to_one_surviving_path() {
        let mut store = SnapshotStore::new(0, 4);
        store.record("lru-a.rs", "a", []);
        store.record("lru-b.rs", "b", []);
        assert_eq!(store.recency, lru_order(&["lru-b.rs"]));
        assert_eq!(store.versions.len(), 1);
        assert!(store.versions.contains_key(Path::new("lru-b.rs")));
    }
}
