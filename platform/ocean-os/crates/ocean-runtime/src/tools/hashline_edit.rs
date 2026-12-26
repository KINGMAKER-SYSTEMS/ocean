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

use crate::progress::ToolProgress;
use crate::tools::path::{places, resolve_against_cwd};
use crate::tools::read::SharedSnapshots;
use crate::tools::save::{save_all, with_notes, Found};
use crate::types::{AgentTool, AgentToolResult, ToolExecutionResult};

/// Shared, session-scoped no-op loop guard. Tracks consecutive byte-identical
/// no-op edits per path across the session's turns; trips to a hard error so a
/// model stuck re-applying the same changeless patch stops looping instead of
/// burning the whole `max_turns` budget.
pub type SharedNoopGuard = Arc<Mutex<NoopLoopGuard>>;

pub struct HashlineEditTool {
    cwd: Option<PathBuf>,
    snapshots: SharedSnapshots,
    guard: SharedNoopGuard,
}

impl HashlineEditTool {
    pub fn new(cwd: Option<PathBuf>, snapshots: SharedSnapshots, guard: SharedNoopGuard) -> Self {
        Self {
            cwd,
            snapshots,
            guard,
        }
    }
}

#[async_trait]
impl AgentTool for HashlineEditTool {
    fn places(&self, args: &Value) -> Vec<PathBuf> {
        let patch = args["patch"].as_str().map(Patch::parse);
        let sections = patch.and_then(Result::ok).map(|patch| patch.sections);
        let sections = sections.unwrap_or_default();
        let files = sections.iter().map(|section| &*section.path);
        places(self.cwd.as_deref(), files)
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

    async fn execute(&self, id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.execute_reporting(id, args, ToolProgress::default())
            .await
            .map(ToolExecutionResult::into_result)
    }

    async fn execute_reporting(
        &self,
        _id: &str,
        args: Value,
        progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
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
        // Each file once, with the text that the last of its sections leaves.
        let mut files: Vec<(Found, String)> = Vec::new();
        let mut pending: Vec<(String, String)> = Vec::new();
        let mut applied: Vec<String> = Vec::new();
        for section in &patch.sections {
            let resolved = resolve_against_cwd(self.cwd.as_deref(), &section.path);
            let failed = |e| format!("read {}: {e}", section.path);
            let found = Found::at(&resolved, section.path.as_str())
                .await
                .map_err(failed)?;
            let file = files
                .iter()
                .position(|(file, _)| file.path() == found.path());
            let current = match file {
                Some(file) => files[file].1.clone(),
                None => found.text().map_err(failed)?.to_owned(),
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
            pending.push((section.path.clone(), new_text.clone()));
            match file {
                Some(file) => files[file].1 = new_text,
                None => files.push((found, new_text)),
            }
            if !applied.iter().any(|a| a.starts_with(&section.path)) {
                applied.push(section.path.clone());
            }
        }

        let notes = save_all(files, &progress).await?;
        for (path, new_text) in pending {
            if let Ok(mut guard) = self.guard.lock() {
                guard.reset(&path);
            }
            // Refresh snapshots only for content actually written to disk.
            if let Ok(mut store) = self.snapshots.lock() {
                let n = new_text.lines().count().max(1);
                store.record(&path, &new_text, [(1, n)]);
            }
        }

        let answer = format!("hashline_edit applied: {}", applied.join(", "));
        let result = AgentToolResult::text(with_notes(answer, &notes));
        Ok(ToolExecutionResult::plain(result))
    }
}
