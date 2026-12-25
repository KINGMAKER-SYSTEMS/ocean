//! `hashline_edit` — content-hash-anchored file edits (W1, OMP port).
//!
//! The model references files by the `[path#HASH]` tag it saw from `read`, plus
//! line-anchored ops (SWAP/DEL/INS). We re-hash the live file: if it matches the
//! tag, ops apply against exact line numbers; if it drifted, we try three
//! zero-fuzz recovery strategies against the session snapshot the tag names;
//! only if all miss do we reject with a "re-read, the tag is stale" message.
//!
//! This is far more reliable than string-replace editing — stale edits are
//! caught before they corrupt, and edit-retry loops mostly disappear.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ocean_hashline::{apply_patch, ApplyError, NoopLoopGuard, Patch, Recovery};
use serde_json::{json, Value};
use tokio::fs;

use crate::tools::path::resolve_against_cwd;
use crate::tools::read::SharedSnapshots;
use crate::types::{
    mutation_effect, AgentTool, AgentToolResult, SharedMutationSink, ToolSideEffect,
};

/// Commit-phase write of one patched file.
#[cfg(not(test))]
async fn commit_write(resolved: &Path, new_text: &str) -> std::io::Result<()> {
    fs::write(resolved, new_text).await
}

/// [`commit_write`] in test builds: first visit the test-only [`commit_gate`],
/// which can hold this write pending so a test can drop the execution between
/// two files of one patch.
#[cfg(test)]
async fn commit_write(resolved: &Path, new_text: &str) -> std::io::Result<()> {
    if let Some((entered, release)) = commit_gate::take(resolved) {
        let _ = entered.send(());
        let _ = release.await;
    }
    fs::write(resolved, new_text).await
}

/// Shared, session-scoped no-op loop guard. Tracks consecutive byte-identical
/// no-op edits per path across the session's turns; trips to a hard error so a
/// model stuck re-applying the same changeless patch stops looping instead of
/// burning the whole `max_turns` budget.
pub type SharedNoopGuard = Arc<Mutex<NoopLoopGuard>>;

pub struct HashlineEditTool {
    cwd: Option<PathBuf>,
    snapshots: SharedSnapshots,
    guard: SharedNoopGuard,
    /// Deferred consumer of committed writes (IDE01). `None` (the default and
    /// every direct construction) emits no mutation effect.
    mutation_sink: Option<SharedMutationSink>,
}

impl HashlineEditTool {
    pub fn new(cwd: Option<PathBuf>, snapshots: SharedSnapshots, guard: SharedNoopGuard) -> Self {
        Self {
            cwd,
            snapshots,
            guard,
            mutation_sink: None,
        }
    }

    /// Report each committed write to `sink` (IDE01), one effect per file the
    /// patch actually changed. A stale tag, a rejected patch and a no-op
    /// section never produce one. A write that fails produces none for its own
    /// file, but the files the same patch committed before it are still
    /// reported: their bytes are on disk, so the sink must not lose their
    /// generation fences.
    pub fn with_mutation_sink(mut self, sink: SharedMutationSink) -> Self {
        self.mutation_sink = Some(sink);
        self
    }

    /// [`Self::with_mutation_sink`] for an optional sink: `None` leaves the
    /// tool unbound, so a session without a deferred consumer keeps its
    /// byte-identical legacy results.
    pub fn with_opt_mutation_sink(mut self, sink: Option<SharedMutationSink>) -> Self {
        self.mutation_sink = sink;
        self
    }
}

#[async_trait]
impl AgentTool for HashlineEditTool {
    fn folder(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }
    fn execute_timeout(&self, _args: &Value) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    fn name(&self) -> &str {
        "hashline_edit"
    }
    fn requires_permission(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        "Apply a hashline patch. Reference a file by the `[path#HASH]` tag from a prior `read`, \
         then line-anchored ops: `SWAP a.=b:` replace lines a..b (body follows, each line \
         prefixed `+`), `DEL a` / `DEL a.=b`, `INS.PRE a:` / `INS.POST a:` / `INS.HEAD:` / \
         `INS.TAIL:`. Stale tags are rejected — re-read to get a fresh tag."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "patch": {
                    "type": "string",
                    "description": "One or more `[path#HASH]` sections, each followed by ops."
                }
            },
            "required": ["patch"]
        })
    }

    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let patch_src = args
            .get("patch")
            .and_then(|v| v.as_str())
            .ok_or("missing 'patch'")?;

        let patch = Patch::parse(patch_src).map_err(|e| format!("parse hashline patch: {e}"))?;
        if patch.sections.is_empty() {
            return Err("empty patch: no `[path#HASH]` sections".to_string());
        }

        // Validate the entire patch before touching disk or publishing snapshots.
        // Keep section order, including multiple sections targeting the same file.
        // Recovery must see prior sections as in-session edits, without publishing
        // their snapshots before the whole patch has passed validation.
        let mut staged_snapshots = self
            .snapshots
            .lock()
            .map_err(|_| "snapshot store poisoned".to_string())?
            .clone_for_preflight();
        let mut pending: Vec<(PathBuf, String, String)> = Vec::new();
        let mut applied: Vec<String> = Vec::new();
        for section in &patch.sections {
            let resolved = resolve_against_cwd(self.cwd.as_deref(), &section.path);
            let resolved = fs::canonicalize(&resolved)
                .await
                .map_err(|e| format!("read {}: {e}", section.path))?;
            let current = match pending.iter().rev().find(|(path, _, _)| path == &resolved) {
                Some((_, _, text)) => text.clone(),
                None => fs::read_to_string(&resolved)
                    .await
                    .map_err(|e| format!("read {}: {e}", section.path))?,
            };

            // One-section patch to hand to apply_patch.
            let single = Patch {
                sections: vec![section.clone()],
            };
            let new_text = match apply_patch(&current, &single) {
                Ok(t) => t,
                Err(ApplyError::Mismatch(mm)) => {
                    // Stale tag → try zero-fuzz recovery against the snapshot.
                    // Recognition and recovery must consult the same private history:
                    // prior sections can mint tags that are not published yet.
                    // The pure apply_patch mismatch has no snapshot provenance.
                    let hash_recognized =
                        staged_snapshots.recognizes(&section.path, &section.expected_hash);
                    let recovered = Recovery::try_recover(&staged_snapshots, section, &current);
                    match recovered {
                        Some((merged, warn)) => {
                            applied.push(format!("{} (recovered: {warn})", section.path));
                            merged
                        }
                        None => {
                            let hint = if hash_recognized {
                                "the file changed since you read it"
                            } else {
                                "that tag was never seen — re-read the file, don't invent the tag"
                            };
                            return Err(format!(
                                "stale hashline tag for {}: expected {}, live file is {} ({hint}). \
                                 Re-read the file to get a fresh tag.",
                                section.path, mm.expected_file_hash, mm.actual_file_hash
                            ));
                        }
                    }
                }
                Err(e) => return Err(format!("apply {}: {e}", section.path)),
            };

            // No-op loop guard: the patch applied cleanly but changed nothing.
            // Count it (per path, per identical patch); after the tolerance the
            // guard escalates to a hard error so a model stuck re-issuing the
            // same changeless edit breaks out instead of burning `max_turns`.
            // A genuinely changing edit clears the path's counter.
            if new_text == current {
                if let Ok(mut guard) = self.guard.lock() {
                    guard
                        .observe_noop(&section.path, patch_src)
                        .map_err(|e| e.to_string())?;
                }
                applied.push(format!("{} (no-op: file already matched)", section.path));
                continue;
            }
            let n = new_text.lines().count().max(1);
            staged_snapshots.record(&section.path, &new_text, [(1, n)]);
            pending.push((resolved, section.path.clone(), new_text));
            if !applied.iter().any(|a| a.starts_with(&section.path)) {
                applied.push(section.path.clone());
            }
        }

        let mut written = Vec::new();
        // Committed mutations live in a guard, not a bare local: between two
        // writes of one patch there is an await, and the loop may drop this
        // future there (its execution deadline, or batch cancellation). The
        // files written before that point stay changed on disk, so their
        // effects must still reach the sink. The guard forwards whatever is
        // still pending exactly once when it is dropped; a failing write
        // returns through that same path, and a successful one takes the
        // effects out first, for the loop's normal result forwarding.
        let mut committed = CommittedMutations::new(self.mutation_sink.as_ref());
        for (resolved, path, new_text) in pending {
            // Preflight is not a filesystem transaction: a write can still fail.
            // Report committed paths so callers do not blindly replay them.
            if let Err(e) = commit_write(&resolved, &new_text).await {
                // The files written before the failure stay changed on disk, and
                // this `Err` cannot carry their effects: `execute` fails with a
                // plain `String`, which the agent loop turns into an outcome
                // with no side effects. Dropping `committed` hands them to the
                // mutation sink here so their deferred diagnostics and
                // generation fences do not go stale; a result's effects are
                // otherwise forwarded by the loop.
                return Err(format!(
                    "write {path}: {e}; already written: {written:?}; \
                     the failing file may be partially written — re-read before retrying"
                ));
            }
            written.push(path.clone());
            // Record the commit before any further await, so a drop at the
            // next one cannot lose it.
            committed.push(mutation_effect(self.mutation_sink.as_ref(), &resolved));
            if let Ok(mut guard) = self.guard.lock() {
                guard.reset(&path);
            }
            // Refresh snapshots only for content actually written to disk.
            if let Ok(mut store) = self.snapshots.lock() {
                let n = new_text.lines().count().max(1);
                store.record(&path, &new_text, [(1, n)]);
            }
        }

        let mut result =
            AgentToolResult::text(format!("hashline_edit applied: {}", applied.join(", ")));
        // The whole patch committed: the effects travel with the result, and
        // the (now empty) guard reports nothing when it drops.
        result.side_effects = committed.take();
        Ok(result)
    }
}

/// Committed-write effects of one `hashline_edit` execution, handed to the
/// turn's mutation sink exactly once.
///
/// Each effect is pushed right after its write succeeded, before any further
/// await. [`Self::take`] moves them out for a successful result, which the
/// agent loop forwards; anything still held when the guard drops — a later
/// write failed, or the execution was dropped between two writes by its
/// deadline or batch cancellation — is forwarded to the sink synchronously, so
/// bytes that reached the filesystem never lose their generation fences.
struct CommittedMutations<'a> {
    sink: Option<&'a SharedMutationSink>,
    effects: Vec<ToolSideEffect>,
}

impl<'a> CommittedMutations<'a> {
    fn new(sink: Option<&'a SharedMutationSink>) -> Self {
        Self {
            sink,
            effects: Vec::new(),
        }
    }

    /// Record one committed write.
    fn push(&mut self, effect: Option<ToolSideEffect>) {
        self.effects.extend(effect);
    }

    /// Hand the effects to the result that will carry them. The guard is left
    /// empty, so its drop reports nothing.
    fn take(&mut self) -> Vec<ToolSideEffect> {
        std::mem::take(&mut self.effects)
    }
}

impl Drop for CommittedMutations<'_> {
    fn drop(&mut self) {
        crate::types::forward_mutations(self.sink, &self.effects);
    }
}

/// Test-only commit seam. A test holds the next [`commit_write`] of one path:
/// the tool signals `entered` when it reaches that write — after every earlier
/// file of the patch is committed — and then waits until the test releases it
/// (or drops the gate, which also ends the wait).
#[cfg(test)]
pub(crate) mod commit_gate {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};
    use tokio::sync::oneshot;

    struct Held {
        path: PathBuf,
        entered: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
    }

    fn held() -> &'static Mutex<Vec<Held>> {
        static HELD: OnceLock<Mutex<Vec<Held>>> = OnceLock::new();
        HELD.get_or_init(|| Mutex::new(Vec::new()))
    }

    // Test-only seam; no test holds a write yet, kept for crash-between-files tests.
    #[allow(dead_code)]
    pub(crate) struct Gate {
        entered: oneshot::Receiver<()>,
        release: Option<oneshot::Sender<()>>,
    }

    #[allow(dead_code)] // see `Gate`: no caller yet
    impl Gate {
        /// Hold the next commit-phase write of `path`.
        pub(crate) fn hold(path: impl AsRef<Path>) -> Self {
            let path = std::fs::canonicalize(path.as_ref())
                .unwrap_or_else(|_| path.as_ref().to_path_buf());
            let (entered, entered_rx) = oneshot::channel();
            let (release, release_rx) = oneshot::channel();
            held()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(Held {
                    path,
                    entered,
                    release: release_rx,
                });
            Self {
                entered: entered_rx,
                release: Some(release),
            }
        }

        /// Resolves once the tool is waiting at the held write.
        pub(crate) async fn entered(&mut self) {
            let _ = (&mut self.entered).await;
        }

        /// Let the held write proceed.
        pub(crate) fn release(&mut self) {
            if let Some(release) = self.release.take() {
                let _ = release.send(());
            }
        }
    }

    /// Take the gate holding the write of `path`, if any. One-shot: a write is
    /// held only on its first visit.
    pub(crate) fn take(path: &Path) -> Option<(oneshot::Sender<()>, oneshot::Receiver<()>)> {
        let mut held = held()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let index = held.iter().position(|held| held.path == path)?;
        let Held {
            entered, release, ..
        } = held.swap_remove(index);
        Some((entered, release))
    }
}
