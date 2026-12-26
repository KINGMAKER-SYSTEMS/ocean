use super::result_window::{number, ResultWindow};
use crate::artifacts::SharedArtifacts;
use std::path::PathBuf;

use super::walk_control::{WalkControl, WALK_BUDGET};
use async_trait::async_trait;
use serde_json::{json, Value};
#[cfg(test)]
use tokio::fs;

use crate::tools::path::{places, resolve_against_cwd};
use crate::tools::save::is_unfinished;
use crate::types::{AgentTool, AgentToolResult};

pub struct LsTool {
    cwd: Option<PathBuf>,
    artifacts: Option<SharedArtifacts>,
}

impl Default for LsTool {
    fn default() -> Self {
        Self::new()
    }
}

impl LsTool {
    pub fn new() -> Self {
        Self {
            cwd: None,
            artifacts: None,
        }
    }

    pub fn for_cwd(cwd: PathBuf) -> Self {
        Self {
            cwd: Some(cwd),
            artifacts: None,
        }
    }
    pub(crate) fn with_artifacts(mut self, artifacts: SharedArtifacts) -> Self {
        self.artifacts = Some(artifacts);
        self
    }
}

#[async_trait]
impl AgentTool for LsTool {
    fn places(&self, args: &Value) -> Vec<PathBuf> {
        places(self.cwd.as_deref(), args["path"].as_str())
    }
    fn execute_timeout(&self, _args: &Value) -> std::time::Duration {
        std::time::Duration::from_secs(120)
    }

    fn name(&self) -> &str {
        "ls"
    }
    fn concurrency(&self) -> crate::types::Concurrency {
        crate::types::Concurrency::Shared
    }
    fn description(&self) -> &str {
        "List entries in a directory. Returns name and kind (file/dir/symlink)."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "offset": {"type": "integer", "description": "1-based entry offset"}, "max": {"type": "integer", "default": 1000}},
            "required": ["path"]
        })
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("missing 'path'")?;
        let display_path = path.to_string();
        let path = resolve_against_cwd(self.cwd.as_deref(), path);
        let artifacts = self.artifacts.clone();
        let window = ResultWindow::new(
            number(&args, "offset", 1),
            number(&args, "max", MAX_ENTRIES).min(MAX_ENTRIES),
            artifacts.is_some(),
        );
        let (_guard, control) = WalkControl::new(WALK_BUDGET);
        let result =
            tokio::task::spawn_blocking(move || list(&path, &display_path, window, &control))
                .await
                .map_err(|e| e.to_string())??;
        Ok(result.finish("ls", artifacts.as_ref(), "", ""))
    }
}

fn list(
    path: &std::path::Path,
    display_path: &str,
    mut window: ResultWindow,
    control: &WalkControl,
) -> Result<ResultWindow, String> {
    control.check()?;
    let read = std::fs::read_dir(path).map_err(|e| format!("ls {display_path}: {e}"))?;
    // Collect, then sort: raw `read_dir` order is filesystem-dependent, so
    // two identical calls could return differently-ordered listings —
    // confusing for the model and hostile to prompt caching. Dirs first,
    // then alphabetical within each kind.
    let mut entries: Vec<(&'static str, String)> = Vec::new();
    let mut memory = 0usize;
    for entry in read {
        control.check()?;
        let entry = entry.map_err(|e| format!("listing incomplete: {e}"))?;
        if is_unfinished(&entry.file_name()) {
            continue;
        }
        let ft = entry
            .file_type()
            .map_err(|e| format!("listing incomplete: {e}"))?;
        let kind = if ft.is_dir() {
            "dir"
        } else if ft.is_symlink() {
            "symlink"
        } else {
            "file"
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        memory += name.len() + 64;
        if memory > crate::artifacts::MAX_DURABLE_ENTRY_BYTES {
            return Err("listing incomplete: directory sorting quota exceeded".to_string());
        }
        entries.push((kind, name));
    }
    control.check()?;
    entries.sort_by(|a, b| {
        let rank = |k: &str| if k == "dir" { 0 } else { 1 };
        rank(a.0).cmp(&rank(b.0)).then_with(|| a.1.cmp(&b.1))
    });
    for (kind, name) in entries {
        control.check()?;
        let row = format!("{kind}\t{name}\n");
        window.push(|| &row, || &row);
    }
    control.check()?;
    Ok(window)
}

/// Max rows a single listing returns.
const MAX_ENTRIES: usize = 1000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ls_rejects_cancelled_and_expired_walks() {
        let dir = tempfile::tempdir().unwrap();
        let (guard, cancelled) = WalkControl::new(WALK_BUDGET);
        drop(guard);
        let (_guard, expired) = WalkControl::new(std::time::Duration::ZERO);
        for (control, reason) in [(&cancelled, "cancelled"), (&expired, "time budget")] {
            assert!(
                list(dir.path(), ".", ResultWindow::new(1, 10, false), control)
                    .unwrap_err()
                    .contains(reason)
            );
        }
    }

    /// Listings are deterministic (dirs first, then alpha) and capped with an
    /// explicit note — raw `read_dir` order is filesystem-dependent and a giant
    /// directory previously dumped every entry.
    #[tokio::test]
    async fn ls_sorts_dirs_first_alpha_and_caps() {
        let dir = std::env::temp_dir().join(format!("ocean-ls-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir).await;
        fs::create_dir_all(dir.join("zdir")).await.unwrap();
        fs::create_dir_all(dir.join("adir")).await.unwrap();
        fs::write(dir.join("bfile"), "x").await.unwrap();
        fs::write(dir.join("afile"), "x").await.unwrap();

        let out = LsTool::new()
            .execute("1", json!({ "path": dir.to_string_lossy() }))
            .await
            .unwrap();
        let text = out.content[0].as_text().unwrap().to_string();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            vec!["dir\tadir", "dir\tzdir", "file\tafile", "file\tbfile"],
            "dirs first, alpha within kind"
        );
        let _ = fs::remove_dir_all(&dir).await;
    }
}
