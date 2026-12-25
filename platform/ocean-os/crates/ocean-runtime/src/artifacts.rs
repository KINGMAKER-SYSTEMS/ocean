//! Session-scoped artifact store for output-meta + artifact spill (W3).
//!
//! When a tool returns an output larger than the spill threshold, the agent
//! only keeps a truncated HEAD in context (see `capability::SpillingTool`) and
//! the FULL output is *spilled* here as an artifact. The model reads it back on
//! demand via `read artifact://<id>` (resolved in `tools::read`). Nothing is
//! lost while retained; context stays small. A store without a durable root is
//! ephemeral: references from a discarded store fail closed rather than
//! resolving in a fresh store. With a [`DurableArtifacts`] root the exact
//! session bytes survive runtime restarts; identity is still never aliased,
//! because the random namespace is minted per store.
//!
//! The store lives on `BuiltinProvider`, keyed by session id, exactly like the
//! hashline `SnapshotStore` — a `read` in one turn and a spill in another share
//! one store until idle-session LRU eviction or daemon restart. Active tool
//! handles pin the session bundle against eviction.
//!
//! Bounds: the store is capped by total bytes (`MAX_TOTAL_BYTES`, ~8 MiB) and by
//! entry count (`MAX_ENTRIES`, 64). When either is exceeded the oldest artifact
//! is evicted first. A single artifact larger than the byte cap is kept anyway
//! (the model must be able to read back the thing the notice pointed it at) —
//! the byte cap only evicts *older* entries, never the sole/just-added one.
//!
//! Turn-pinned entries (minimizer M2): an active agent run may pin the exact raw
//! text behind a provider-only minimized projection through a [`PinBudget`].
//! Pinned entries are skipped by ordinary eviction until their
//! [`ArtifactLease`] drops, bounded per run by [`MAX_PINNED_ENTRIES_PER_RUN`] and
//! [`MAX_PINNED_BYTES_PER_RUN`]; dropping a lease immediately reapplies normal
//! eviction. Pins never outlive the in-memory store and are never persisted;
//! a durable root publishes only finalized artifacts, never an active pin.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Total bytes retained across all artifacts in one session before the oldest
/// are evicted. ~8 MiB — generous for a handful of big tool dumps, bounded so a
/// runaway session can't grow the store without limit.
pub const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Max number of artifacts retained in one session before the oldest is
/// evicted, independent of byte size.
pub const MAX_ENTRIES: usize = 64;

/// Max artifacts one active run may hold pinned at once (minimizer M2).
pub const MAX_PINNED_ENTRIES_PER_RUN: usize = 32;

/// Max original bytes one active run may hold pinned at once (minimizer M2).
pub const MAX_PINNED_BYTES_PER_RUN: usize = 1024 * 1024;

/// Largest artifact body the durable writer will publish. A spill larger than
/// this stays in memory only: the session keeps reading it back this run, and
/// the notice that pointed at it never survives the restart it would be lost
/// at. Matches the in-memory byte cap so an evictable entry is always writable.
pub const MAX_DURABLE_ENTRY_BYTES: usize = MAX_TOTAL_BYTES;

/// Floor and ceiling for the durable retention horizon, in seconds.
pub const MIN_DURABLE_RETENTION_SECS: u64 = 60;
pub const MAX_DURABLE_RETENTION_SECS: u64 = 7 * 24 * 60 * 60;

/// Default durable retention horizon: one day.
pub const DEFAULT_DURABLE_RETENTION_SECS: u64 = 24 * 60 * 60;

/// Directory name under an owned state root holding session artifact bodies.
pub const DURABLE_ARTIFACTS_DIR: &str = "artifacts";

/// Longest session id accepted as a directory name. Ocean session ids are
/// UUIDs; the bound only keeps a hostile or garbage id from becoming a deep or
/// oversized path component.
const MAX_SESSION_ID_BYTES: usize = 128;

/// One spilled tool output.
#[derive(Debug, Clone)]
pub struct Artifact {
    /// Opaque id (`a<store nonce>-<sequence>`), the token in `read artifact://<id>`.
    pub id: String,
    /// Name of the tool whose output this is (`read`, `bash`, …). Diagnostic.
    pub tool: String,
    /// Monotonic creation counter (NOT wall-clock) — the eviction/order key.
    pub created_seq: u64,
    /// The exact, untruncated output bytes.
    pub bytes: Vec<u8>,
}

impl Artifact {
    /// Borrow the body as text only when it is valid UTF-8.
    pub fn text(&self) -> Option<&str> {
        std::str::from_utf8(&self.bytes).ok()
    }
}

/// Session-scoped, bounded, in-memory store of spilled outputs.
#[derive(Debug)]
pub struct ArtifactStore {
    /// id → artifact.
    entries: HashMap<String, Artifact>,
    /// Insertion order of live ids, oldest at the front — the eviction queue.
    order: VecDeque<String>,
    /// Random namespace prevents stale references from aliasing a fresh store.
    nonce: uuid::Uuid,
    /// Store-local creation/order counter; also supplies standalone ID suffixes.
    seq: u64,
    /// Provider-wide IDs survive session cache eviction without retaining bodies.
    id_counter: Option<Arc<AtomicU64>>,
    /// Running sum of `bytes.len()` across live entries.
    total_bytes: usize,
    max_total_bytes: usize,
    max_entries: usize,
    /// Ids held by a live [`ArtifactLease`]; ordinary eviction skips them.
    pinned: HashSet<String>,
    /// Durable root backing this session, when the runtime was given one.
    durable: Option<DurableArtifacts>,
    /// The hashes of the source files whose outline the session has.
    outlined: HashSet<[u8; 32]>,
}

impl Default for ArtifactStore {
    fn default() -> Self {
        Self::new(MAX_TOTAL_BYTES, MAX_ENTRIES)
    }
}

impl ArtifactStore {
    /// Build a store with explicit bounds. `new(MAX_TOTAL_BYTES, MAX_ENTRIES)`
    /// is the production shape; tests use tight bounds to exercise eviction.
    pub fn new(max_total_bytes: usize, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            nonce: uuid::Uuid::new_v4(),
            seq: 0,
            id_counter: None,
            total_bytes: 0,
            max_total_bytes,
            max_entries,
            pinned: HashSet::new(),
            durable: None,
            outlined: HashSet::new(),
        }
    }

    /// Remember that the session gets the outline of a source file. Returns whether
    /// it has none yet.
    pub(crate) fn is_new_outline(&mut self, version: [u8; 32]) -> bool {
        self.outlined.insert(version)
    }

    /// Use provider-wide artifact IDs so recreating an evicted session cannot
    /// alias a URI retained in that session's transcript to unrelated new output.
    pub(crate) fn with_id_counter(id_counter: Arc<AtomicU64>) -> Self {
        Self {
            id_counter: Some(id_counter),
            ..Self::default()
        }
    }

    /// Back this session's store with private durable state under `root`.
    /// Finalized artifacts are published there and a recreated store recovers
    /// the session's retained bytes on first use. A store with no root stays
    /// ephemeral, exactly as before.
    pub(crate) fn with_durable(mut self, root: &Path, session_id: &str) -> Self {
        self.durable = DurableArtifacts::new(root, session_id);
        self.recover();
        self
    }

    /// Whether this store publishes to durable state.
    pub fn is_durable(&self) -> bool {
        self.durable.is_some()
    }

    /// Load the session's retained artifacts from durable state into this
    /// (normally fresh) store. An unreadable root leaves the store
    /// empty: every prior reference then reports unavailable rather than resolving
    /// to unrelated bytes. The random namespace is unchanged, so a loaded id
    /// is only ever its own exact bytes.
    fn recover(&mut self) {
        let Some(durable) = &self.durable else {
            return;
        };
        let entries = match durable.load() {
            Ok(entries) => entries,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        error = %error,
                        "artifact recovery unavailable; spilled outputs start empty"
                    );
                }
                return;
            }
        };
        for artifact in entries {
            // Preserve the durable eviction key across recoveries.
            self.seq = self.seq.max(artifact.created_seq);
            self.total_bytes += artifact.bytes.len();
            self.order.push_back(artifact.id.clone());
            self.entries.insert(artifact.id.clone(), artifact);
        }
        self.evict();
        // Recovery may run on a fresh store; nothing new is published here.
    }

    /// Spill `text` produced by `tool`, returning the new artifact id. Enforces
    /// the count + byte bounds afterwards, evicting oldest-first.
    pub fn put(&mut self, tool: impl Into<String>, text: impl Into<String>) -> String {
        self.put_bytes(tool, text.into().into_bytes())
    }

    /// Spill exact bytes, including bodies that are not valid UTF-8.
    pub fn put_bytes(&mut self, tool: impl Into<String>, bytes: Vec<u8>) -> String {
        self.insert_bytes(tool.into(), bytes, false)
    }

    /// Publish a completed capture only if it fits the retention budget and
    /// durable publication (when configured) succeeds.
    pub(crate) fn put_capture(&mut self, tool: &str, bytes: Vec<u8>) -> Option<String> {
        if bytes.len() > self.max_total_bytes || self.max_entries == 0 {
            return None;
        }
        let id = self.insert_bytes(tool.into(), bytes, true);
        self.pinned.remove(&id);
        let artifact = self.entries.get(&id)?;
        if let Some(durable) = &self.durable {
            if durable.write(artifact).is_err() {
                let _ = durable.remove(&id);
                let artifact = self.entries.remove(&id)?;
                self.total_bytes -= artifact.bytes.len();
                self.order.retain(|entry| entry != &id);
                return None;
            }
        }
        Some(id)
    }

    fn insert_bytes(&mut self, tool: String, bytes: Vec<u8>, pin: bool) -> String {
        self.seq += 1;
        let id_seq = self.id_counter.as_ref().map_or(self.seq, |counter| {
            counter.fetch_add(1, Ordering::Relaxed) + 1
        });
        let id = format!("a{}-{id_seq}", self.nonce.simple());
        let body_len = bytes.len();
        let artifact = Artifact {
            id: id.clone(),
            tool,
            created_seq: self.seq,
            bytes,
        };
        self.total_bytes += body_len;
        self.entries.insert(id.clone(), artifact);
        self.order.push_back(id.clone());
        if pin {
            self.pinned.insert(id.clone());
        }
        self.evict();
        // Only a finalized artifact reaches durable state. A pinned entry is
        // still owned by its active run; it publishes when the lease drops.
        if !pin {
            self.persist(&id);
        }
        id
    }

    /// Write one live, unpinned artifact to durable state, or remove it there
    /// when it is no longer live. A failed write removes the partial entry so
    /// the next restart reports the artifact missing instead of serving a
    /// truncated body. Never panics: durable state is a recovery aid, and the
    /// in-memory artifact stays readable for the rest of this run either way.
    fn persist(&mut self, id: &str) {
        let Some(durable) = self.durable.clone() else {
            return;
        };
        if !self.pinned.contains(id) {
            if let Some(artifact) = self.entries.get(id) {
                if let Err(error) = durable.write(artifact) {
                    tracing::warn!(error = %error, "artifact persistence failed");
                }
                return;
            }
        }
        // Not live (or still pinned): nothing finalized may remain on disk for
        // it. Unpinning republishes; eviction removes.
        if let Err(error) = durable.remove(id) {
            tracing::warn!(error = %error, "artifact removal failed");
        }
    }

    /// Whether `id` is currently held by a live [`ArtifactLease`].
    pub fn is_pinned(&self, id: &str) -> bool {
        self.pinned.contains(id)
    }

    /// Number of artifacts currently held by live leases.
    pub fn pinned_len(&self) -> usize {
        self.pinned.len()
    }

    fn unpin(&mut self, id: &str) {
        if self.pinned.remove(id) {
            self.evict();
            // The lease ended: publish the entry if it is still live, or drop
            // its durable copy if eviction just removed it.
            self.persist(id);
        }
    }

    /// Fetch an artifact by id.
    pub fn get(&self, id: &str) -> Option<&Artifact> {
        self.entries.get(id)
    }

    /// All live artifacts, oldest first.
    pub fn list(&self) -> Vec<&Artifact> {
        self.order
            .iter()
            .filter_map(|id| self.entries.get(id))
            .collect()
    }

    /// Number of live artifacts.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the store holds no artifacts.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total retained bytes across live artifacts.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Enforce bounds: drop oldest entries until under the count cap, then under
    /// the byte cap. The byte cap never evicts the last remaining entry — a lone
    /// artifact bigger than the cap is kept so the model can still read it back.
    /// Pinned entries are skipped; they may hold the store above its ordinary
    /// targets only within the explicit per-run pin bounds.
    fn evict(&mut self) {
        while self.entries.len() > self.max_entries {
            if !self.pop_oldest() {
                break;
            }
        }
        while self.total_bytes > self.max_total_bytes && self.entries.len() > 1 {
            if !self.pop_oldest() {
                break;
            }
        }
    }

    /// Remove the oldest live, unpinned artifact other than the newest one.
    /// Returns false if nothing is evictable (only the newest entry remains or
    /// every older entry is pinned). Never evicting the newest entry keeps the
    /// just-added artifact reachable even when pins hold older bytes.
    fn pop_oldest(&mut self) -> bool {
        let mut index = 0;
        while index + 1 < self.order.len() {
            if self.pinned.contains(&self.order[index]) {
                index += 1;
                continue;
            }
            let id = self.order.remove(index).expect("index is in bounds");
            if let Some(a) = self.entries.remove(&id) {
                self.total_bytes = self.total_bytes.saturating_sub(a.bytes.len());
                // Retention: an evicted artifact is gone everywhere, so a stale
                // reference reports missing instead of outliving its session.
                if let Some(durable) = self.durable.clone() {
                    let _ = durable.remove(&id);
                }
                return true;
            }
            // Stale id (shouldn't happen — order and entries stay in lockstep);
            // skip and keep looking.
        }
        false
    }
}

/// Private durable state for one session's artifacts: a bounded byte-oriented
/// writer and reader under a runtime-owned root.
///
/// Layout: `<root>/artifacts/<session-id>/<artifact-id>` — one file per
/// finalized artifact, body only, so the exact bytes round-trip regardless of
/// content (CRLF, trailing newlines, invalid UTF-8). Session ids and artifact
/// ids are validated as single opaque path components before any path is built,
/// so neither a model-supplied reference nor a hostile id can escape the root.
///
/// Binding: a recovered artifact keeps its exact id and its recorded session
/// scope. The random namespace in every id is minted per store, so a
/// reference from another session or an earlier run resolves only to its own
/// bytes or not at all.
///
/// Recovery outcomes are explicit: a well-formed id with no body is `NotFound`,
/// an unreadable root is `Unavailable`, and an id past the retention horizon
/// reports expired. Every failure removes nothing else.
///
/// Bounds: each body is at most [`MAX_DURABLE_ENTRY_BYTES`] (a larger artifact
/// is never published and is refused on load); retention is bounded by
/// [`DEFAULT_DURABLE_RETENTION_SECS`] unless a caller sets a tighter one, and a
/// load that would exceed the store's own caps applies the same oldest-first
/// eviction as the in-memory store.
#[derive(Debug, Clone)]
pub struct DurableArtifacts {
    session_dir: PathBuf,
    retention: std::time::Duration,
}

/// Why a durable artifact could not be recovered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DurableReadError {
    /// The id is well formed but no finalized body exists for this session.
    NotFound,
    /// The artifact existed but is older than the retention horizon.
    Expired,
    /// The backing state could not be read; the string is diagnostic only.
    Unavailable(String),
}

impl std::fmt::Display for DurableReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DurableReadError::NotFound => f.write_str("artifact not found"),
            DurableReadError::Expired => f.write_str("artifact expired"),
            DurableReadError::Unavailable(reason) => write!(f, "artifact unavailable: {reason}"),
        }
    }
}

impl std::error::Error for DurableReadError {}

/// Accept `value` as a single opaque path component: non-empty, at most
/// `max` bytes, and restricted to the id alphabet already enforced for
/// `artifact://` references. This is the only validation every durable path
/// component receives, so the filesystem never sees a separator, a `..`, or a
/// non-ASCII byte in an id position.
fn valid_id_component(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !value.starts_with('.')
        && !value.ends_with('.')
}

fn artifact_id_file(id: &str) -> PathBuf {
    PathBuf::from(format!("{id}{ARTIFACT_SUFFIX}"))
}

/// On-disk frame for one finalized artifact:
///
/// ```text
/// "OCEANART1" | u32 header length (little-endian) | JSON header | body bytes … EOF
/// ```
///
/// The header carries the id, tool name and creation counter; the body is the
/// exact artifact bytes to EOF — never transcoded — so CRLF, trailing
/// newlines and invalid UTF-8 all round-trip byte-for-byte.
const RECORD_MAGIC: &[u8; 9] = b"OCEANART1";

/// Largest accepted header: ids are bounded, so a corrupt length can never
/// make the reader allocate unboundedly.
const MAX_RECORD_HEADER_BYTES: usize = 4 * 1024;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct DurableRecordHeader {
    id: String,
    tool: String,
    created_seq: u64,
}

fn encode_record(artifact: &Artifact) -> Vec<u8> {
    let header = serde_json::to_vec(&DurableRecordHeader {
        id: artifact.id.clone(),
        tool: artifact.tool.clone(),
        created_seq: artifact.created_seq,
    })
    .expect("artifact header serializes");
    let mut bytes =
        Vec::with_capacity(RECORD_MAGIC.len() + 4 + header.len() + artifact.bytes.len());
    bytes.extend_from_slice(RECORD_MAGIC);
    bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(&artifact.bytes);
    bytes
}

/// Parse one durable frame. Returns `None` for anything truncated, oversized
/// or not produced by this writer; the caller then refuses the entry.
fn decode_record(bytes: &[u8]) -> Option<Artifact> {
    if bytes.len() < RECORD_MAGIC.len() + 4 || bytes[..RECORD_MAGIC.len()] != *RECORD_MAGIC {
        return None;
    }
    let header_len = u32::from_le_bytes(
        bytes[RECORD_MAGIC.len()..RECORD_MAGIC.len() + 4]
            .try_into()
            .ok()?,
    ) as usize;
    if header_len == 0 || header_len > MAX_RECORD_HEADER_BYTES {
        return None;
    }
    let header_start = RECORD_MAGIC.len() + 4;
    let header_end = header_start.checked_add(header_len)?;
    if bytes.len() < header_end {
        return None;
    }
    let header: DurableRecordHeader =
        serde_json::from_slice(&bytes[header_start..header_end]).ok()?;
    if !DurableArtifacts::accepts(&header.id) {
        return None;
    }
    Some(Artifact {
        id: header.id,
        tool: header.tool,
        created_seq: header.created_seq,
        bytes: bytes[header_end..].to_vec(),
    })
}

impl DurableArtifacts {
    /// Open the session's durable root. `root` is runtime-owned state; the
    /// session directory is created lazily on first write. `None` for a
    /// session id that is not a single bounded opaque component: such a
    /// session keeps the ephemeral store rather than a mangled path.
    pub fn new(root: &Path, session_id: &str) -> Option<Self> {
        if !valid_id_component(session_id, MAX_SESSION_ID_BYTES) {
            return None;
        }
        Some(Self {
            session_dir: root.join(DURABLE_ARTIFACTS_DIR).join(session_id),
            retention: std::time::Duration::from_secs(DEFAULT_DURABLE_RETENTION_SECS),
        })
    }

    /// Whether a modification time is inside the retention horizon. An
    /// unreadable mtime is treated as retained: never delete on a doubt.
    fn retained(&self, modified: Option<std::time::SystemTime>) -> bool {
        modified.is_none_or(|modified| {
            std::time::SystemTime::now()
                .duration_since(modified)
                .map(|age| age <= self.retention)
                .unwrap_or(true)
        })
    }

    /// Tighten (or relax, within the documented ceiling) the retention horizon.
    pub fn with_retention(mut self, secs: u64) -> Self {
        self.retention = std::time::Duration::from_secs(
            secs.clamp(MIN_DURABLE_RETENTION_SECS, MAX_DURABLE_RETENTION_SECS),
        );
        self
    }

    /// The session directory this writer owns.
    pub fn session_dir(&self) -> &Path {
        &self.session_dir
    }

    /// Whether `id` may name a durable artifact at all. A legacy or malformed
    /// id is refused here, before any filesystem access.
    fn accepts(id: &str) -> bool {
        valid_id_component(id, 128)
    }

    /// Publish one finalized artifact: write a temp sibling, fsync it, rename
    /// it over the final name, then fsync the directory so a crash mid-write
    /// can never publish a partial body. Oversized or invalid entries are
    /// refused before anything is created.
    pub fn write(&self, artifact: &Artifact) -> std::io::Result<()> {
        if !Self::accepts(&artifact.id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "artifact id is not a valid opaque token",
            ));
        }
        if artifact.bytes.len() > MAX_DURABLE_ENTRY_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "artifact exceeds the durable entry size bound",
            ));
        }
        std::fs::create_dir_all(&self.session_dir)?;
        let target = self.session_dir.join(artifact_id_file(&artifact.id));
        let tmp = self.session_dir.join(format!(
            ".{}.tmp-{}",
            artifact_id_file(&artifact.id).display(),
            uuid::Uuid::new_v4().simple()
        ));
        let result = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            let written = file.write_all(&encode_record(artifact));
            let synced = written.and_then(|_| file.sync_all());
            drop(file);
            synced?;
            fsync_directory(&self.session_dir).and_then(|_| {
                std::fs::rename(&tmp, &target)?;
                fsync_directory(&self.session_dir)
            })
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Remove one durable artifact. A missing file is success: the invariant
    /// is "no body remains", not "a unlink happened".
    fn remove(&self, id: &str) -> std::io::Result<()> {
        if !Self::accepts(id) {
            return Ok(());
        }
        match std::fs::remove_file(self.session_dir.join(artifact_id_file(id))) {
            Ok(()) => fsync_directory(&self.session_dir),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Read every retained body for this session, oldest first by recorded
    /// creation order, applying retention and the entry size bound. Unreadable
    /// single entries are skipped with a warning rather than failing the whole
    /// recovery. Expired bodies become empty, expired files (bounded to
    /// MAX_ENTRIES markers) so direct reads still report `Expired` after restart.
    pub fn load(&self) -> std::io::Result<Vec<Artifact>> {
        let mut entries: Vec<Artifact> = Vec::new();
        let mut expired = Vec::new();
        let read_dir = std::fs::read_dir(&self.session_dir)?;
        for entry in read_dir {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::warn!(error = %error, "artifact recovery skipped an unreadable entry");
                    continue;
                }
            };
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str());
            let Some(id) = name.and_then(|name| name.strip_suffix(ARTIFACT_SUFFIX)) else {
                // Temp siblings of an interrupted write carry no finalized body.
                continue;
            };
            if !Self::accepts(id) {
                continue;
            }
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(error) => {
                    tracing::warn!(error = %error, "artifact recovery skipped an unreadable entry");
                    continue;
                }
            };
            if !meta.is_file() {
                continue;
            }
            if !self.retained(meta.modified().ok()) {
                // Retain only expiration metadata, not the expired payload.
                // Preserve the old mtime: direct reads check it before decoding.
                if meta.len() != 0 {
                    if let Ok(modified) = meta.modified() {
                        let result = (|| -> std::io::Result<()> {
                            let file = std::fs::OpenOptions::new().write(true).open(&path)?;
                            file.set_len(0)?;
                            file.set_modified(modified)?;
                            file.sync_all()
                        })();
                        if let Err(error) = result {
                            tracing::warn!(%error, "artifact expiration cleanup failed");
                        }
                    }
                }
                expired.push((meta.modified().ok(), id.to_string()));
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    tracing::warn!(error = %error, "artifact recovery skipped an unreadable entry");
                    continue;
                }
            };
            let Some(artifact) = decode_record(&bytes) else {
                tracing::warn!(id, "artifact recovery refused a malformed durable entry");
                continue;
            };
            if artifact.bytes.len() > MAX_DURABLE_ENTRY_BYTES {
                tracing::warn!(id, "artifact recovery refused an oversized durable entry");
                continue;
            }
            if artifact.id != id {
                // A body must belong to the file it is stored under.
                continue;
            }
            entries.push(artifact);
        }
        expired.sort_by_key(|(modified, _)| *modified);
        for (_, id) in expired
            .iter()
            .take(expired.len().saturating_sub(MAX_ENTRIES))
        {
            let _ = self.remove(id);
        }
        entries.sort_by_key(|artifact| artifact.created_seq);
        Ok(entries)
    }
}

/// Collect expired finalized files across all sessions, including sessions that
/// are never reopened. This metadata-only sweep uses the production retention
/// horizon and never follows session-directory or artifact-file symlinks.
/// Collected references become `NotFound`, including old expiration markers;
/// unlike session recovery, GC need not retain tombstones for abandoned sessions.
/// Empty directories are removed non-recursively, so concurrent publications or
/// unrecognized files prevent directory removal rather than being deleted.
pub(crate) fn sweep_expired_artifacts(root: &Path, opening_session: &str) -> std::io::Result<()> {
    sweep(root, Some(opening_session), DEFAULT_DURABLE_RETENTION_SECS)
}

/// The same for all sessions and what is older than `age`, when space is short.
pub fn remove_artifacts_older_than(root: &Path, age: std::time::Duration) -> std::io::Result<()> {
    sweep(
        root,
        None,
        age.as_secs().min(DEFAULT_DURABLE_RETENTION_SECS),
    )
}

fn sweep(root: &Path, opening_session: Option<&str>, retention: u64) -> std::io::Result<()> {
    let sessions = match std::fs::read_dir(root.join(DURABLE_ARTIFACTS_DIR)) {
        Ok(sessions) => sessions,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for session in sessions {
        // One disappearing or unreadable session must not prevent collection
        // from the remaining sessions in this sweep.
        let result = (|| -> std::io::Result<()> {
            let session = session?;
            let Some(name) = session.file_name().to_str().map(str::to_owned) else {
                return Ok(());
            };
            // The session being opened performs its own bounded recovery cleanup,
            // retaining expiration markers for explicit `Expired` diagnostics.
            if opening_session == Some(name.as_str()) || !session.file_type()?.is_dir() {
                return Ok(());
            }
            let Some(durable) = DurableArtifacts::new(root, &name) else {
                return Ok(());
            };
            let durable = durable.with_retention(retention);
            for entry in std::fs::read_dir(durable.session_dir())? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    continue;
                }
                let name = entry.file_name();
                let Some(id) = name
                    .to_str()
                    .and_then(|name| name.strip_suffix(ARTIFACT_SUFFIX))
                else {
                    continue;
                };
                if DurableArtifacts::accepts(id)
                    && !durable.retained(entry.metadata()?.modified().ok())
                {
                    durable.remove(id)?;
                }
            }
            // Never recursively remove a directory: a writer may have just
            // created a finalized file or a temporary sibling in this session.
            let _ = std::fs::remove_dir(durable.session_dir());
            Ok(())
        })();
        if let Err(error) = result {
            tracing::warn!(%error, "artifact retention sweep skipped a session");
        }
    }
    Ok(())
}

/// Suffix of a finalized durable artifact file. Anything else in the session
/// directory (temp siblings of an interrupted write) carries no body.
const ARTIFACT_SUFFIX: &str = ".artifact";

/// Best-effort directory fsync so a rename or unlink is durable. A directory
/// that cannot be opened (non-Unix) is a no-op rather than an error.
#[cfg(unix)]
fn fsync_directory(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn fsync_directory(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Read one durable artifact body for `session_id` directly from `root`,
/// without constructing a store. Returns the exact bytes and the recorded
/// tool name, or an explicit outcome for a missing, expired or unavailable
/// body. Existence is never leaked: every failure for a foreign or unknown id
/// is the same `NotFound`.
pub fn read_durable_artifact(
    root: &Path,
    session_id: &str,
    id: &str,
) -> Result<(String, Vec<u8>), DurableReadError> {
    let Some(durable) = DurableArtifacts::new(root, session_id) else {
        return Err(DurableReadError::NotFound);
    };
    if !DurableArtifacts::accepts(id) {
        return Err(DurableReadError::NotFound);
    }
    let path = durable.session_dir().join(artifact_id_file(id));
    let meta = match std::fs::metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(DurableReadError::NotFound)
        }
        Err(error) => return Err(DurableReadError::Unavailable(error.to_string())),
    };
    if !meta.is_file() {
        return Err(DurableReadError::NotFound);
    }
    if !durable.retained(meta.modified().ok()) {
        return Err(DurableReadError::Expired);
    }
    let bytes =
        std::fs::read(&path).map_err(|error| DurableReadError::Unavailable(error.to_string()))?;
    let Some(artifact) = decode_record(&bytes) else {
        return Err(DurableReadError::Unavailable(
            "durable entry is malformed".into(),
        ));
    };
    if artifact.id != id {
        return Err(DurableReadError::NotFound);
    }
    if artifact.bytes.len() > MAX_DURABLE_ENTRY_BYTES {
        return Err(DurableReadError::Unavailable(
            "durable entry exceeds bound".into(),
        ));
    }
    Ok((artifact.tool, artifact.bytes))
}

/// Shared, session-scoped handle to an [`ArtifactStore`]. The spill decorator
/// writes into it; the `read` tool reads `artifact://` back out of it.
pub type SharedArtifacts = Arc<Mutex<ArtifactStore>>;

/// Create a fresh shared store with production bounds.
pub fn new_shared() -> SharedArtifacts {
    Arc::new(Mutex::new(ArtifactStore::default()))
}

#[derive(Debug, Default)]
struct PinUsage {
    entries: usize,
    bytes: usize,
}

/// Per-run accounting for turn-pinned artifacts (minimizer M2).
///
/// Counts only pins whose [`ArtifactLease`] is still alive, so the bounds are
/// "at most N entries / B bytes pinned by this run at any moment". A lease drop
/// returns its share. Cloning shares the same accounting.
#[derive(Debug, Clone)]
pub struct PinBudget {
    usage: Arc<Mutex<PinUsage>>,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for PinBudget {
    fn default() -> Self {
        Self::new(MAX_PINNED_ENTRIES_PER_RUN, MAX_PINNED_BYTES_PER_RUN)
    }
}

impl PinBudget {
    /// Budget with explicit bounds; production uses [`PinBudget::default`].
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            usage: Arc::new(Mutex::new(PinUsage::default())),
            max_entries,
            max_bytes,
        }
    }

    /// Atomically store `text` in `store` and pin it for the lease's lifetime.
    ///
    /// Fails open (`None`, and no artifact is created) when the budget cannot
    /// accept the entry or either lock is poisoned.
    pub fn pin(&self, store: &SharedArtifacts, tool: &str, text: String) -> Option<ArtifactLease> {
        let bytes = text.len();
        {
            let mut usage = self.usage.lock().ok()?;
            if usage.entries + 1 > self.max_entries || usage.bytes + bytes > self.max_bytes {
                return None;
            }
            usage.entries += 1;
            usage.bytes += bytes;
        }
        let id = match store.lock() {
            Ok(mut store) => store.insert_bytes(tool.to_string(), text.into_bytes(), true),
            Err(_) => {
                self.release(bytes);
                return None;
            }
        };
        Some(ArtifactLease {
            store: store.clone(),
            id,
            bytes,
            budget: self.clone(),
        })
    }

    /// Live pinned entries and bytes charged to this budget.
    pub fn usage(&self) -> (usize, usize) {
        self.usage
            .lock()
            .map(|usage| (usage.entries, usage.bytes))
            .unwrap_or((0, 0))
    }

    fn release(&self, bytes: usize) {
        let mut usage = match self.usage.lock() {
            Ok(usage) => usage,
            Err(poisoned) => poisoned.into_inner(),
        };
        usage.entries = usage.entries.saturating_sub(1);
        usage.bytes = usage.bytes.saturating_sub(bytes);
    }
}

/// Keeps one turn-pinned artifact reachable. Dropping it unpins the entry,
/// reapplies ordinary eviction, and returns the budget share.
pub struct ArtifactLease {
    store: SharedArtifacts,
    id: String,
    bytes: usize,
    budget: PinBudget,
}

impl std::fmt::Debug for ArtifactLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ArtifactLease")
            .field("id", &self.id)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl ArtifactLease {
    /// Opaque artifact id, the token in `read artifact://<id>`.
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for ArtifactLease {
    fn drop(&mut self) {
        let mut store = match self.store.lock() {
            Ok(store) => store,
            Err(poisoned) => poisoned.into_inner(),
        };
        store.unpin(&self.id);
        drop(store);
        self.budget.release(self.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_component_enforces_length_and_character_boundaries() {
        let id = "Az9-_.b";
        assert!(valid_id_component("x", id.len()));
        assert!(valid_id_component(id, id.len()));
        assert!(!valid_id_component(id, id.len() - 1));

        for invalid in ["", ".a", "a.", "/", "a/b", "..", "a b", "é"] {
            assert!(!valid_id_component(invalid, id.len()), "{invalid:?}");
        }
    }

    #[test]
    fn durable_record_round_trips_metadata_and_exact_bytes() {
        for bytes in [vec![], vec![0, 0xff, 0x80, 10]] {
            let artifact = Artifact {
                id: "test-1".into(),
                tool: "read".into(),
                created_seq: 42,
                bytes,
            };
            let decoded = decode_record(&encode_record(&artifact)).unwrap();
            assert_eq!(decoded.id, artifact.id);
            assert_eq!(decoded.tool, artifact.tool);
            assert_eq!(decoded.created_seq, artifact.created_seq);
            assert_eq!(decoded.bytes, artifact.bytes);
        }
    }

    #[test]
    fn durable_record_rejects_malformed_frames() {
        fn frame(header_len: usize, header: &[u8]) -> Vec<u8> {
            let mut bytes = RECORD_MAGIC.to_vec();
            bytes.extend_from_slice(&(header_len as u32).to_le_bytes());
            bytes.extend_from_slice(header);
            bytes
        }

        let header = br#"{"id":"test-1","tool":"read","created_seq":42}"#;
        let mut wrong_magic = frame(header.len(), header);
        wrong_magic[0] ^= 1;
        assert!(decode_record(&wrong_magic).is_none());
        let short = &frame(0, &[])[..RECORD_MAGIC.len() + 3];
        assert!(decode_record(short).is_none());
        assert!(decode_record(&frame(0, header)).is_none());
        assert!(decode_record(&frame(header.len() + 1, header)).is_none());
        assert!(decode_record(&frame(1, b"{")).is_none());

        // Keep the JSON valid so only the size limit rejects the padded header.
        let mut padded = header.to_vec();
        padded.resize(MAX_RECORD_HEADER_BYTES, b' ');
        assert!(decode_record(&frame(padded.len(), &padded)).is_some());
        padded.push(b' ');
        assert!(decode_record(&frame(padded.len(), &padded)).is_none());
    }

    #[test]
    fn with_retention_clamps_to_the_documented_bounds() {
        let state = tempfile::tempdir().unwrap();
        let open = || DurableArtifacts::new(state.path(), "s1").unwrap();
        assert_eq!(
            open().with_retention(0).retention,
            std::time::Duration::from_secs(MIN_DURABLE_RETENTION_SECS)
        );
        assert_eq!(
            open().with_retention(u64::MAX).retention,
            std::time::Duration::from_secs(MAX_DURABLE_RETENTION_SECS)
        );
        let in_range = 3600;
        assert!(MIN_DURABLE_RETENTION_SECS < in_range && in_range < MAX_DURABLE_RETENTION_SECS);
        assert_eq!(
            open().with_retention(in_range).retention,
            std::time::Duration::from_secs(in_range)
        );
    }

    #[test]
    fn is_durable_reflects_attached_durable_state() {
        let state = tempfile::tempdir().unwrap();
        assert!(!ArtifactStore::new(8, 4).is_durable());
        let durable = ArtifactStore::new(8, 4).with_durable(state.path(), "s1");
        assert!(durable.is_durable());
    }

    #[test]
    fn mixed_bytes_recover_and_evict_with_exact_accounting() {
        let state = tempfile::tempdir().unwrap();
        let mut store = ArtifactStore::new(8, 4).with_durable(state.path(), "binary");
        let text = store.put("text", "€");
        let bytes = vec![0, 255, 226, 130, 172];
        let binary = store.put_bytes("binary", bytes.clone());
        assert_eq!(store.total_bytes(), 8);
        assert_eq!(store.get(&text).unwrap().text(), Some("€"));
        assert_eq!(store.get(&binary).unwrap().text(), None);
        drop(store);
        let mut store = ArtifactStore::new(8, 4).with_durable(state.path(), "binary");
        assert_eq!(store.total_bytes(), 8);
        assert_eq!(store.get(&binary).unwrap().bytes, bytes);
        store.put("text", "x");
        assert!(store.get(&text).is_none());
        assert_eq!(store.total_bytes(), 6);
        let large = store.put_bytes("large", vec![255; 9]);
        assert!(store.get(&binary).is_none());
        assert_eq!(store.total_bytes(), 9);
        drop(store);
        let store = ArtifactStore::new(8, 4).with_durable(state.path(), "binary");
        assert_eq!(store.list().len(), 1);
        assert_eq!(store.get(&large).unwrap().bytes, vec![255; 9]);
        assert_eq!(store.total_bytes(), 9);
    }

    #[cfg(unix)]
    #[test]
    fn retention_sweep_ignores_links_and_unrecognized_files() {
        let state = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let durable = DurableArtifacts::new(state.path(), "session").unwrap();
        std::fs::create_dir_all(durable.session_dir()).unwrap();
        let body = outside.path().join("opaque.artifact");
        std::fs::write(&body, b"must survive").unwrap();
        let old = std::time::SystemTime::now()
            - std::time::Duration::from_secs(DEFAULT_DURABLE_RETENTION_SECS + 60);
        std::fs::File::options()
            .write(true)
            .open(&body)
            .unwrap()
            .set_modified(old)
            .unwrap();
        std::os::unix::fs::symlink(
            outside.path(),
            state
                .path()
                .join(DURABLE_ARTIFACTS_DIR)
                .join("linked-session"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&body, durable.session_dir().join("linked.artifact")).unwrap();
        let unknown = durable.session_dir().join("unrecognized");
        std::fs::write(&unknown, b"must also survive").unwrap();
        let mut store = ArtifactStore::default().with_durable(state.path(), "recent");
        let recent = store.put("fixture", "recent body");
        let recent = DurableArtifacts::new(state.path(), "recent")
            .unwrap()
            .session_dir()
            .join(artifact_id_file(&recent));
        let minutes_ago = |minutes: u64| {
            let time = std::time::SystemTime::now() - std::time::Duration::from_secs(60 * minutes);
            let file = std::fs::File::options().write(true).open(&recent).unwrap();
            file.set_modified(time).unwrap();
        };
        minutes_ago(90);
        sweep_expired_artifacts(state.path(), "new-session").unwrap();
        assert!(recent.exists());
        let hour = std::time::Duration::from_secs(3_600);
        remove_artifacts_older_than(state.path(), 2 * hour).unwrap();
        assert!(recent.exists());
        remove_artifacts_older_than(state.path(), hour).unwrap();
        assert!(!recent.exists());
        assert_eq!(std::fs::read(&body).unwrap(), b"must survive");
        assert!(unknown.exists());
        assert!(durable
            .session_dir()
            .join("linked.artifact")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn recovery_restores_text_and_bounds_expiration_markers() {
        let state = tempfile::tempdir().unwrap();
        let durable = DurableArtifacts::new(state.path(), "recovery-fixture").unwrap();
        let old = std::time::SystemTime::now()
            - std::time::Duration::from_secs(DEFAULT_DURABLE_RETENTION_SECS + 60);
        for seq in 0..MAX_ENTRIES + 2 {
            let artifact = Artifact {
                id: format!("a{}-{seq}", uuid::Uuid::new_v4().simple()),
                tool: "expired".into(),
                created_seq: seq as u64,
                bytes: b"expired body".to_vec(),
            };
            durable.write(&artifact).unwrap();
            let path = durable.session_dir().join(artifact_id_file(&artifact.id));
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let retained = Artifact {
            id: format!("a{}-999", uuid::Uuid::new_v4().simple()),
            tool: "retained".into(),
            created_seq: 999,
            bytes: b"body\r\nwith trailing lines\n\n".to_vec(),
        };
        durable.write(&retained).unwrap();
        for _ in 0..2 {
            let recovered = ArtifactStore::default().with_durable(state.path(), "recovery-fixture");
            assert_eq!(recovered.get(&retained.id).unwrap().bytes, retained.bytes);
            assert_eq!(recovered.total_bytes(), retained.bytes.len());
            let files: Vec<_> = std::fs::read_dir(durable.session_dir())
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(files.len(), MAX_ENTRIES + 1);
            for entry in files {
                let id = entry
                    .file_name()
                    .to_str()
                    .unwrap()
                    .trim_end_matches(ARTIFACT_SUFFIX)
                    .to_string();
                if id != retained.id {
                    assert_eq!(entry.metadata().unwrap().len(), 0);
                    assert_eq!(
                        read_durable_artifact(state.path(), "recovery-fixture", &id),
                        Err(DurableReadError::Expired)
                    );
                    assert_eq!(
                        read_durable_artifact(state.path(), "foreign-fixture", &id),
                        Err(DurableReadError::NotFound)
                    );
                }
            }
        }
    }

    #[test]
    fn recovery_preserves_creation_order_after_eviction_and_repeated_restarts() {
        let state = tempfile::tempdir().unwrap();
        let session = "creation-order-fixture";
        let mut ids = VecDeque::new();
        {
            let mut store = ArtifactStore::default().with_durable(state.path(), session);
            for seq in 1..=2 * MAX_ENTRIES {
                let id = store.put("bash", format!("output {seq}"));
                ids.push_back((id, seq as u64));
                if ids.len() > MAX_ENTRIES {
                    ids.pop_front();
                }
            }
        }

        // Recreate every handle between writes, as on restart or idle cache eviction.
        for seq in 2 * MAX_ENTRIES + 1..=3 * MAX_ENTRIES {
            let mut store = ArtifactStore::default().with_durable(state.path(), session);
            let recovered: Vec<_> = store
                .list()
                .iter()
                .map(|artifact| (artifact.id.clone(), artifact.created_seq))
                .collect();
            assert_eq!(recovered, ids.iter().cloned().collect::<Vec<_>>());

            let id = store.put("bash", format!("output {seq}"));
            assert_eq!(store.get(&id).unwrap().created_seq, seq as u64);
            ids.push_back((id, seq as u64));
            let (oldest, _) = ids.pop_front().unwrap();
            assert!(store.get(&oldest).is_none());
            assert_eq!(
                read_durable_artifact(state.path(), session, &oldest),
                Err(DurableReadError::NotFound)
            );
        }
        let store = ArtifactStore::default().with_durable(state.path(), session);
        for (id, seq) in ids {
            let artifact = store.get(&id).expect("newest outputs survive recovery");
            assert_eq!(artifact.created_seq, seq);
            assert_eq!(artifact.text().unwrap(), format!("output {seq}"));
        }
    }

    #[test]
    fn put_get_roundtrip() {
        let mut s = ArtifactStore::default();
        let id = s.put("bash", "hello world");
        assert_eq!(id, format!("a{}-1", s.nonce.simple()));
        let a = s.get(&id).expect("present");
        assert_eq!(a.tool, "bash");
        assert_eq!(a.text(), Some("hello world"));
        assert_eq!(a.created_seq, 1);
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn put_capture_refuses_bytes_over_total_budget_without_storing() {
        let mut store = ArtifactStore::new(3, 1);

        assert!(store.put_capture("read", vec![0, 1, 2, 3]).is_none());
        assert_eq!(store.len(), 0);
        assert_eq!(store.total_bytes(), 0);
    }

    #[test]
    fn put_capture_refuses_zero_entry_budget() {
        let mut store = ArtifactStore::new(4, 0);

        assert!(store.put_capture("read", vec![0xff]).is_none());
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn put_capture_preserves_exact_bytes_and_is_evictable() {
        let mut store = ArtifactStore::new(4, 2);
        let bytes = vec![0, 0xff, 0x80, b'\n'];

        let id = store
            .put_capture("read", bytes.clone())
            .expect("capture fits");
        assert_eq!(store.get(&id).unwrap().bytes, bytes);
        assert!(!store.is_pinned(&id));

        store.put_bytes("read", vec![1, 2, 3, 4]);
        assert!(store.get(&id).is_none(), "capture is evictable");
    }

    #[test]
    fn fresh_store_does_not_resolve_stale_or_legacy_ids() {
        let old_ids = {
            let mut old = ArtifactStore::default();
            ["old one", "old two", "old three"].map(|text| old.put("bash", text))
        }; // Dropping the old store models the daemon restart boundary.
        let mut fresh = ArtifactStore::default();
        for (index, old_id) in old_ids.iter().enumerate() {
            let new_id = fresh.put("bash", format!("new {index}"));
            assert_ne!(&new_id, old_id);
            assert_eq!(fresh.get(&new_id).unwrap().created_seq, index as u64 + 1);
        }
        for id in old_ids.iter().map(String::as_str).chain(["a1", "a2", "a3"]) {
            assert!(fresh.get(id).is_none(), "stale id must not alias: {id}");
        }
    }

    #[test]
    fn provider_counter_and_restart_namespaces_preserve_local_order() {
        let counter = Arc::new(AtomicU64::new(0));
        let mut first = ArtifactStore::with_id_counter(counter.clone());
        let first_id = first.put("tool", "first");
        let mut second = ArtifactStore::with_id_counter(counter.clone());
        let second_id = second.put("tool", "second");
        assert_eq!(first_id, format!("a{}-1", first.nonce.simple()));
        assert_eq!(second_id, format!("a{}-2", second.nonce.simple()));
        assert_eq!(second.get(&second_id).unwrap().created_seq, 1);

        drop(first); // An idle session evicts; the provider counter survives.
        let mut recreated = ArtifactStore::with_id_counter(counter);
        let recreated_id = recreated.put("tool", "recreated");
        assert_eq!(recreated_id, format!("a{}-3", recreated.nonce.simple()));
        assert!(recreated.get(&first_id).is_none());
        assert_eq!(recreated.get(&recreated_id).unwrap().created_seq, 1);

        // A fresh provider resets its counter, but not the opaque namespace.
        let mut restarted = ArtifactStore::with_id_counter(Arc::new(AtomicU64::new(0)));
        let restarted_id = restarted.put("tool", "restarted");
        assert_eq!(restarted_id, format!("a{}-1", restarted.nonce.simple()));
        assert_ne!(restarted_id, first_id);
        for stale in [&first_id, &second_id, &recreated_id] {
            assert!(restarted.get(stale).is_none());
        }
    }

    #[test]
    fn ids_are_monotonic_and_not_reused() {
        let mut s = ArtifactStore::new(usize::MAX, 2);
        let a = s.put("t", "1");
        let b = s.put("t", "2");
        let c = s.put("t", "3"); // evicts the first entry (count cap = 2)
        assert_eq!(b, format!("a{}-2", s.nonce.simple()));
        assert_eq!(c, format!("a{}-3", s.nonce.simple()));
        assert!(s.get(&a).is_none(), "oldest evicted by count cap");
        assert!(s.get(&b).is_some());
        assert!(s.get(&c).is_some());
    }

    #[test]
    fn evicts_oldest_on_count_cap() {
        let mut s = ArtifactStore::new(usize::MAX, 3);
        let inserted: Vec<_> = (0..5).map(|i| s.put("t", format!("v{i}"))).collect();
        assert_eq!(s.len(), 3, "count capped at 3");
        let ids: Vec<_> = s.list().iter().map(|a| a.id.clone()).collect();
        assert_eq!(ids, inserted[2..], "oldest two evicted, order preserved");
    }

    #[test]
    fn evicts_oldest_on_byte_cap() {
        // Cap at 10 bytes; each entry is 4 bytes.
        let mut s = ArtifactStore::new(10, usize::MAX);
        let a = s.put("t", "aaaa"); // 4
        let b = s.put("t", "bbbb"); // 8
        let c = s.put("t", "cccc"); // 12 > 10 → evict oldest → 8
        assert!(s.get(&a).is_none(), "oldest evicted by byte cap");
        assert!(s.get(&b).is_some());
        assert!(s.get(&c).is_some());
        assert_eq!(s.total_bytes(), 8);
    }

    #[test]
    fn keeps_lone_oversize_artifact() {
        // A single artifact bigger than the whole byte cap is retained — the
        // model must be able to read back what the notice pointed at.
        let mut s = ArtifactStore::new(4, usize::MAX);
        let id = s.put("t", "this is way bigger than four bytes");
        assert_eq!(s.len(), 1, "lone oversize entry kept");
        assert!(s.get(&id).is_some());
    }

    #[test]
    fn pinned_entries_survive_count_and_byte_pressure_until_the_lease_drops() {
        let store: SharedArtifacts = Arc::new(Mutex::new(ArtifactStore::new(8, 2)));
        let budget = PinBudget::default();
        let lease = budget.pin(&store, "bash", "pinned".into()).expect("pin");
        let id = lease.id().to_string();
        for text in ["aaaa", "bbbb", "cccc"] {
            store.lock().unwrap().put("t", text);
        }
        {
            let s = store.lock().unwrap();
            assert!(s.get(&id).is_some(), "pinned entry skipped by eviction");
            assert!(s.is_pinned(&id));
            assert_eq!(budget.usage(), (1, 6));
        }
        drop(lease);
        let s = store.lock().unwrap();
        assert!(s.get(&id).is_none(), "unpin reapplies eviction immediately");
        assert_eq!(s.pinned_len(), 0);
        assert_eq!(budget.usage(), (0, 0));
    }

    #[test]
    fn pin_budget_fails_open_without_creating_an_artifact() {
        let store = new_shared();
        let budget = PinBudget::new(1, 10);
        let _held = budget.pin(&store, "bash", "12345".into()).expect("fits");
        assert!(
            budget.pin(&store, "bash", "x".into()).is_none(),
            "entry cap"
        );
        let bytes = PinBudget::new(4, 10);
        assert!(
            bytes.pin(&store, "bash", "x".repeat(11)).is_none(),
            "byte cap"
        );
        assert_eq!(store.lock().unwrap().len(), 1, "no artifact on refusal");
    }

    #[test]
    fn artifact_lease_debug_does_not_expose_session_artifact_bodies() {
        let store = new_shared();
        store
            .lock()
            .unwrap()
            .put("session-secret-sentinel", "private-session-body-sentinel");
        let lease = PinBudget::default()
            .pin(&store, "bash", "leased-output-sentinel".into())
            .expect("lease fits default budget");

        let debug = format!("{lease:?}");

        assert!(debug.contains(lease.id()));
        assert!(debug.contains("bytes: 22"));
        assert!(!debug.contains("private-session-body-sentinel"));
        assert!(!debug.contains("leased-output-sentinel"));
        assert!(!debug.contains("session-secret-sentinel"));
    }

    #[test]
    fn production_pin_bounds_are_fixed() {
        assert_eq!(MAX_PINNED_ENTRIES_PER_RUN, 32);
        assert_eq!(MAX_PINNED_BYTES_PER_RUN, 1024 * 1024);
    }

    #[test]
    fn poisoned_store_fails_open_and_returns_budget() {
        let store = new_shared();
        let poisoner = store.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock().unwrap();
            panic!("poison the store");
        })
        .join();
        let budget = PinBudget::default();
        assert!(budget.pin(&store, "bash", "x".into()).is_none());
        assert_eq!(budget.usage(), (0, 0));
    }

    #[test]
    fn list_is_oldest_first() {
        let mut s = ArtifactStore::default();
        let inserted: Vec<_> = ["1", "2", "3"].map(|text| s.put("t", text)).into();
        let ids: Vec<_> = s.list().iter().map(|a| a.id.clone()).collect();
        assert_eq!(ids, inserted);
    }
}
