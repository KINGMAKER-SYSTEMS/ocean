use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::PathBuf;

use super::walk_control::{WalkControl, WALK_BUDGET};
use crate::tools::path::resolve_against_cwd;
use crate::types::{AgentTool, AgentToolResult};

pub struct GlobTool {
    cwd: Option<PathBuf>,
}

impl Default for GlobTool {
    fn default() -> Self {
        Self::new()
    }
}

impl GlobTool {
    pub fn new() -> Self {
        Self { cwd: None }
    }

    pub fn for_cwd(cwd: PathBuf) -> Self {
        Self { cwd: Some(cwd) }
    }
}

#[async_trait]
impl AgentTool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }
    fn concurrency(&self) -> crate::types::Concurrency {
        crate::types::Concurrency::Shared
    }
    fn description(&self) -> &str {
        "Expand a glob pattern (e.g. 'src/**/*.rs') and return matching paths."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"pattern": {"type": "string"}, "max": {"type": "integer", "default": 500}},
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
        let max = args.get("max").and_then(|v| v.as_u64()).unwrap_or(500) as usize;

        let (_guard, control) = WalkControl::new(WALK_BUDGET);
        let result = tokio::task::spawn_blocking(move || {
            expand_pattern(&pattern, &display_pattern, max, &control)
        })
        .await
        .map_err(|e| e.to_string())??;
        Ok(AgentToolResult::text(if result.is_empty() {
            "(no matches)".to_string()
        } else {
            result
        }))
    }
}

// glob::Paths::next can scan an entire non-matching tree without yielding.
// Walk every entry instead, so cancellation also covers non-matching searches.
fn expand_pattern(
    pattern: &str,
    display_pattern: &str,
    max: usize,
    control: &WalkControl,
) -> Result<String, String> {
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
    // canonicalize a wildcard/symlink path. Keep the literal prefix for output.
    let normalize = |path: &std::path::Path| {
        path.components()
            .filter(|component| !matches!(component, std::path::Component::CurDir))
            .collect::<PathBuf>()
    };
    let normalized_pattern = normalize(std::path::Path::new(match_pattern));
    let matcher = glob::Pattern::new(&normalized_pattern.to_string_lossy())
        .map_err(|e| format!("glob {display_pattern}: {e}"))?;
    let wildcard = pattern.find(['*', '?', '[']);
    let prefix_end = wildcard.map(|at| {
        pattern[..at]
            .rfind(std::path::is_separator)
            .map_or(0, |separator| separator + 1)
    });
    let prefix = &pattern[..prefix_end.unwrap_or(pattern.len())];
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
    if prefix_end.is_some() {
        while let Ok(relative) = root.strip_prefix(".") {
            root = relative.to_path_buf();
        }
    }
    let tail = &pattern[prefix_end.unwrap_or(pattern.len())..];
    let remaining = std::path::Path::new(tail).components().count();
    let recursive = std::path::Path::new(tail)
        .components()
        .any(|component| component.as_os_str() == "**");
    let options = glob::MatchOptions {
        require_literal_separator: true,
        ..Default::default()
    };
    let mut buf = String::new();
    let mut count = 0;
    let mut pending = vec![(root, 0)];
    while let Some((path, depth)) = pending.pop() {
        control.check()?;
        // An empty relative prefix means process cwd, but returned paths stay
        // relative without an added "./".
        let lookup = if path.as_os_str().is_empty() {
            std::path::Path::new(".")
        } else {
            path.as_path()
        };
        // symlink_metadata preserves dangling symlinks as glob matches.
        if std::fs::symlink_metadata(lookup).is_err() {
            continue;
        }
        let is_dir = lookup.is_dir();
        if !path.as_os_str().is_empty()
            && matcher.matches_path_with(&normalize(&path), options)
            && (!directories_only || is_dir)
        {
            if count >= max {
                buf.push_str(&format!("... (truncated at {max})\n"));
                break;
            }
            buf.push_str(&format!("{}\n", path.display()));
            count += 1;
        }
        if is_dir && (recursive || depth < remaining) {
            let Ok(entries) = std::fs::read_dir(lookup) else {
                continue;
            };
            let mut children = Vec::new();
            for entry in entries {
                control.check()?;
                if let Ok(entry) = entry {
                    children.push(path.join(entry.file_name()));
                }
            }
            control.check()?;
            children.sort();
            pending.extend(children.into_iter().rev().map(|path| (path, depth + 1)));
        }
    }
    control.check()?;
    Ok(buf)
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
            let actual = expand_pattern(&pattern, &pattern, 500, &control).unwrap();
            let mut actual = actual.lines().map(str::to_owned).collect::<Vec<_>>();
            expected.sort();
            actual.sort();
            assert_eq!(actual, expected, "pattern: {pattern}");
        }
        assert!(expand_pattern("[", "[", 500, &control).is_err());
        let (_guard, expired) = WalkControl::new(std::time::Duration::ZERO);
        assert!(expand_pattern("/**/*", "/**/*", 500, &expired)
            .unwrap_err()
            .contains("time budget"));
        let (guard, cancelled) = WalkControl::new(WALK_BUDGET);
        drop(guard);
        assert!(expand_pattern("/**/*", "/**/*", 500, &cancelled)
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
