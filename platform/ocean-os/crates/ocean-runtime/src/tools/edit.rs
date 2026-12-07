use std::path::PathBuf;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::fs;

use crate::tools::path::resolve_against_cwd;
use crate::tools::resource_uri::refuse_mutation;
use crate::types::{mutation_effect, AgentTool, AgentToolResult, SharedMutationSink};

pub struct EditTool {
    cwd: Option<PathBuf>,
    /// Deferred consumer of committed writes (IDE01). `None` (the default and
    /// every direct construction) emits no mutation effect.
    mutation_sink: Option<SharedMutationSink>,
}

impl Default for EditTool {
    fn default() -> Self {
        Self::new()
    }
}

impl EditTool {
    pub fn new() -> Self {
        Self {
            cwd: None,
            mutation_sink: None,
        }
    }

    pub fn for_cwd(cwd: PathBuf) -> Self {
        Self {
            cwd: Some(cwd),
            mutation_sink: None,
        }
    }

    /// Report each committed edit to `sink` (IDE01). A refused edit (no match,
    /// ambiguous match, identical strings) or a failed write never produces an
    /// effect.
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
impl AgentTool for EditTool {
    fn execute_timeout(&self, _args: &Value) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    fn name(&self) -> &str {
        "edit"
    }
    fn requires_permission(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        "Replace one occurrence (or all, with replace_all) of old_string with new_string in the file at path."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "old_string": {"type": "string"},
                "new_string": {"type": "string"},
                "replace_all": {"type": "boolean", "default": false}
            },
            "required": ["path", "old_string", "new_string"]
        })
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("missing 'path'")?;
        let old_s = args
            .get("old_string")
            .and_then(|v| v.as_str())
            .ok_or("missing 'old_string'")?;
        let new_s = args
            .get("new_string")
            .and_then(|v| v.as_str())
            .ok_or("missing 'new_string'")?;
        let replace_all = args
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // Degenerate no-op: identical strings can never change the file. Reject
        // up front so a model looping on a changeless edit gets an actionable
        // error instead of an "edited" success that alters nothing.
        if old_s == new_s {
            return Err(format!(
                "old_string and new_string are identical — this edit changes nothing in {path}. \
                 Re-read the file if you expected different content."
            ));
        }

        // A resource URI is never an edit target (RS01).
        refuse_mutation(path, "edit")?;
        let display_path = path.to_string();
        let path = resolve_against_cwd(self.cwd.as_deref(), path);

        let text = fs::read_to_string(&path)
            .await
            .map_err(|e| format!("read {display_path}: {e}"))?;
        let count = text.matches(old_s).count();
        if count == 0 {
            return Err(format!("old_string not found in {display_path}"));
        }
        if count > 1 && !replace_all {
            return Err(format!(
                "old_string occurs {count} times in {display_path}; pass replace_all=true or expand the match"
            ));
        }
        let updated = if replace_all {
            text.replace(old_s, new_s)
        } else {
            text.replacen(old_s, new_s, 1)
        };
        fs::write(&path, updated)
            .await
            .map_err(|e| format!("write {display_path}: {e}"))?;
        let n = if replace_all { count } else { 1 };
        let mut result =
            AgentToolResult::text(format!("edited {display_path}: {n} replacement(s)"));
        result
            .side_effects
            .extend(mutation_effect(self.mutation_sink.as_ref(), &path));
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{forward_mutations, MutationSink, ToolSideEffect};
    use std::sync::{Arc, Mutex};

    /// Every mutation a recording sink observed.
    #[derive(Default)]
    struct Recording {
        seen: Mutex<Vec<(PathBuf, u64)>>,
        drains: Mutex<usize>,
    }

    #[async_trait]
    impl MutationSink for Recording {
        fn record(&self, mutation: &ToolSideEffect) {
            let ToolSideEffect::FileMutation { path, mutation_id } = mutation else {
                panic!("only file mutations are recorded");
            };
            self.seen.lock().unwrap().push((path.clone(), *mutation_id));
        }
        async fn drain(&self) -> Option<String> {
            *self.drains.lock().unwrap() += 1;
            None
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ocean-edit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn execute(tool: &EditTool, args: Value) -> Result<AgentToolResult, String> {
        tool.execute("call-1", args).await
    }

    /// A committed edit reports exactly one mutation for the resolved path;
    /// each refusal reports none, so a refused edit never looks like a write.
    #[tokio::test]
    async fn only_a_committed_edit_reports_a_mutation() {
        let dir = scratch("committed");
        let path = dir.join("lib.rs");
        fs::write(
            &path,
            "fn a() {}
fn b() {}
",
        )
        .await
        .unwrap();

        let sink = Arc::new(Recording::default());
        let tool = EditTool::for_cwd(dir.clone()).with_mutation_sink(sink.clone());

        let ok = execute(
            &tool,
            json!({"path": "lib.rs", "old_string": "fn a", "new_string": "fn z"}),
        )
        .await
        .unwrap();
        assert_eq!(
            ok.side_effects.len(),
            1,
            "a committed edit carries one effect"
        );
        // Only the agent loop hands a result's effects to the sink (in
        // `record_mutations`); a direct `execute` must not. Forward them the
        // way the loop does before asserting what the sink observed.
        assert!(
            sink.seen.lock().unwrap().is_empty(),
            "a direct execute never reports to the sink itself"
        );
        forward_mutations(
            Some(&(sink.clone() as Arc<dyn MutationSink>)),
            &ok.side_effects,
        );
        assert_eq!(
            sink.seen.lock().unwrap().as_slice(),
            [(path.clone(), next_mutation_id_of(&ok.side_effects[0]))]
        );

        for refused in [
            json!({"path": "lib.rs", "old_string": "absent", "new_string": "x"}),
            json!({"path": "lib.rs", "old_string": "fn ", "new_string": "x"}),
            json!({"path": "lib.rs", "old_string": "fn a", "new_string": "fn a"}),
            json!({"path": "missing.rs", "old_string": "a", "new_string": "b"}),
        ] {
            let error = execute(&tool, refused)
                .await
                .expect_err("the edit is refused");
            assert!(!error.is_empty());
        }
        assert_eq!(
            sink.seen.lock().unwrap().len(),
            1,
            "refused edits report no mutation"
        );
        let _ = fs::remove_dir_all(&dir).await;
    }

    /// Without a bound sink the tool's result is byte-identical to the legacy
    /// one: no effect, and no id minted.
    #[tokio::test]
    async fn without_a_sink_no_effect_is_emitted() {
        let dir = scratch("unbound");
        fs::write(
            dir.join("lib.rs"),
            "abc
",
        )
        .await
        .unwrap();
        let tool = EditTool::for_cwd(dir.clone());
        let ok = execute(
            &tool,
            json!({"path": "lib.rs", "old_string": "abc", "new_string": "xyz"}),
        )
        .await
        .unwrap();
        assert!(ok.side_effects.is_empty());
        assert_eq!(
            fs::read_to_string(dir.join("lib.rs")).await.unwrap(),
            "xyz
"
        );
        let _ = fs::remove_dir_all(&dir).await;
    }

    fn next_mutation_id_of(effect: &ToolSideEffect) -> u64 {
        let ToolSideEffect::FileMutation { mutation_id, .. } = effect else {
            panic!("expected a file mutation");
        };
        *mutation_id
    }
}
