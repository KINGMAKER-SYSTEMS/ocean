use super::result_window::{number, ResultWindow};
use crate::artifacts::SharedArtifacts;
use async_trait::async_trait;
use ignore::WalkBuilder;
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::PathBuf;

use super::walk_control::{WalkControl, WALK_BUDGET};
use crate::tools::path::resolve_against_cwd;
use crate::types::{AgentTool, AgentToolResult};

/// Files larger than this are skipped entirely (almost certainly generated or
/// binary-ish; reading them into memory per-search is pure waste).
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Max chars of a matched line shown in the output. A minified bundle with one
/// enormous line would otherwise dump hundreds of KB into a single match row.
const MAX_LINE_CHARS: usize = 500;

fn clip_line(line: &str) -> String {
    if line.chars().nth(MAX_LINE_CHARS).is_none() {
        return line.to_string();
    }
    let clipped: String = line.chars().take(MAX_LINE_CHARS).collect();
    format!("{clipped}… [line clipped]")
}

pub struct GrepTool {
    cwd: Option<PathBuf>,
    artifacts: Option<SharedArtifacts>,
}

impl Default for GrepTool {
    fn default() -> Self {
        Self::new()
    }
}

impl GrepTool {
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
impl AgentTool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }
    fn concurrency(&self) -> crate::types::Concurrency {
        crate::types::Concurrency::Shared
    }
    fn description(&self) -> &str {
        "Search file contents under a directory with a regular expression (falls back to a \
         literal substring if the pattern is not valid regex). Honors .gitignore by default."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Regex to search for (Rust regex syntax); an invalid regex is searched as a literal substring"},
                "path": {"type": "string", "description": "Directory to search (default: cwd)"},
                "max_matches": {"type": "integer", "default": 200},
                "offset": {"type": "integer", "description": "1-based match offset"}
            },
            "required": ["pattern"]
        })
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let pattern = args
            .get("pattern")
            .and_then(|v| v.as_str())
            .ok_or("missing 'pattern'")?
            .to_string();
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or(".")
            .to_string();
        let path = resolve_against_cwd(self.cwd.as_deref(), &path);
        let window = ResultWindow::new(
            number(&args, "offset", 1),
            number(&args, "max_matches", 200),
            self.artifacts.is_some(),
        );
        let artifacts = self.artifacts.clone();
        // Regex when the pattern compiles, literal substring otherwise. The
        // fallback keeps the tool forgiving: a model that meant `foo(` literally
        // still gets matches instead of a hard error, and the note in the output
        // makes the interpretation explicit.
        let compiled = regex::Regex::new(&pattern).ok();
        let literal_fallback = compiled.is_none();

        let (_guard, control) = WalkControl::new(WALK_BUDGET);
        let result = tokio::task::spawn_blocking(move || {
            search(&path, &pattern, compiled.as_ref(), window, &control)
        })
        .await
        .map_err(|e| e.to_string())??;

        Ok(result.finish(
            "grep",
            artifacts.as_ref(),
            if literal_fallback {
                "(pattern is not valid regex; searched as a literal substring)\n"
            } else {
                ""
            },
            "(no matches)",
        ))
    }
}

fn search(
    path: &std::path::Path,
    pattern: &str,
    compiled: Option<&regex::Regex>,
    mut window: ResultWindow,
    control: &WalkControl,
) -> Result<ResultWindow, String> {
    let matches_line = |line: &str| -> bool {
        match compiled {
            Some(re) => re.is_match(line),
            None => line.contains(pattern),
        }
    };
    control.check()?;
    let walker = WalkBuilder::new(path).follow_links(false).build();
    for entry in walker {
        control.check()?;
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                window.fail("walk_io");
                continue;
            }
        };
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        // Size guard: skip anything over the cap rather than pulling a
        // multi-hundred-MB artifact into memory per file.
        if entry
            .metadata()
            .map(|m| m.len() > MAX_FILE_BYTES)
            .unwrap_or(false)
        {
            continue;
        }
        let mut text = String::new();
        match fs::File::open(p)
            .and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text))
        {
            Ok(_) if text.len() as u64 <= MAX_FILE_BYTES => {}
            Ok(_) => continue, // file grew past the search size guard
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => continue, // binary
            Err(_) => {
                window.fail("walk_io");
                continue;
            }
        }
        for (i, line) in text.lines().enumerate() {
            control.check()?;
            if matches_line(line) {
                let raw = format!("{}:{}:{}\n", p.display(), i + 1, line);
                let preview = format!("{}:{}:{}\n", p.display(), i + 1, clip_line(line));
                window.push(&raw, &preview);
            }
        }
    }
    control.check()?;
    Ok(window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn final_file_exact_fit_and_extra_match() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("only");
        fs::write(&path, "needle( α\nneedle( β\n").unwrap();
        let tool = GrepTool::for_cwd(dir.path().into());
        let result = tool
            .execute("test", json!({"pattern":"needle(", "max_matches":2}))
            .await
            .unwrap();
        assert!(result.output_meta().unwrap().complete);
        assert!(result.content[0]
            .as_text()
            .unwrap()
            .contains("literal substring"));
        let result = tool
            .execute("test", json!({"pattern":"needle(", "max_matches":1}))
            .await
            .unwrap();
        assert_eq!(result.details["records"]["overflow"], true);
        assert_eq!(result.details["records"]["next_offset"], 2);
        assert!(!result.content[0].as_text().unwrap().contains("β"));
    }

    #[tokio::test]
    async fn search_honors_gitignore_and_reports_walk_failure() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(dir.path().join("ignored.txt"), "needle ignored").unwrap();
        fs::write(dir.path().join("included.txt"), "needle included").unwrap();
        let tool =
            GrepTool::for_cwd(dir.path().into()).with_artifacts(crate::artifacts::new_shared());
        let result = tool
            .execute("test", json!({"pattern":"needle", "max_matches":1}))
            .await
            .unwrap();
        assert!(result.output_meta().unwrap().complete);
        assert_eq!(result.details["records"]["total"], 1);
        assert!(result.content[0].as_text().unwrap().contains("included"));
        let result = tool
            .execute("test", json!({"pattern":"needle", "path":"missing"}))
            .await
            .unwrap();
        assert_eq!(
            result
                .output_meta()
                .unwrap()
                .capture_failure
                .as_ref()
                .unwrap()
                .reason,
            "walk_io"
        );
        assert!(result.details["records"]["total"].is_null());
        assert!(result.details["records"]["overflow"].is_null());
        assert!(!result.content[0].as_text().unwrap().contains("artifact://"));
    }

    #[test]
    fn grep_rejects_expired_and_cancelled_walks() {
        let (guard, control) = WalkControl::new(WALK_BUDGET);
        drop(guard);
        assert!(search(
            std::path::Path::new("/"),
            "absent",
            None,
            ResultWindow::new(1, 200, false),
            &control
        )
        .unwrap_err()
        .contains("cancelled"));
        let (_guard, control) = WalkControl::new(std::time::Duration::ZERO);
        assert!(search(
            std::path::Path::new("/"),
            "absent",
            None,
            ResultWindow::new(1, 200, false),
            &control
        )
        .unwrap_err()
        .contains("time budget"));
    }
}
