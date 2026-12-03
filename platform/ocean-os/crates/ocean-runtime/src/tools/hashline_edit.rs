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

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ocean_hashline::{apply_patch, ApplyError, NoopLoopGuard, Patch, Recovery};
use serde_json::{json, Value};
use tokio::fs;

use crate::tools::path::resolve_against_cwd;
use crate::tools::read::SharedSnapshots;
use crate::types::{mutation_effect, AgentTool, AgentToolResult, SharedMutationSink};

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
        let mut mutations = Vec::new();
        for (resolved, path, new_text) in pending {
            // Preflight is not a filesystem transaction: a write can still fail.
            // Report committed paths so callers do not blindly replay them.
            if let Err(e) = fs::write(&resolved, &new_text).await {
                // The files written before the failure stay changed on disk, and
                // this `Err` cannot carry their effects: `execute` fails with a
                // plain `String`, which the agent loop turns into an outcome
                // with no side effects. Hand them to the mutation sink here so
                // their deferred diagnostics and generation fences do not go
                // stale; a result's effects are otherwise forwarded by the loop.
                crate::types::forward_mutations(self.mutation_sink.as_ref(), &mutations);
                return Err(format!(
                    "write {path}: {e}; already written: {written:?}; \
                     the failing file may be partially written — re-read before retrying"
                ));
            }
            written.push(path.clone());
            mutations.extend(mutation_effect(self.mutation_sink.as_ref(), &resolved));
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
        result.side_effects = mutations;
        Ok(result)
    }
}
