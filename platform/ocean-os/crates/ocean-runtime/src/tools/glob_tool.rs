use super::result_window::{number, ResultWindow};
use crate::artifacts::SharedArtifacts;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::PathBuf;

use super::walk_control::{WalkControl, WALK_BUDGET};
use crate::tools::path::{places, resolve_against_cwd};
use crate::tools::save::is_unfinished;
use crate::types::{AgentTool, AgentToolResult};

pub struct GlobTool {
    cwd: Option<PathBuf>,
    artifacts: Option<SharedArtifacts>,
}

impl Default for GlobTool {
    fn default() -> Self {
        Self::new()
    }
}

impl GlobTool {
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
impl AgentTool for GlobTool {
    fn places(&self, args: &Value) -> Vec<PathBuf> {
        let prefix = args["pattern"].as_str().map(literal_prefix);
        places(self.cwd.as_deref(), prefix)
    }
    fn name(&self) -> &str {
        "glob"
    }
    fn concurrency(&self) -> crate::types::Concurrency {
        crate::types::Concurrency::Shared
    }
    fn description(&self) -> &str {
        "Expand a glob pattern (e.g. 'src/**/*.rs') and return matching paths. Interior './' after the first wildcard is omitted from output; interior literal-prefix dots are preserved. Unbound relative wildcard results omit leading './'."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"pattern": {"type": "string"}, "max": {"type": "integer", "default": 500}, "offset": {"type": "integer", "description": "1-based match offset"}},
            "required": ["pattern"]
        })
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let supplied_pattern = args
            .get("pattern")
            .and_then(|v| v.as_str())
            .ok_or("missing 'pattern'")?;
        let display_pattern = supplied_pattern.to_string();
        let pattern = resolve_against_cwd(self.cwd.as_deref(), supplied_pattern)
            .to_string_lossy()
            .into_owned();
        let window = ResultWindow::new(
            number(&args, "offset", 1),
            number(&args, "max", 500),
            self.artifacts.is_some(),
        );
        let artifacts = self.artifacts.clone();
        let (_guard, control) = WalkControl::new(WALK_BUDGET);
        let result = tokio::task::spawn_blocking(move || {
            expand_pattern(&pattern, &display_pattern, window, &control)
        })
        .await
        .map_err(|e| e.to_string())??;
        Ok(result.finish("glob", artifacts.as_ref(), "", "(no matches)"))
    }
}

/// The start of a pattern, up to the first folder of which only a pattern is known.
fn literal_prefix(pattern: &str) -> &str {
    let Some(wildcard) = pattern.find(['*', '?', '[']) else {
        return pattern;
    };
    let folder = pattern[..wildcard].rfind(std::path::is_separator);
    &pattern[..folder.map_or(0, |separator| separator + 1)]
}

// glob::Paths::next can scan an entire non-matching tree without yielding.
// Walk every entry instead, so cancellation also covers non-matching searches.
fn expand_pattern(
    pattern: &str,
    display_pattern: &str,
    mut window: ResultWindow,
    control: &WalkControl,
) -> Result<ResultWindow, String> {
    control.check()?;
    let directories_only = pattern.ends_with(std::path::is_separator)
        || std::path::Path::new(pattern)
            .file_name()
            .is_some_and(|name| name == "**");
    let match_pattern = pattern.trim_end_matches(std::path::is_separator);
    let match_pattern = if match_pattern.is_empty() {
        pattern
    } else {
        match_pattern
    };
    // Normalize only separators and "." for matching; never resolve ".." or
    // canonicalize a wildcard/symlink path. Output retains literal-prefix dots,
    // but intentionally omits interior dots after the first wildcard (#358).
    // This is a lexical contract, not exact glob::glob output compatibility.
    let normalize = |path: &std::path::Path| {
        path.components()
            .filter(|component| !matches!(component, std::path::Component::CurDir))
            .collect::<PathBuf>()
    };
    let normalized_pattern = normalize(std::path::Path::new(match_pattern));
    let matcher = glob::Pattern::new(&normalized_pattern.to_string_lossy())
        .map_err(|e| format!("glob {display_pattern}: {e}"))?;
    let prefix = literal_prefix(pattern);
    let tail = &pattern[prefix.len()..];
    let mut root = PathBuf::new();
    for component in std::path::Path::new(prefix)
        .components()
        .take_while(|component| {
            matches!(
                component,
                std::path::Component::Prefix(_) | std::path::Component::RootDir
            )
        })
    {
        root.push(component);
    }
    // Preserve interior "." components in displayed paths, as glob::glob does,
    // while folding repeated/trailing separators.
    let anchor_len = root.as_os_str().len();
    for part in prefix[anchor_len..]
        .split(std::path::is_separator)
        .filter(|part| !part.is_empty())
    {
        if root == std::path::Path::new(".") {
            root.clear();
        }
        root.push(part);
    }
    // glob::glob omits a leading "./" in relative wildcard results.
    if !tail.is_empty() {
        while let Ok(relative) = root.strip_prefix(".") {
            root = relative.to_path_buf();
        }
    }
    let remaining = std::path::Path::new(tail).components().count();
    let recursive = std::path::Path::new(tail)
        .components()
        .any(|component| component.as_os_str() == "**");
    let options = glob::MatchOptions {
        require_literal_separator: true,
        ..Default::default()
    };
    let mut pending = vec![(root, 0)];
    let mut pending_bytes = pending[0].0.as_os_str().len() + 64;
    while let Some((path, depth)) = pending.pop() {
        pending_bytes -= path.as_os_str().len() + 64;
        control.check()?;
        // An empty relative prefix means process cwd, but returned paths stay
        // relative without an added "./".
        let lookup = if path.as_os_str().is_empty() {
            std::path::Path::new(".")
        } else {
            path.as_path()
        };
        // symlink_metadata preserves dangling symlinks as glob matches.
        if let Err(error) = std::fs::symlink_metadata(lookup) {
            if depth != 0 || error.kind() != std::io::ErrorKind::NotFound {
                window.fail("walk_io");
            }
            continue;
        }
        let is_dir = lookup.is_dir();
        if !path.as_os_str().is_empty()
            && matcher.matches_path_with(&normalize(&path), options)
            && (!directories_only || is_dir)
        {
            let row = format!("{}\n", path.display());
            window.push(|| &row, || &row);
        }
        if is_dir && (recursive || depth < remaining) {
            let Ok(entries) = std::fs::read_dir(lookup) else {
                window.fail("walk_io");
                continue;
            };
            let mut children = Vec::new();
            for entry in entries {
                control.check()?;
                if let Ok(entry) = entry {
                    if is_unfinished(&entry.file_name()) {
                        continue;
                    }
                    let child = path.join(entry.file_name());
                    pending_bytes += child.as_os_str().len() + 64;
                    if pending_bytes > crate::artifacts::MAX_DURABLE_ENTRY_BYTES {
                        return Err("glob capture incomplete: walk sorting quota exceeded".into());
                    }
                    children.push(child);
                } else {
                    window.fail("walk_io");
                }
            }
            control.check()?;
            children.sort();
            pending.extend(children.into_iter().rev().map(|path| (path, depth + 1)));
        }
    }
    control.check()?;
    Ok(window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::AgentTool;
    use serde_json::json;
    use uuid::Uuid;

    async fn assert_glob_matches_legacy(tool: GlobTool, supplied: &str, resolved: &str) {
        let expected = glob::glob(resolved)
            .unwrap()
            .flatten()
            .map(|path| format!("{}\n", path.display()))
            .collect::<String>();
        let expected = if expected.is_empty() {
            "(no matches)".to_string()
        } else {
            expected
        };
        let result = tool
            .execute("fixture", json!({"pattern": supplied}))
            .await
            .unwrap();
        assert_eq!(result.content[0].as_text().unwrap(), expected, "{supplied}");
    }

    fn spelled_row(root: &std::path::Path, suffix: &str) -> String {
        let mut path = root.to_path_buf();
        // Push separately to use native separators without normalizing away dots.
        for part in suffix.split('/') {
            path.push(part);
        }
        format!("{}\n", path.display())
    }

    async fn assert_glob_spelling(tool: GlobTool, pattern: &str, expected: &str) {
        let result = tool
            .execute("fixture", json!({"pattern": pattern}))
            .await
            .unwrap();
        // Compare strings: Path equality would hide the lexical dot difference.
        assert_eq!(result.content[0].as_text().unwrap(), expected, "{pattern}");
    }

    #[test]
    fn glob_patterns_unbound_use_process_cwd() {
        const CHILD: &str = "OCEAN_GLOB_CWD_FIXTURE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                for pattern in [
                    "*.rs",
                    "**/*.rs",
                    "./*.rs",
                    "./**/*.rs",
                    "src//*.rs",
                    "*",
                    "**",
                    "**/",
                    ".",
                    "./",
                    "",
                ] {
                    assert_glob_matches_legacy(GlobTool::new(), pattern, pattern).await;
                }
                let expected = ["src/[x].rs", "src/lib.rs"]
                    .map(|suffix| spelled_row(std::path::Path::new(""), suffix))
                    .concat();
                for pattern in ["*/./*.rs", "*/././*.rs", "*/.//*.rs", "./*/./*.rs"] {
                    assert_glob_spelling(GlobTool::new(), pattern, &expected).await;
                }
            });
            return;
        }
        let root = std::env::temp_dir().join(format!("ocean-glob-patterns-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.as_path().join("src")).unwrap();
        std::fs::write(root.as_path().join("main.rs"), "fixture").unwrap();
        std::fs::write(root.as_path().join("src/lib.rs"), "fixture").unwrap();
        std::fs::write(root.as_path().join("src/[x].rs"), "fixture").unwrap();
        // Set cwd only in a child process; parallel tests retain their own cwd.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tools::glob_tool::tests::glob_patterns_unbound_use_process_cwd",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .current_dir(root.as_path())
            .output()
            .unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn glob_patterns_normalized_bound_paths() {
        let root = std::env::temp_dir().join(format!("ocean-glob-patterns-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.as_path().join("src")).unwrap();
        std::fs::write(root.as_path().join("src/lib.rs"), "fixture").unwrap();
        std::fs::write(root.as_path().join("src/[x].rs"), "fixture").unwrap();
        for pattern in [
            "./src/*.rs",
            "src//*.rs",
            "./src//*.rs",
            "src/./*.rs",
            "src/../src/*.rs",
            "src/[l]ib.rs",
            "src/.",
            "src/./",
            "src/[[]x].rs",
        ] {
            let resolved = root.as_path().join(pattern).to_string_lossy().into_owned();
            assert_glob_matches_legacy(
                GlobTool::for_cwd(root.as_path().to_path_buf()),
                pattern,
                &resolved,
            )
            .await;
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn glob_tail_dots_have_normalized_output_spelling() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "fixture").unwrap();
        std::fs::write(root.join("src/nested/deep.rs"), "fixture").unwrap();
        for (pattern, suffix) in [
            ("*/./*.rs", "src/lib.rs"),
            ("*/././*.rs", "src/lib.rs"),
            ("*/.//*.rs", "src/lib.rs"),
            ("**/./*.rs", "src/lib.rs\nsrc/nested/deep.rs"),
            ("./*/./*.rs", "./src/lib.rs"),
            ("src/./*.rs", "src/./lib.rs"),
            ("src/../*/./*.rs", "src/../src/lib.rs"),
        ] {
            let expected = suffix
                .lines()
                .map(|suffix| spelled_row(&root, suffix))
                .collect::<String>();
            assert_glob_spelling(GlobTool::for_cwd(root.clone()), pattern, &expected).await;
            let absolute = format!("{}/{pattern}", root.display());
            assert_glob_spelling(GlobTool::new(), &absolute, &expected).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn glob_tail_dots_preserve_symlink_and_parent_lookup() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        std::fs::create_dir_all(root.join("real/src")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("real/src/lib.rs"), "fixture").unwrap();
        std::fs::write(
            root.join("src/wrong.rs"),
            "must not match via lexical parent folding",
        )
        .unwrap();
        std::os::unix::fs::symlink("real/src", root.join("linked")).unwrap();
        for (pattern, suffix) in [
            ("linked/../*/./*.rs", "linked/../src/lib.rs"),
            ("*/./lib.rs", "linked/lib.rs"),
        ] {
            assert_glob_spelling(
                GlobTool::for_cwd(root.clone()),
                pattern,
                &spelled_row(&root, suffix),
            )
            .await;
        }
    }

    #[test]
    fn controlled_glob_matches_existing_glob_semantics() {
        let root = std::env::temp_dir().join(format!("ocean-glob-walk-{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        for path in [
            "src/main.rs",
            "src/nested/lib.rs",
            ".hidden/a.rs",
            "src/a.txt",
        ] {
            std::fs::write(root.join(path), "fixture").unwrap();
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("missing", root.join("dangling")).unwrap();
            std::os::unix::fs::symlink("src", root.join("linked")).unwrap();
        }
        let (_guard, control) = WalkControl::new(WALK_BUDGET);
        for suffix in [
            "*",
            "**/*.rs",
            "src/*",
            "src/",
            "src/**",
            "src",
            "absent",
            "**/missing",
            "[s]rc/*.rs",
            "*/nested/*.rs",
        ] {
            let pattern = format!("{}/{suffix}", root.display());
            let mut expected = glob::glob(&pattern)
                .unwrap()
                .flatten()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>();
            let actual = expand_pattern(
                &pattern,
                &pattern,
                ResultWindow::new(1, 500, false),
                &control,
            )
            .unwrap();
            let actual = actual.finish("glob", None, "", "");
            let mut actual = actual.content[0]
                .as_text()
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            expected.sort();
            actual.sort();
            assert_eq!(actual, expected, "pattern: {pattern}");
        }
        assert!(expand_pattern("[", "[", ResultWindow::new(1, 500, false), &control).is_err());
        let (_guard, expired) = WalkControl::new(std::time::Duration::ZERO);
        assert!(
            expand_pattern("/**/*", "/**/*", ResultWindow::new(1, 500, false), &expired)
                .unwrap_err()
                .contains("time budget")
        );
        let (guard, cancelled) = WalkControl::new(WALK_BUDGET);
        drop(guard);
        assert!(expand_pattern(
            "/**/*",
            "/**/*",
            ResultWindow::new(1, 500, false),
            &cancelled
        )
        .unwrap_err()
        .contains("cancelled"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn glob_resolves_relative_pattern_against_bound_cwd() {
        let root = std::env::temp_dir().join(format!("ocean-glob-cwd-{}", Uuid::new_v4()));
        let nested = root.join("src");
        std::fs::create_dir_all(&nested).expect("create temp tree");
        std::fs::write(nested.join("main.rs"), "fn main() {}\n").expect("write fixture");

        let tool = GlobTool::for_cwd(root.clone());
        let out = AgentTool::execute(&tool, "test", json!({"pattern":"src/*.rs"}))
            .await
            .expect("glob succeeds")
            .content
            .into_iter()
            .filter_map(|content| content.as_text().map(ToOwned::to_owned))
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            out.contains(&root.join("src/main.rs").display().to_string()),
            "glob output should be rooted at bound cwd, got: {out}"
        );

        let _ = std::fs::remove_dir_all(root);
    }
}
