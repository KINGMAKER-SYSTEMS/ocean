//! End-to-end cwd binding test for the built-in `write` and `edit` tools
//! through the real provider path: one `BuiltinProvider`, two `SessionContext`s
//! with different temporary cwd values, same relative filename. Proves the
//! per-turn rebind in `BuiltinProvider::tools` (`WriteTool::for_cwd` /
//! `EditTool::for_cwd`) actually routes each session's relative mutation into
//! that session's workspace — not the daemon process cwd — and that absolute
//! targets pass through un-prefixed.
//!
//! `tools_smoke.rs` exercises both tools with absolute paths and the unbound
//! constructors, so simply *removing* either `for_cwd` rebind (or dropping
//! `cwd` in `resolve_against_cwd`) would silently escape those tests: with a
//! relative path the unbound tool falls back to the process cwd, i.e. the
//! daemon's working directory. This test pins that behavior.

use std::sync::Arc;

use ocean_runtime::capability::{BuiltinProvider, CapabilityProvider, SessionContext};
use ocean_runtime::types::AgentTool;
use serde_json::json;

/// Distinct workspace roots, one per session. Both end with the same leaf
/// directory name: two separate workspaces with distinct absolute paths but a
/// shared basename prove binding follows the *path*, not a leaf-name guess or
/// `starts_with` accident.
fn scratch_dir(tag: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let c = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tid = format!("{:?}", std::thread::current().id());
    let tid_filtered: String = tid.chars().filter(|c| c.is_alphanumeric()).collect();
    let parent = std::env::temp_dir().join(format!("ocean-runtime-cwd-{n:x}-{c}-{tid_filtered}"));
    // Both sessions share the same workspace leaf name so the two roots differ
    // only by their parent directory.
    let dir = parent.join(tag).join("workspace");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn session_ctx(cwd: std::path::PathBuf, id: &str) -> SessionContext {
    SessionContext {
        cwd,
        session_id: Some(id.into()),
        hashline: false,
        code_intelligence: true,
        artifacts: false,
        structural_edits: false,
        command_output_minimization: false,
        context_window: None,
        local_only: false,
        mutation_sink: None,
        resources: Default::default(),
        jobs: None,
    }
}

async fn tool_named(
    provider: &BuiltinProvider,
    ctx: &SessionContext,
    name: &str,
) -> Arc<dyn AgentTool> {
    provider
        .tools(ctx)
        .await
        .into_iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("{name} tool must be offered"))
}

fn assert_contents(root_a: &std::path::Path, root_b: &std::path::Path) {
    assert_eq!(
        std::fs::read_to_string(root_a.join("notes.md")).unwrap(),
        "session A"
    );
    assert_eq!(
        std::fs::read_to_string(root_b.join("notes.md")).unwrap(),
        "session B"
    );
}

/// One `BuiltinProvider` serves two bound contexts with different cwds. `write`
/// and `edit` with the same relative filename must mutate each session's own
/// workspace, independent of the process cwd, and an absolute target must not
/// be prefixed.
///
/// The process cwd is captured before the tool calls and re-checked after —
/// binding must be resolved per-turn from `SessionContext.cwd`, never by
/// changing the process working directory.
#[tokio::test]
async fn builtin_write_and_edit_are_session_cwd_bound() {
    let dir_a = scratch_dir("a");
    let dir_b = scratch_dir("b");
    // The workspace roots must be different directories.
    assert_ne!(dir_a, dir_b);

    // An absolute target outside both workspaces: must not be cwd-prefixed.
    let abs_dir = scratch_dir("abs").join("target");
    std::fs::create_dir_all(&abs_dir).unwrap();
    let abs_file = abs_dir.join("absolute.txt");
    let abs_s = abs_file.to_string_lossy().to_string();

    let process_cwd = std::env::current_dir().unwrap();

    // If the rebind regresses, the unbound tools fall back to the process cwd
    // and drop `notes.md` / `absolute.txt` there. A panicking assert must not
    // leave that debris behind, so the leak cleanup runs on scope exit too.
    struct CleanCwdLeak<'a> {
        cwd: &'a std::path::Path,
        armed: bool,
    }
    impl Drop for CleanCwdLeak<'_> {
        fn drop(&mut self) {
            if self.armed {
                let _ = std::fs::remove_file(self.cwd.join("notes.md"));
                let _ = std::fs::remove_file(self.cwd.join("absolute.txt"));
            }
        }
    }
    let mut leak_guard = CleanCwdLeak {
        cwd: &process_cwd,
        armed: true,
    };

    // One provider, two bound contexts: same provider instance, same relative
    // filename, different cwds — the exact shape the daemon serves live turns
    // from.
    let provider = BuiltinProvider::new();
    let ctx_a = session_ctx(dir_a.clone(), "session-cwd-a");
    let ctx_b = session_ctx(dir_b.clone(), "session-cwd-b");

    // 1. write: same relative filename, session-scoped content.
    for (ctx, marker) in [(&ctx_a, "session A"), (&ctx_b, "session B")] {
        let write = tool_named(&provider, ctx, "write").await;
        write
            .execute(
                "write-1",
                json!({ "path": "notes.md", "content": format!("{marker}\n") }),
            )
            .await
            .expect("write must succeed");
    }

    // 2. edit: same relative filename, each session edits its own copy.
    for (ctx, marker) in [(&ctx_a, "session A"), (&ctx_b, "session B")] {
        let edit = tool_named(&provider, ctx, "edit").await;
        edit.execute(
            "edit-1",
            json!({
                "path": "notes.md",
                "old_string": marker,
                "new_string": format!("{marker} edited"),
            }),
        )
        .await
        .expect("edit must succeed");
    }
    assert_eq!(
        std::fs::read_to_string(dir_a.join("notes.md")).unwrap(),
        "session A edited\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir_b.join("notes.md")).unwrap(),
        "session B edited\n"
    );

    // 3. absolute targets must pass through un-prefixed.
    let write = tool_named(&provider, &ctx_a, "write").await;
    write
        .execute(
            "write-abs",
            json!({ "path": abs_s, "content": "absolute\n" }),
        )
        .await
        .expect("absolute write must succeed");
    let edit = tool_named(&provider, &ctx_a, "edit").await;
    edit.execute(
        "edit-abs",
        json!({
            "path": abs_s,
            "old_string": "absolute",
            "new_string": "absolute edited",
        }),
    )
    .await
    .expect("absolute edit must succeed");
    assert_eq!(
        std::fs::read_to_string(&abs_file).unwrap(),
        "absolute edited\n"
    );
    // Nothing leaked into either workspace root.
    assert!(!dir_a.join("absolute.txt").exists());
    assert!(!dir_b.join("absolute.txt").exists());

    // 4. A later write with different relative content must still be isolated
    //    per session (final exact independent on-disk contents).
    for (ctx, marker) in [(&ctx_a, "session A"), (&ctx_b, "session B")] {
        let write = tool_named(&provider, ctx, "write").await;
        write
            .execute("write-2", json!({ "path": "notes.md", "content": marker }))
            .await
            .expect("write must succeed");
    }
    assert_contents(&dir_a, &dir_b);
    // ...and the edit tool still edits the same per-session file.
    for (ctx, marker) in [(&ctx_a, "session A"), (&ctx_b, "session B")] {
        let edit = tool_named(&provider, ctx, "edit").await;
        edit.execute(
            "edit-2",
            json!({
                "path": "notes.md",
                "old_string": marker,
                "new_string": format!("{marker} again"),
            }),
        )
        .await
        .expect("edit must succeed");
    }
    assert_eq!(
        std::fs::read_to_string(dir_a.join("notes.md")).unwrap(),
        "session A again"
    );
    assert_eq!(
        std::fs::read_to_string(dir_b.join("notes.md")).unwrap(),
        "session B again"
    );

    // 5. Process cwd unchanged — binding never relies on set_current_dir.
    assert_eq!(std::env::current_dir().unwrap(), process_cwd);
    // And no stray file leaked into the process cwd.
    assert!(!process_cwd.join("notes.md").exists());
    assert!(!process_cwd.join("absolute.txt").exists());
    leak_guard.armed = false;

    std::fs::remove_dir_all(dir_a.parent().unwrap().parent().unwrap()).ok();
    std::fs::remove_dir_all(dir_b.parent().unwrap().parent().unwrap()).ok();
    std::fs::remove_dir_all(abs_dir.parent().unwrap().parent().unwrap()).ok();
}
