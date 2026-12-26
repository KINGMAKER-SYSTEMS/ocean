use super::native_search;
use super::result_window::{number, ResultWindow};
use crate::artifacts::SharedArtifacts;
use async_trait::async_trait;
use ignore::WalkBuilder;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::walk_control::{WalkControl, WALK_BUDGET};
use crate::tools::path::{places, resolve_against_cwd};
use crate::types::{AgentTool, AgentToolResult};

/// Files larger than this are skipped entirely (almost certainly generated or
/// binary-ish; reading them into memory per-search is pure waste).
pub(super) const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Max chars of a matched line shown in the output. A minified bundle with one
/// enormous line would otherwise dump hundreds of KB into a single match row.
const MAX_LINE_CHARS: usize = 500;

pub(super) fn clip_line(line: &str) -> Cow<'_, str> {
    match line.char_indices().nth(MAX_LINE_CHARS) {
        None => line.into(),
        Some((end, _)) => format!("{}… [line clipped]", &line[..end]).into(),
    }
}

/// What does the searching for `grep`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchEngine {
    /// One file after the other, in the order the disk lists them.
    #[default]
    Classic,
    /// The `ocean-search` crate: several files at a time, in path order, and no
    /// links to files. The tool gets more options and names the files inside the
    /// session folder relative to it. Do not offer it on Windows, where it does
    /// not leave out files with the hidden attribute.
    Native,
}

#[derive(Default)]
pub struct GrepTool {
    cwd: Option<PathBuf>,
    engine: SearchEngine,
    artifacts: Option<SharedArtifacts>,
}

impl GrepTool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_cwd(cwd: PathBuf) -> Self {
        Self {
            cwd: Some(cwd),
            ..Self::default()
        }
    }

    pub fn with_engine(mut self, engine: SearchEngine) -> Self {
        self.engine = engine;
        self
    }

    pub(crate) fn with_artifacts(mut self, artifacts: SharedArtifacts) -> Self {
        self.artifacts = Some(artifacts);
        self
    }
}

#[async_trait]
impl AgentTool for GrepTool {
    fn places(&self, args: &Value) -> Vec<PathBuf> {
        places(self.cwd.as_deref(), args["path"].as_str())
    }
    fn name(&self) -> &str {
        "grep"
    }
    fn concurrency(&self) -> crate::types::Concurrency {
        crate::types::Concurrency::Shared
    }
    fn description(&self) -> &str {
        match self.engine {
            SearchEngine::Classic => {
                "Search file contents under a directory with a regular expression (falls back to a \
                 literal substring if the pattern is not valid regex). Honors .gitignore by default."
            }
            SearchEngine::Native => {
                "Search file contents under a directory with a regular expression (falls back to a \
                 literal substring if the pattern is not valid regex). Honors .gitignore by default. \
                 Use this instead of `rg` or `grep` in the shell to search files."
            }
        }
    }
    fn parameters(&self) -> Value {
        let mut parameters = json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Regex to search for (Rust regex syntax); an invalid regex is searched as a literal substring"},
                "path": {"type": "string", "description": "Directory to search (default: cwd)"},
                "max_matches": {"type": "integer", "default": 200},
                "offset": {"type": "integer", "description": "1-based match offset"}
            },
            "required": ["pattern"]
        });
        if self.engine == SearchEngine::Native {
            native_search::add_options(&mut parameters["properties"]);
        }
        parameters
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
        let mut window = ResultWindow::new(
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

        let native = match self.engine {
            SearchEngine::Classic => None,
            SearchEngine::Native => Some(native_search::request(
                &args,
                &path,
                &pattern,
                literal_fallback,
                &mut window,
            )?),
        };
        let cwd = self.cwd.clone();
        let (_guard, control) = WalkControl::new(WALK_BUDGET);
        let (window, details) = tokio::task::spawn_blocking(move || match native {
            None => classic_search(&path, &pattern, compiled.as_ref(), window, &control)
                .map(|window| (window, json!({"engine": "classic"}))),
            Some(request) => {
                native_search::search(&request, cwd.as_deref(), window, || control.check())
            }
        })
        .await
        .map_err(|e| e.to_string())??;

        let mut result = window.finish(
            "grep",
            artifacts.as_ref(),
            if literal_fallback {
                "(pattern is not valid regex; searched as a literal substring)\n"
            } else {
                ""
            },
            "(no matches)",
        );
        result.details["search"] = details;
        Ok(result)
    }
}

fn classic_search(
    path: &Path,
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
                let number = i + 1;
                window.push(
                    || format!("{}:{number}:{line}\n", p.display()),
                    || format!("{}:{number}:{}\n", p.display(), clip_line(line)),
                );
            }
        }
    }
    control.check()?;
    Ok(window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const ENGINES: [SearchEngine; 2] = [SearchEngine::Classic, SearchEngine::Native];

    /// The tool definitions open every prompt: one other byte in them, and no
    /// provider finds the prompt in its cache.
    #[test]
    fn the_definition_with_each_engine_is_frozen() {
        let definition = |engine| {
            let tool = GrepTool::new().with_engine(engine);
            let definition = serde_json::to_value(crate::types::tool_def(&tool)).unwrap();
            definition.to_string()
        };
        let classic = json!({
            "name": "grep",
            "description": "Search file contents under a directory with a regular expression (falls back to a literal substring if the pattern is not valid regex). Honors .gitignore by default.",
            "parameters": {
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Regex to search for (Rust regex syntax); an invalid regex is searched as a literal substring"},
                    "path": {"type": "string", "description": "Directory to search (default: cwd)"},
                    "max_matches": {"type": "integer", "default": 200},
                    "offset": {"type": "integer", "description": "1-based match offset"}
                },
                "required": ["pattern"]
            }
        });
        assert_eq!(definition(SearchEngine::Classic), classic.to_string());
        let native = json!({
            "name": "grep",
            "description": "Search file contents under a directory with a regular expression (falls back to a literal substring if the pattern is not valid regex). Honors .gitignore by default. Use this instead of `rg` or `grep` in the shell to search files.",
            "parameters": {
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Regex to search for (Rust regex syntax); an invalid regex is searched as a literal substring"},
                    "path": {"type": "string", "description": "Directory to search (default: cwd)"},
                    "max_matches": {"type": "integer", "default": 200},
                    "offset": {"type": "integer", "description": "1-based match offset"},
                    "glob": {"type": "string", "description": "Search only files that match: *.rs at any depth, or src/**/*.rs relative to path"},
                    "context": {"type": "integer", "minimum": 0, "maximum": 20, "default": 0, "description": "Lines to show before and after each match"},
                    "ignore_case": {"type": "boolean", "default": false},
                    "output": {"type": "string", "enum": ["lines", "files", "counts"], "default": "lines", "description": "lines: matching lines; files: paths of files with a match; counts: path:number of matching lines. With files or counts, max_matches and offset count files"}
                },
                "required": ["pattern"]
            }
        });
        assert_eq!(definition(SearchEngine::Native), native.to_string());
    }

    #[tokio::test]
    async fn classic_has_none_of_the_options_of_native() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "one\nneedle\nNEEDLE\n").unwrap();
        let result = GrepTool::for_cwd(dir.path().into())
            .execute(
                "test",
                json!({"pattern":"needle", "path":"a.txt", "glob":"*.rs", "context":1, "ignore_case":true, "output":"file"}),
            )
            .await
            .unwrap();
        assert_eq!(
            result.content[0].as_text().unwrap(),
            format!("{}:2:needle\n", path.display())
        );
    }

    #[tokio::test]
    async fn final_file_exact_fit_and_extra_match() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("only");
        fs::write(&path, "needle( α\nneedle( β\n").unwrap();
        for engine in ENGINES {
            let tool = GrepTool::for_cwd(dir.path().into()).with_engine(engine);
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
    }

    #[tokio::test]
    async fn search_honors_gitignore_and_reports_walk_failure() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(dir.path().join("ignored.txt"), "needle ignored").unwrap();
        fs::write(dir.path().join("included.txt"), "needle included").unwrap();
        for engine in ENGINES {
            let tool = GrepTool::for_cwd(dir.path().into())
                .with_engine(engine)
                .with_artifacts(crate::artifacts::new_shared());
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
    }

    #[test]
    fn grep_rejects_expired_and_cancelled_walks() {
        let root = Path::new("/");
        let errors = |control: &WalkControl| {
            let mut window = ResultWindow::new(1, 200, false);
            let request =
                native_search::request(&json!({}), root, "absent", true, &mut window).unwrap();
            [
                native_search::search(&request, None, window, || control.check()).unwrap_err(),
                classic_search(
                    root,
                    "absent",
                    None,
                    ResultWindow::new(1, 200, false),
                    control,
                )
                .unwrap_err(),
            ]
        };
        let (guard, control) = WalkControl::new(WALK_BUDGET);
        drop(guard);
        assert_eq!(errors(&control), ["filesystem walk cancelled"; 2]);
        let (_guard, control) = WalkControl::new(Duration::ZERO);
        assert_eq!(
            errors(&control),
            ["filesystem walk exceeded its time budget"; 2]
        );
    }

    /// Hundreds of millions of matches take either engine longer than its budget,
    /// and so does a slow pattern that matches nothing.
    #[test]
    fn dropping_the_call_stops_the_search() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let prose = "no digit in any of these words ".repeat(200) + "\n";
        let slow = "(?:[a-z ]{0,40}[aeiou]){1,40}[0-9]";
        for (line, pattern) in [("x\n", "x"), (&prose, slow)] {
            let dir = tempfile::tempdir().unwrap();
            let first = dir.path().join("0");
            fs::write(&first, line.repeat(MAX_FILE_BYTES as usize / line.len())).unwrap();
            for link in 1..300 {
                fs::hard_link(&first, dir.path().join(link.to_string())).unwrap();
            }
            for engine in ENGINES {
                let tool = GrepTool::for_cwd(dir.path().into()).with_engine(engine);
                runtime.block_on(async {
                    let call = tool.execute("test", json!({"pattern": pattern}));
                    assert!(tokio::time::timeout(Duration::from_millis(200), call)
                        .await
                        .is_err());
                    // The only blocking thread is free once the search has ended.
                    let dropped = Instant::now();
                    tokio::task::spawn_blocking(|| ()).await.unwrap();
                    let took = dropped.elapsed();
                    assert!(took < WALK_BUDGET / 3, "{engine:?}, {pattern}: {took:?}");
                });
            }
        }
    }

    #[tokio::test]
    async fn details_name_the_engine_and_count_what_native_skipped() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("match"), "needle").unwrap();
        fs::write(dir.path().join("no match"), "other").unwrap();
        fs::write(dir.path().join("binary"), b"needle\0\xff").unwrap();
        fs::File::create(dir.path().join("large"))
            .and_then(|file| file.set_len(MAX_FILE_BYTES + 1))
            .unwrap();
        let details = |engine| {
            let tool = GrepTool::for_cwd(dir.path().into()).with_engine(engine);
            async move {
                let result = tool.execute("test", json!({"pattern":"needle"})).await;
                result.unwrap().details["search"].clone()
            }
        };
        assert_eq!(
            details(SearchEngine::default()).await,
            json!({"engine": "classic"})
        );
        assert_eq!(
            details(SearchEngine::Native).await,
            json!({
                "engine": "native",
                "files_searched": 2,
                "skipped": {
                    "binary": 1,
                    "oversized": 1,
                    "vanished": 0,
                    "open_errors": 0,
                    "read_errors": 0,
                    "not_regular": 0,
                    "symlinks": 0,
                    "special": 0,
                    "search_errors": 0,
                    "filtered": 0,
                    "directory_errors": 0,
                    "linked_files": 0,
                },
            })
        );
    }

    #[tokio::test]
    async fn native_refuses_a_pattern_over_its_own_size_limit() {
        // Between the 8 MiB of the engine and the 10 MiB of `regex::Regex`.
        let pattern = r"\w{185}";
        assert!(regex::Regex::new(pattern).is_ok());
        let dir = tempfile::tempdir().unwrap();
        let tool = GrepTool::for_cwd(dir.path().into()).with_engine(SearchEngine::Native);
        let error = tool
            .execute("test", json!({"pattern": pattern}))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            "regex error: compiled regex exceeds size limit of 8388608"
        );
    }
}
