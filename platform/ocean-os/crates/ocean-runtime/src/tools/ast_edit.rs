use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ocean_ast::{query_targets, validate_syntax, Lang};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::walk_control::WalkControl;
use crate::capability::SharedTool;
use crate::progress::ToolProgress;
use crate::types::{AgentTool, AgentToolResult, Concurrency, ToolExecutionResult};

const SOURCE_LIMIT: usize = 64 * 1024;
const PREVIEW_LIMIT: usize = 12 * 1024;
const TARGET_LIMIT: usize = 64;
const ARG_LIMIT: usize = 2048;
const BUDGET: Duration = Duration::from_secs(5);
static COMMIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Preview {
    id: Uuid,
    path: PathBuf,
    target: PathBuf,
    before: String,
    after: String,
    approval: Option<Value>,
}

type Pending = Arc<Mutex<Option<Preview>>>;

pub(crate) fn for_turn(root: PathBuf, edits_enabled: bool) -> Vec<SharedTool> {
    let mut tools: Vec<SharedTool> = vec![Arc::new(Inspect {
        root: root.clone(),
        pending: None,
    })];
    if edits_enabled {
        let pending = Pending::default();
        tools.push(Arc::new(Inspect {
            root: root.clone(),
            pending: Some(pending.clone()),
        }));
        tools.push(Arc::new(Apply { root, pending }));
    }
    tools
}

struct Inspect {
    root: PathBuf,
    pending: Option<Pending>,
}

#[async_trait]
impl AgentTool for Inspect {
    fn name(&self) -> &str {
        if self.pending.is_some() {
            "ast_edit"
        } else {
            "ast_grep"
        }
    }

    fn description(&self) -> &str {
        if self.pending.is_some() {
            "Preview literal replacements for all distinct @target captures in one source file. Replaces the previous pending preview for this turn. Use ast_edit_apply with its preview_id to request operator approval."
        } else {
            "Read-only Tree-sitter query over one source file. Capture matching nodes as @target."
        }
    }

    fn parameters(&self) -> Value {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Workspace-relative source file"},
                "query": {"type": "string", "description": "Tree-sitter query with an @target capture"}
            },
            "required": ["path", "query"],
            "additionalProperties": false
        });
        if self.pending.is_some() {
            schema["properties"]["replacement"] = json!({"type": "string", "description": "Literal replacement text, empty to delete"});
            schema["required"] = json!(["path", "query", "replacement"]);
        }
        schema
    }

    fn concurrency(&self) -> Concurrency {
        if self.pending.is_some() {
            Concurrency::Exclusive
        } else {
            Concurrency::Shared
        }
    }

    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        if let Some(pending) = &self.pending {
            *pending.lock().map_err(err)? = None;
        }
        let path = PathBuf::from(arg(&args, "path")?);
        let query = arg(&args, "query")?.to_owned();
        let replacement = self
            .pending
            .as_ref()
            .map(|_| arg(&args, "replacement").map(str::to_owned))
            .transpose()?;
        let root = self.root.clone();
        let (_guard, control) = WalkControl::new(BUDGET);
        let (result, preview) = tokio::task::spawn_blocking(move || {
            inspect(&root, &path, &query, replacement.as_deref(), &control)
        })
        .await
        .map_err(err)??;
        if let Some(pending) = &self.pending {
            *pending.lock().map_err(err)? = preview;
        }
        Ok(output(result))
    }
}

fn inspect(
    root: &Path,
    path: &Path,
    query: &str,
    replacement: Option<&str>,
    control: &WalkControl,
) -> Result<(Value, Option<Preview>), String> {
    let (root, full_path, lang) = eligible_path(root, path)?;
    check_ignored(&root, &full_path, control)?;
    let (before, _) = read_source(&full_path)?;
    let ranges = query_targets(lang, &before, query, TARGET_LIMIT, || control.check())?;
    let mut preview = json!({"path": path, "before_version": version(&before)});
    if let Some(replacement) = replacement {
        let mut after = String::new();
        let mut end = 0;
        let mut changes = Vec::new();
        let mut display_bytes = 0;
        for range in ranges {
            let old = &before[range.clone()];
            if old == replacement {
                continue;
            }
            if range.start < end {
                return Err("overlapping @target captures; narrow the edit query".into());
            }
            display_bytes += old.len() + replacement.len();
            check_size(display_bytes)?;
            after.push_str(&before[end..range.start]);
            after.push_str(replacement);
            end = range.end;
            changes.push(json!({"start_byte": range.start, "end_byte": range.end,
                "before": old, "after": replacement}));
        }
        preview["replacement_count"] = json!(changes.len());
        preview["changes"] = json!(changes);
        if end == 0 {
            return Ok((preview, None));
        }
        after.push_str(&before[end..]);
        if after.len() > SOURCE_LIMIT {
            return Err("modified source exceeds the file size limit".into());
        }
        validate_syntax(lang, &after, || control.check())
            .map_err(|e| format!("replacement: {e}"))?;
        let id = Uuid::new_v4();
        preview["preview_id"] = json!(id);
        preview["after_version"] = json!(version(&after));
        check_size(preview.to_string().len())?;
        Ok((
            preview.clone(),
            Some(Preview {
                id,
                path: path.to_owned(),
                target: full_path,
                before,
                after,
                approval: Some(preview),
            }),
        ))
    } else {
        let mut matches = Vec::new();
        let mut display_bytes = 0;
        for range in ranges {
            let text = &before[range.clone()];
            display_bytes += text.len();
            check_size(display_bytes)?;
            matches.push(json!({"start_byte": range.start, "end_byte": range.end, "text": text}));
        }
        preview["match_count"] = json!(matches.len());
        preview["matches"] = json!(matches);
        check_size(preview.to_string().len())?;
        Ok((preview, None))
    }
}

struct Apply {
    root: PathBuf,
    pending: Pending,
}

#[async_trait]
impl AgentTool for Apply {
    fn name(&self) -> &str {
        "ast_edit_apply"
    }

    fn description(&self) -> &str {
        "Ask the operator to accept or reject the exact pending structural edit. Applies it atomically only if the preview is current."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"preview_id": {"type": "string"}},
            "required": ["preview_id"],
            "additionalProperties": false
        })
    }

    fn requires_permission(&self) -> bool {
        true
    }

    fn explicit_permission_preview(&self, args: &Value) -> Result<Option<Value>, String> {
        let id = preview_id(args)?;
        let mut pending = self.pending.lock().map_err(err)?;
        pending
            .as_mut()
            .filter(|p| p.id == id)
            .and_then(|p| p.approval.take())
            .map(Some)
            .ok_or_else(|| "unknown or already offered structural preview".into())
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
        let id = preview_id(&args)?;
        let preview = {
            let mut pending = self.pending.lock().map_err(err)?;
            if !pending
                .as_ref()
                .is_some_and(|p| p.id == id && p.approval.is_none())
            {
                return Err("unknown or unoffered structural preview".into());
            }
            pending.take().expect("preview checked above")
        };

        // Blocking preparation can stage a temporary file. Only the awaiting
        // tool future can publish it. A canceled or dropped future drops the
        // tempfile, including when the blocking worker completes afterward.
        let root = self.root.clone();
        let path = preview.path.clone();
        let (_guard, control) = WalkControl::new(BUDGET);
        let (target, staged, preview) = tokio::task::spawn_blocking(move || {
            let (root, target, _) = eligible_path(&root, &path)?;
            check_target(&target, &preview)?;
            check_ignored(&root, &target, &control)?;
            let (current, metadata) = read_source(&target)?;
            check_current(&current, &preview)?;
            let parent = target.parent().ok_or("edit target has no parent")?;
            let mut staged = tempfile::Builder::new()
                .prefix(".ocean-ast-")
                .tempfile_in(parent)
                .map_err(err)?;
            staged.write_all(preview.after.as_bytes()).map_err(err)?;
            staged
                .as_file()
                .set_permissions(metadata.permissions())
                .map_err(err)?;
            staged.as_file().sync_all().map_err(err)?;
            Ok::<_, String>((target, staged, preview))
        })
        .await
        .map_err(err)??;

        // The runtime races this await against cancellation. Keep publication
        // synchronous with result production so there is no detached writer.
        tokio::task::yield_now().await;
        let _commit = COMMIT.lock().await;
        let (_, current_path, _) = eligible_path(&self.root, &preview.path)?;
        check_target(&current_path, &preview)?;
        let (current, metadata) = read_source(&target)?;
        check_current(&current, &preview)?;
        staged
            .as_file()
            .set_permissions(metadata.permissions())
            .map_err(err)?;
        staged.persist(&target).map_err(err)?;
        progress.wrote(&target);
        Ok(ToolExecutionResult::plain(output(
            json!({"applied": true, "path": preview.path, "after_version": version(&preview.after)}),
        )))
    }
}

fn eligible_path(root: &Path, path: &Path) -> Result<(PathBuf, PathBuf, Lang), String> {
    let root = root.canonicalize().map_err(err)?;
    let mut target = root.clone();
    let parts = path.components();
    if parts.clone().count() > 32 {
        return Err("edit path has too many components".into());
    }
    for part in parts {
        let Component::Normal(name) = part else {
            return Err("expected a workspace-relative path without traversal".into());
        };
        let name = name.to_str().ok_or("expected a UTF-8 path")?;
        let lower = name.to_ascii_lowercase();
        if name.starts_with('.')
            || matches!(
                lower.as_str(),
                "target" | "node_modules" | "dist" | "build" | "__pycache__"
            )
            || lower.contains(".generated.")
            || lower.contains(".min.")
        {
            return Err("hidden or generated path is excluded".into());
        }
        target.push(name);
        if fs::symlink_metadata(&target)
            .map_err(err)?
            .file_type()
            .is_symlink()
        {
            return Err("symlink paths are excluded".into());
        }
    }
    let lang = path
        .extension()
        .and_then(|ext| ext.to_str())
        .and_then(Lang::from_extension)
        .ok_or("unsupported source file extension")?;
    Ok((root, target, lang))
}

fn check_ignored(root: &Path, target: &Path, control: &WalkControl) -> Result<(), String> {
    let leaf = target.to_owned();
    let entries = ignore::WalkBuilder::new(root)
        .follow_links(false)
        .require_git(false)
        .filter_entry(move |entry| leaf.starts_with(entry.path()))
        .build();
    for entry in entries {
        control.check()?;
        let entry = entry.map_err(err)?;
        if let Some(error) = entry.error() {
            return Err(format!("could not read ignore rules: {error}"));
        }
        if entry.path() == target {
            return Ok(());
        }
    }
    Err("ignored path is excluded".into())
}

fn read_source(target: &Path) -> Result<(String, fs::Metadata), String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file: File = options.open(target).map_err(err)?;
    let metadata = file.metadata().map_err(err)?;
    if !metadata.is_file() || metadata.len() > SOURCE_LIMIT as u64 {
        return Err("expected a regular source file of at most 64 KiB".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err("hard-linked files are excluded".into());
        }
    }
    let mut text = String::new();
    file.take((SOURCE_LIMIT + 1) as u64)
        .read_to_string(&mut text)
        .map_err(err)?;
    if text.len() > SOURCE_LIMIT || text.contains('\0') {
        return Err("expected UTF-8 source of at most 64 KiB".into());
    }
    if text.lines().take(10).any(|line| {
        let line = line.to_ascii_lowercase();
        line.contains("@generated") || line.contains("do not edit")
    }) {
        return Err("generated source is excluded".into());
    }
    Ok((text, metadata))
}

fn check_target(target: &Path, preview: &Preview) -> Result<(), String> {
    if target == preview.target {
        Ok(())
    } else {
        Err("structural edit target moved; preview again".into())
    }
}

fn check_current(current: &str, preview: &Preview) -> Result<(), String> {
    if current == preview.before {
        Ok(())
    } else {
        Err("stale structural preview; preview again".into())
    }
}

fn check_size(bytes: usize) -> Result<(), String> {
    if bytes > PREVIEW_LIMIT {
        Err("structural result exceeds 12 KiB; narrow the query".into())
    } else {
        Ok(())
    }
}

fn version(content: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(content.as_bytes()))
}

fn arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args[name]
        .as_str()
        .filter(|s| s.len() <= ARG_LIMIT)
        .ok_or_else(|| format!("expected string '{name}' of at most {ARG_LIMIT} bytes"))
}

fn preview_id(args: &Value) -> Result<Uuid, String> {
    Uuid::parse_str(arg(args, "preview_id")?).map_err(err)
}

fn output(value: Value) -> AgentToolResult {
    AgentToolResult {
        content: vec![ocean_protocol::Content::text(value.to_string())],
        details: value,
        ..Default::default()
    }
}

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round_listener::Written;

    fn edit_tools(root: &Path) -> [SharedTool; 3] {
        for_turn(root.to_owned(), true).try_into().ok().unwrap()
    }

    #[tokio::test]
    async fn syntax_languages_duplicates_and_no_matches() {
        let dir = tempfile::tempdir().unwrap();
        let [grep, edit, _] = edit_tools(dir.path());
        for (path, source, query) in [
            (
                "fixture.rs",
                "fn old() {}",
                "(function_item name: (identifier) @target)",
            ),
            (
                "fixture.ts",
                "function old() {}",
                "(function_declaration name: (identifier) @target)",
            ),
            (
                "fixture.py",
                "def old(): pass",
                "(function_definition name: (identifier) @target)",
            ),
        ] {
            fs::write(dir.path().join(path), source).unwrap();
            let query = format!("{query}\n{query}");
            let result = grep
                .execute("query", json!({"path": path, "query": query}))
                .await
                .unwrap();
            assert_eq!(result.details["match_count"], 1);
            assert_eq!(result.details["matches"][0]["text"], "old");
            let empty = edit
                .execute(
                    "noop",
                    json!({"path": path, "query": query, "replacement": "old"}),
                )
                .await
                .unwrap();
            assert_eq!(empty.details["replacement_count"], 0);
            assert!(empty.details.get("preview_id").is_none());
        }

        let no_matches = edit.execute("empty", json!({"path": "fixture.rs", "query": r#"((identifier) @target (#eq? @target "absent"))"#, "replacement": "next"}))
            .await.unwrap();
        assert_eq!(no_matches.details["replacement_count"], 0);
        assert!(no_matches.details.get("preview_id").is_none());

        let err = edit
            .execute(
                "bad",
                json!({"path": "fixture.rs", "query": "(identifier) @target", "replacement": "{"}),
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("replacement: source contains syntax errors"),
            "{err}"
        );
        let err = edit.execute("overlap", json!({"path": "fixture.rs", "query": "(function_item name: (identifier) @target) @target", "replacement": "next"}))
            .await.unwrap_err();
        assert!(err.contains("overlapping"), "{err}");
    }

    #[tokio::test]
    async fn generated_ignored_and_linked_paths_are_excluded() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".gitignore"), "/sub/ignored.rs\n").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/ignored.rs"), "fn old() {}").unwrap();
        fs::write(dir.path().join("gen.rs"), "// @generated\nfn old() {}").unwrap();
        let [grep, edit, _] = edit_tools(dir.path());
        for (path, reason) in [
            ("sub/ignored.rs", "ignored"),
            ("gen.rs", "generated"),
            ("../outside.rs", "workspace-relative"),
        ] {
            let args =
                json!({"path": path, "query": "(identifier) @target", "replacement": "next"});
            for tool in [&grep, &edit] {
                let err = tool.execute("blocked", args.clone()).await.unwrap_err();
                assert!(err.contains(reason), "{path}: {err}");
            }
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("gen.rs", dir.path().join("link.rs")).unwrap();
            let err = grep
                .execute(
                    "link",
                    json!({"path": "link.rs", "query": "(identifier) @target"}),
                )
                .await
                .unwrap_err();
            assert!(err.contains("symlink"), "{err}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn retargeting_cwd_cannot_redirect_an_approved_edit() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original");
        let other = dir.path().join("other");
        let cwd = dir.path().join("cwd");
        for workspace in [&original, &other] {
            fs::create_dir(workspace).unwrap();
            fs::write(workspace.join("example.rs"), "fn old() {}").unwrap();
        }
        symlink(&original, &cwd).unwrap();
        let tools = for_turn(cwd.clone(), true);
        let preview = tools[1]
            .execute(
                "preview",
                json!({
                    "path": "example.rs", "query": "(identifier) @target", "replacement": "new"
                }),
            )
            .await
            .unwrap();
        let args = json!({"preview_id": preview.details["preview_id"]});
        tools[2].explicit_permission_preview(&args).unwrap();
        fs::remove_file(&cwd).unwrap();
        symlink(&other, &cwd).unwrap();
        let error = tools[2].execute("apply", args).await.unwrap_err();
        assert!(error.contains("target moved"), "{error}");
        for workspace in [&original, &other] {
            assert_eq!(
                fs::read_to_string(workspace.join("example.rs")).unwrap(),
                "fn old() {}"
            );
        }
    }

    #[tokio::test]
    async fn atomically_publishes_every_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fixture.rs");
        let before = "fn old() {}\nfn f() { old(); }\n";
        fs::write(&file, before).unwrap();
        #[cfg(unix)]
        let mut old_handle = File::open(&file).unwrap();
        let [_, edit, apply] = edit_tools(dir.path());
        let preview = edit.execute("preview", json!({"path": "fixture.rs", "query": r#"((identifier) @target (#eq? @target "old"))"#, "replacement": "next"}))
            .await.unwrap().details;
        let args = json!({"preview_id": preview["preview_id"]});
        assert_eq!(preview["replacement_count"], 2);
        assert_eq!(preview["before_version"], version(before));
        let [_, _, next_turn_apply] = edit_tools(dir.path());
        assert!(next_turn_apply.explicit_permission_preview(&args).is_err());
        assert!(apply.execute("unoffered", args.clone()).await.is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
        assert_eq!(
            apply.explicit_permission_preview(&args).unwrap(),
            Some(preview.clone())
        );
        let written = Arc::new(Written::default());
        let progress = ToolProgress::heard_by(vec![written.clone()]);
        let result = apply.execute_reporting("approved", args.clone(), progress);
        let result = result.await.unwrap().into_result();
        assert_eq!(result.details["after_version"], preview["after_version"]);
        assert_eq!(*written.0.lock().unwrap(), [file.canonicalize().unwrap()]);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "fn next() {}\nfn f() { next(); }\n"
        );
        assert!(apply.explicit_permission_preview(&args).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            let mut old = String::new();
            old_handle.read_to_string(&mut old).unwrap();
            assert_eq!(old, before);
        }
    }

    #[test]
    fn check_target_current_and_size_enforce_preview_guards() {
        let preview = Preview {
            id: Uuid::new_v4(),
            path: PathBuf::from("src/lib.rs"),
            target: PathBuf::from("/workspace/src/lib.rs"),
            before: "fn old() {}\n".into(),
            after: "fn new() {}\n".into(),
            approval: None,
        };

        assert_eq!(
            check_target(Path::new("/workspace/src/lib.rs"), &preview),
            Ok(())
        );
        assert_eq!(
            check_target(Path::new("/workspace/src/other.rs"), &preview),
            Err("structural edit target moved; preview again".into())
        );

        assert_eq!(check_current("fn old() {}\n", &preview), Ok(()));
        assert_eq!(
            check_current("fn old() {}", &preview),
            Err("stale structural preview; preview again".into())
        );
        assert_eq!(
            check_current("", &preview),
            Err("stale structural preview; preview again".into())
        );

        assert_eq!(check_size(0), Ok(()));
        assert_eq!(check_size(PREVIEW_LIMIT - 1), Ok(()));
        assert_eq!(check_size(PREVIEW_LIMIT), Ok(()));
        assert_eq!(
            check_size(PREVIEW_LIMIT + 1),
            Err("structural result exceeds 12 KiB; narrow the query".into())
        );
        assert_eq!(
            check_size(usize::MAX),
            Err("structural result exceeds 12 KiB; narrow the query".into())
        );
    }
}
