use std::path::PathBuf;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::progress::ToolProgress;
use crate::tools::path::{places, resolve_against_cwd};
use crate::tools::read::SharedSnapshots;
use crate::tools::resource_uri::refuse_mutation;
use crate::tools::save::{save_all, with_notes, Found};
use crate::types::{AgentTool, AgentToolResult, ToolExecutionResult};

pub struct WriteTool {
    cwd: Option<PathBuf>,
    /// What the chat has seen of each file.
    snapshots: Option<SharedSnapshots>,
}

impl Default for WriteTool {
    fn default() -> Self {
        Self::new()
    }
}

impl WriteTool {
    pub fn new() -> Self {
        Self {
            cwd: None,
            snapshots: None,
        }
    }

    pub fn for_cwd(cwd: PathBuf) -> Self {
        Self {
            cwd: Some(cwd),
            snapshots: None,
        }
    }

    /// Refuses to replace a file that changed after the chat last saw it.
    pub fn with_snapshots(mut self, snapshots: SharedSnapshots) -> Self {
        self.snapshots = Some(snapshots);
        self
    }
}

#[async_trait]
impl AgentTool for WriteTool {
    fn places(&self, args: &Value) -> Vec<PathBuf> {
        places(self.cwd.as_deref(), args["path"].as_str())
    }
    fn execute_timeout(&self, _args: &Value) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    fn name(&self) -> &str {
        "write"
    }
    fn requires_permission(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        "Write the given content to the path, replacing any existing file. Creates parent directories as needed."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "content": {"type": "string"}
            },
            "required": ["path", "content"]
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
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("missing 'path'")?;
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or("missing 'content'")?;
        // A resource URI is never a write target (RS01). Refuse before any
        // directory is created, so `artifact://x` cannot land as a file.
        refuse_mutation(path, "write")?;
        let display_path = path.to_string();
        let path = resolve_against_cwd(self.cwd.as_deref(), path);
        let found = Found::at_or_missing(&path, &display_path)
            .await
            .map_err(|e| format!("write {display_path}: {e}"))?;
        let snapshots = || self.snapshots.as_ref()?.lock().ok();
        if let (Some(store), Some(now)) = (snapshots(), found.bytes()) {
            let seen = store.head(&display_path);
            if seen.is_some_and(|seen| seen.text.as_bytes() != now) {
                return Err(format!(
                    "write {display_path}: it changed since you last read it; nothing was \
                     written. Read it again first."
                ));
            }
        }
        let notes = save_all(vec![(found, content.to_owned())], &progress).await?;
        if let Some(mut store) = snapshots() {
            store.record(&display_path, content, [(1, content.lines().count())]);
        }
        let answer = format!("wrote {} bytes to {display_path}", content.len());
        let result = AgentToolResult::text(with_notes(answer, &notes));
        Ok(ToolExecutionResult::plain(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::fs;

    /// When the would-be parent directory is actually a regular file, it cannot be
    /// created. The error must name the directory and the cause.
    #[tokio::test]
    async fn write_names_the_parent_directory_that_is_a_file() {
        // Create a temp file that we'll then treat as a directory.
        let mut blocker = std::env::temp_dir();
        blocker.push(format!("ocean187-parent-{}", std::process::id()));
        // Ensure a clean slate, then create it as a FILE.
        let _ = fs::remove_file(&blocker).await;
        let _ = fs::remove_dir_all(&blocker).await;
        fs::write(&blocker, b"i am a file, not a dir")
            .await
            .expect("create blocker file");

        // The target is "under" the file.
        let target = blocker.join("child.txt");

        let tool = WriteTool::new();
        let args = json!({
            "path": target.to_str().unwrap(),
            "content": "hello",
        });

        let err = tool
            .execute("call-1", args)
            .await
            .expect_err("writing under a file path must fail");

        // The error names the offending directory and is the dir-creation
        // error, not a generic not-found from the later file write.
        assert!(
            err.contains("could not create parent directory"),
            "expected a parent-directory creation error, got: {err}"
        );
        assert!(
            err.contains(&blocker.display().to_string()),
            "error should name the directory {}, got: {err}",
            blocker.display()
        );

        // cleanup
        let _ = fs::remove_file(&blocker).await;
    }

    /// Also in the profile that shows no tags, and under another name for the file.
    #[tokio::test]
    async fn a_file_that_changed_since_the_chat_saw_it_is_not_replaced() {
        use crate::capability::{BuiltinProvider, CapabilityProvider, SessionContext};
        for hashline in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("a.txt");
            std::fs::write(&file, "one\n").unwrap();
            let ctx = SessionContext {
                cwd: dir.path().to_path_buf(),
                session_id: Some("chat".into()),
                hashline,
                ..SessionContext::default()
            };
            let tools = BuiltinProvider::new().tools(&ctx).await;
            let run = |name: &str, args: Value| {
                let tool = tools.iter().find(|tool| tool.name() == name).unwrap();
                tool.execute("", args)
            };
            let write = |path: String, content: &str| {
                run("write", json!({"path": path, "content": content}))
            };
            let absolute = || file.display().to_string();
            let on_disk = || std::fs::read_to_string(&file).unwrap();

            run("read", json!({"path": "a.txt"})).await.unwrap();
            std::fs::write(&file, "theirs\n").unwrap();
            let refused = write(absolute(), "mine\n").await.unwrap_err();
            assert!(refused.contains("changed since you last read"), "{refused}");
            // An edit elsewhere in the file does not show the chat what changed.
            let edit = json!({"path": "a.txt", "old_string": "s", "new_string": "s!"});
            run("edit", edit).await.unwrap();
            assert!(write("a.txt".into(), "mine\n").await.is_err());
            assert_eq!(on_disk(), "theirs!\n");

            // What the chat wrote itself it knows.
            run("read", json!({"path": absolute()})).await.unwrap();
            let edit = json!({"path": "a.txt", "old_string": "!", "new_string": "?"});
            run("edit", edit).await.unwrap();
            write("a.txt".into(), "mine\n").await.unwrap();
            write(absolute(), "again\n").await.unwrap();
            assert_eq!(on_disk(), "again\n");

            // No text can be shown of this, so reading it is enough.
            std::fs::write(&file, b"\xff\0").unwrap();
            assert!(write("a.txt".into(), "text\n").await.is_err());
            run("read", json!({"path": "a.txt"})).await.unwrap();
            write("a.txt".into(), "text\n").await.unwrap();
            assert_eq!(on_disk(), "text\n");
        }
    }
}
