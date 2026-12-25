//! End-to-end wiring test for W1 hashline edits through the real tool path:
//! `BuiltinProvider` under a hashline `SessionContext` → the `read` tool emits a
//! `[path#HASH]` tag and records a snapshot → the `hashline_edit` tool applies a
//! patch against that tag and rewrites the file. Also proves the profile gate:
//! with `hashline: false`, `read` is untagged and no `hashline_edit` is offered.

use std::path::PathBuf;
use std::sync::Arc;

use ocean_runtime::capability::{BuiltinProvider, CapabilityProvider, SessionContext};
use serde_json::json;

fn body(r: &ocean_runtime::types::AgentToolResult) -> String {
    r.content
        .first()
        .and_then(|c| c.as_text())
        .unwrap_or("")
        .to_string()
}

async fn tool_named(
    provider: &BuiltinProvider,
    ctx: &SessionContext,
    name: &str,
) -> Option<Arc<dyn ocean_runtime::types::AgentTool>> {
    provider
        .tools(ctx)
        .await
        .into_iter()
        .find(|t| t.name() == name)
}

#[tokio::test]
async fn hashline_read_then_edit_roundtrip() {
    let dir = std::env::temp_dir().join(format!("ocean-hl-wire-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("f.txt");
    std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
    let path = file.to_string_lossy().to_string();

    let provider = BuiltinProvider::new();
    let ctx = SessionContext {
        cwd: dir.clone(),
        session_id: Some("s-hl".into()),
        hashline: true,
        artifacts: false,
        code_intelligence: true,
        structural_edits: false,
        command_output_minimization: false,
        context_window: None,
        local_only: false,
        mutation_sink: None,
        resources: Default::default(),
        jobs: None,
    };

    // 1. read emits a [path#HASH] tag.
    let read = tool_named(&provider, &ctx, "read")
        .await
        .expect("read tool");
    let out = read
        .execute("1", json!({ "path": path }))
        .await
        .expect("read ok");
    let text = body(&out);
    let first = text.lines().next().unwrap_or("");
    assert!(
        first.starts_with(&format!("[{path}#")) && first.ends_with(']'),
        "read must emit a [path#HASH] tag, got: {first:?}"
    );
    // Extract the 4-hex hash between '#' and ']'.
    let hash = first
        .rsplit_once('#')
        .and_then(|(_, rest)| rest.strip_suffix(']'))
        .expect("hash in tag")
        .to_string();
    assert_eq!(hash.len(), 4, "file hash is 4 hex chars");

    // 2. hashline_edit applies a SWAP against that tag.
    let edit = tool_named(&provider, &ctx, "hashline_edit")
        .await
        .expect("hashline_edit tool present under hashline profile");
    let patch = format!("[{path}#{hash}]\nSWAP 2:\n+BETA\n");
    let res = edit
        .execute("2", json!({ "patch": patch }))
        .await
        .expect("hashline_edit applies against a fresh tag");
    assert!(body(&res).contains("applied"), "edit reports applied");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "alpha\nBETA\ngamma\n",
        "the file was rewritten via hashline"
    );

    // 3. a stale tag (wrong hash) is rejected, not silently misapplied.
    let stale = format!("[{path}#0000]\nSWAP 1:\n+X\n");
    let err = edit
        .execute("3", json!({ "patch": stale }))
        .await
        .expect_err("a stale tag must be rejected");
    assert!(err.contains("stale"), "stale rejection message, got: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The stale-tag rejection hint must reflect the session snapshot store: a tag
/// the store minted (file drifted since the read) is told "the file changed
/// since you read it", while a tag never minted is told it was never seen.
/// The pure `apply_patch` path cannot know this — it always reports
/// `hash_recognized: false` — so the tool must consult the store it holds.
#[tokio::test]
async fn stale_tag_rejection_hint_reflects_store_recognition() {
    let dir = std::env::temp_dir().join(format!("ocean-hl-hint-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("f.txt");
    std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
    let path = file.to_string_lossy().to_string();

    let provider = BuiltinProvider::new();
    let ctx = SessionContext {
        cwd: dir.clone(),
        session_id: Some("s-hint".into()),
        hashline: true,
        artifacts: false,
        code_intelligence: true,
        structural_edits: false,
        command_output_minimization: false,
        context_window: None,
        local_only: false,
        mutation_sink: None,
        resources: Default::default(),
        jobs: None,
    };

    // Read mints a real tag and records the snapshot the store recognizes.
    let read = tool_named(&provider, &ctx, "read")
        .await
        .expect("read tool");
    let out = read
        .execute("1", json!({ "path": path }))
        .await
        .expect("read ok");
    let first = body(&out).lines().next().unwrap_or("").to_string();
    let hash = first
        .rsplit_once('#')
        .and_then(|(_, rest)| rest.strip_suffix(']'))
        .expect("hash in tag")
        .to_string();

    let edit = tool_named(&provider, &ctx, "hashline_edit")
        .await
        .expect("hashline_edit tool");

    // Drift: an external write changes the very line the patch targets, so
    // every zero-fuzz recovery strategy must decline (the edit range was
    // touched) and the rejection falls through to the hard mismatch.
    std::fs::write(&file, "alpha\nXX\ngamma\n").unwrap();
    let drifted = format!("[{path}#{hash}]\nSWAP 2:\n+BETA\n");
    let err = edit
        .execute("2", json!({ "patch": drifted }))
        .await
        .expect_err("a stale tag must be rejected");
    assert!(
        err.contains("stale hashline tag"),
        "stale rejection message, got: {err}"
    );
    assert!(
        err.contains("the file changed since you read it"),
        "a store-recognized tag must report drift, got: {err}"
    );
    assert!(
        !err.contains("never seen"),
        "drift must not be reported as a fabricated tag, got: {err}"
    );

    // A tag no read in this session ever minted: fabricated / carried over.
    let fake = if hash == "0000" { "FFFF" } else { "0000" };
    let invented = format!("[{path}#{fake}]\nSWAP 1:\n+X\n");
    let err = edit
        .execute("3", json!({ "patch": invented }))
        .await
        .expect_err("an unrecognized tag must be rejected");
    assert!(
        err.contains("that tag was never seen"),
        "an unrecognized tag must say it was never seen, got: {err}"
    );
    assert!(
        !err.contains("the file changed since you read it"),
        "an unknown tag must not claim drift, got: {err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// No-op loop guard wiring: a `hashline_edit` whose patch applies cleanly but
/// changes NOTHING (the file already matches the target content) is tolerated
/// once, then the identical repeat trips the session guard to a hard error —
/// the model gets told to stop re-issuing the changeless edit. A genuinely
/// changing edit to the same path clears the counter.
#[tokio::test]
async fn repeated_noop_hashline_edit_trips_the_loop_guard() {
    let dir = std::env::temp_dir().join(format!("ocean-hl-noop-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("f.txt");
    std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
    let path = file.to_string_lossy().to_string();

    let provider = BuiltinProvider::new();
    let ctx = SessionContext {
        cwd: dir.clone(),
        session_id: Some("s-noop".into()),
        hashline: true,
        artifacts: false,
        code_intelligence: true,
        structural_edits: false,
        command_output_minimization: false,
        context_window: None,
        local_only: false,
        mutation_sink: None,
        resources: Default::default(),
        jobs: None,
    };

    // Read to record a snapshot + get the live tag.
    let read = tool_named(&provider, &ctx, "read")
        .await
        .expect("read tool");
    let out = read
        .execute("1", json!({ "path": path }))
        .await
        .expect("read ok");
    let first = body(&out).lines().next().unwrap_or("").to_string();
    let hash = first
        .rsplit_once('#')
        .and_then(|(_, rest)| rest.strip_suffix(']'))
        .expect("hash in tag")
        .to_string();

    let edit = tool_named(&provider, &ctx, "hashline_edit")
        .await
        .expect("hashline_edit tool");

    // A patch that swaps line 2 to its EXISTING content — applies cleanly,
    // changes nothing.
    let noop_patch = format!("[{path}#{hash}]\nSWAP 2:\n+beta\n");

    // First no-op: tolerated, reported honestly as a no-op.
    let res = edit
        .execute("2", json!({ "patch": noop_patch }))
        .await
        .expect("first no-op edit is tolerated");
    assert!(
        body(&res).contains("no-op"),
        "a changeless edit must be reported as a no-op, got: {}",
        body(&res)
    );

    // Second identical no-op: the guard trips (default tolerance is 2).
    let err = edit
        .execute("3", json!({ "patch": noop_patch }))
        .await
        .expect_err("the repeated identical no-op must trip the loop guard");
    assert!(
        err.contains("no change") && err.contains("Stop re-issuing"),
        "guard error must tell the model to stop looping, got: {err}"
    );

    // A REAL edit to the same path succeeds and clears the counter.
    let changing_patch = format!("[{path}#{hash}]\nSWAP 2:\n+BETA\n");
    let res = edit
        .execute("4", json!({ "patch": changing_patch }))
        .await
        .expect("a changing edit succeeds after the guard tripped");
    assert!(body(&res).contains("applied"));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "alpha\nBETA\ngamma\n"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn non_hashline_profile_is_untagged_and_has_no_edit_tool() {
    let dir = std::env::temp_dir().join(format!("ocean-hl-off-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("f.txt");
    std::fs::write(&file, "one\ntwo\n").unwrap();
    let path = file.to_string_lossy().to_string();

    let provider = BuiltinProvider::new();
    let ctx = SessionContext {
        cwd: dir.clone(),
        session_id: Some("s-plain".into()),
        hashline: false,
        artifacts: false,
        code_intelligence: true,
        structural_edits: false,
        command_output_minimization: false,
        context_window: None,
        local_only: false,
        mutation_sink: None,
        resources: Default::default(),
        jobs: None,
    };

    let read = tool_named(&provider, &ctx, "read")
        .await
        .expect("read tool");
    let out = read
        .execute("1", json!({ "path": path }))
        .await
        .expect("read ok");
    assert!(
        !body(&out).contains(&format!("[{path}#")),
        "plain profile read must NOT emit a hash tag"
    );
    assert!(
        tool_named(&provider, &ctx, "hashline_edit").await.is_none(),
        "hashline_edit must not be offered off-profile"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Every validation failure must happen before any section is written or its
/// snapshot refreshed, including a late no-op guard failure.
#[tokio::test]
async fn hashline_preflight_failure_leaves_all_files_and_snapshots_unchanged() {
    use ocean_hashline::{compute_file_hash, NoopLoopGuard, SnapshotStore};
    use ocean_runtime::tools::hashline_edit::HashlineEditTool;
    use ocean_runtime::types::AgentTool;
    use std::sync::Mutex;

    for (case, expected) in [
        ("stale", "stale hashline tag for second.txt"),
        ("range", "apply second.txt:"),
        ("read", "read missing.txt:"),
        ("noop", "Stop re-issuing"),
    ] {
        let dir =
            std::env::temp_dir().join(format!("ocean-hl-preflight-{case}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let original = "alpha\nbeta\n";
        std::fs::write(dir.join("first.txt"), original).unwrap();
        std::fs::write(dir.join("second.txt"), original).unwrap();
        let snapshots = Arc::new(Mutex::new(SnapshotStore::default()));
        for path in ["first.txt", "second.txt"] {
            snapshots.lock().unwrap().record(path, original, [(1, 2)]);
        }
        let edit = HashlineEditTool::new(
            Some(dir.clone()),
            snapshots.clone(),
            Arc::new(Mutex::new(NoopLoopGuard::new(1))),
        );
        let hash = compute_file_hash(original);
        let bad_section = match case {
            "stale" => {
                let wrong_hash = compute_file_hash("unrelated\n");
                assert_ne!(hash, wrong_hash);
                format!("[second.txt#{wrong_hash}]\nSWAP 1:\n+changed\n")
            }
            "range" => format!("[second.txt#{hash}]\nDEL 99\n"),
            "read" => format!("[missing.txt#{hash}]\nDEL 1\n"),
            "noop" => format!("[second.txt#{hash}]\nSWAP 1:\n+alpha\n"),
            _ => unreachable!(),
        };
        let first_section = format!("[first.txt#{hash}]\nSWAP 1:\n+FIRST\n");
        let err = edit
            .execute(
                "fail",
                json!({"patch": format!("{first_section}{bad_section}")}),
            )
            .await
            .expect_err("a late invalid section rejects the whole patch");
        assert!(err.contains(expected), "{case}: {err}");
        for path in ["first.txt", "second.txt"] {
            assert_eq!(std::fs::read_to_string(dir.join(path)).unwrap(), original);
            assert_eq!(snapshots.lock().unwrap().head(path).unwrap().text, original);
        }
        // The original tag remains valid: retrying needs no recovery.
        let res = edit
            .execute("retry", json!({"patch": first_section}))
            .await
            .unwrap();
        assert!(!body(&res).contains("recovered"));
        assert_eq!(
            std::fs::read_to_string(dir.join("first.txt")).unwrap(),
            "FIRST\nbeta\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[tokio::test]
async fn hashline_preflight_commits_multiple_files_and_sequential_sections() {
    use ocean_hashline::{compute_file_hash, NoopLoopGuard, SnapshotStore};
    use ocean_runtime::tools::hashline_edit::HashlineEditTool;
    use ocean_runtime::types::AgentTool;
    use std::sync::Mutex;

    let dir = std::env::temp_dir().join(format!("ocean-hl-multi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let original = "alpha\nbeta\n";
    for path in ["first.txt", "second.txt"] {
        std::fs::write(dir.join(path), original).unwrap();
    }
    let snapshots = Arc::new(Mutex::new(SnapshotStore::default()));
    let edit = HashlineEditTool::new(
        Some(dir.clone()),
        snapshots.clone(),
        Arc::new(Mutex::new(NoopLoopGuard::default())),
    );
    let hash = compute_file_hash(original);
    let next_hash = compute_file_hash("FIRST\nbeta\n");
    // The second section must see the first section's staged contents, even
    // through a different spelling of the same path.
    let patch = format!(
        "[first.txt#{hash}]\nSWAP 1:\n+FIRST\n\
         [./first.txt#{next_hash}]\nSWAP 2:\n+BETA\n\
         [second.txt#{hash}]\nSWAP 1:\n+SECOND\n"
    );
    let res = edit.execute("edit", json!({"patch": patch})).await.unwrap();
    assert!(body(&res).contains("first.txt"));
    assert!(body(&res).contains("second.txt"));
    for (path, expected) in [
        ("./first.txt", "FIRST\nBETA\n"),
        ("second.txt", "SECOND\nbeta\n"),
    ] {
        assert_eq!(std::fs::read_to_string(dir.join(path)).unwrap(), expected);
        assert_eq!(snapshots.lock().unwrap().head(path).unwrap().text, expected);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every section may reuse a previously read tag, including an intermediate
/// version produced earlier in this patch. Recovery sees private staged history.
#[tokio::test]
async fn hashline_preflight_recovers_original_and_intermediate_tags() {
    use ocean_hashline::{compute_file_hash, NoopLoopGuard, SnapshotStore};
    use ocean_runtime::tools::hashline_edit::HashlineEditTool;
    use ocean_runtime::types::AgentTool;
    use std::sync::Mutex;

    for mode in ["original", "intermediate", "undo"] {
        let dir =
            std::env::temp_dir().join(format!("ocean-hl-history-{mode}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let original = "alpha\nbeta\ngamma\n";
        std::fs::write(dir.as_path().join("same.txt"), original).unwrap();
        let snapshots = Arc::new(Mutex::new(SnapshotStore::default()));
        snapshots
            .lock()
            .unwrap()
            .record("same.txt", original, [(1, 3)]);
        let edit = HashlineEditTool::new(
            Some(dir.as_path().to_path_buf()),
            snapshots.clone(),
            Arc::new(Mutex::new(NoopLoopGuard::default())),
        );
        let original_hash = compute_file_hash(original);
        let first_hash = compute_file_hash("FIRST\nbeta\ngamma\n");
        let second_tag = if mode == "intermediate" {
            &first_hash
        } else {
            &original_hash
        };
        let patch = format!(
            "[same.txt#{original_hash}]\nSWAP 1:\n+FIRST\n\
             [same.txt#{second_tag}]\nSWAP 2:\n+BETA\n\
             [same.txt#{first_hash}]\nSWAP 3:\n+GAMMA\n"
        );
        let patch = if mode == "undo" {
            format!(
                "[same.txt#{original_hash}]\nSWAP 1:\n+FIRST\n\
                 [same.txt#{first_hash}]\nSWAP 1:\n+alpha\n\
                 [same.txt#{first_hash}]\nSWAP 3:\n+GAMMA\n"
            )
        } else {
            patch
        };
        let result = edit.execute("edit", json!({"patch": patch})).await.unwrap();
        assert!(body(&result).contains("(recovered:"));
        let expected = if mode == "undo" {
            "alpha\nbeta\nGAMMA\n"
        } else {
            "FIRST\nBETA\nGAMMA\n"
        };
        assert_eq!(
            std::fs::read_to_string(dir.as_path().join("same.txt")).unwrap(),
            expected
        );
        assert_eq!(
            snapshots.lock().unwrap().head("same.txt").unwrap().text,
            expected
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Preflight must retain original and staged tags beyond session-store limits.
#[tokio::test]
async fn hashline_preflight_retains_tags_beyond_version_limit() {
    use ocean_hashline::{compute_file_hash, NoopLoopGuard, SnapshotStore};
    use ocean_runtime::tools::hashline_edit::HashlineEditTool;
    use ocean_runtime::types::AgentTool;
    use std::sync::Mutex;

    for mode in ["original", "intermediate"] {
        let dir =
            std::env::temp_dir().join(format!("ocean-hl-retained-{mode}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let original: String = (1..=80).map(|n| format!("line {n}\n")).collect();
        let path = dir.join("same.txt");
        std::fs::write(&path, &original).unwrap();
        let snapshots = Arc::new(Mutex::new(SnapshotStore::default()));
        snapshots
            .lock()
            .unwrap()
            .record("same.txt", &original, [(1, 80)]);
        let edit = HashlineEditTool::new(
            Some(dir.clone()),
            snapshots.clone(),
            Arc::new(Mutex::new(NoopLoopGuard::default())),
        );
        let original_hash = compute_file_hash(&original);
        let mut expected = original.clone();
        let mut tag = original_hash.clone();
        let mut patch = String::new();
        let mut hashes = std::collections::HashSet::from([original_hash.clone()]);
        // Seven changing sections exceed the default four-version history.
        // Edits are spaced apart so zero-fuzz recovery has unchanged context.
        for line in [1, 11, 21, 31, 41, 51, 61] {
            patch.push_str(&format!(
                "[same.txt#{tag}]\nSWAP {line}:\n+changed {line}\n"
            ));
            expected = expected.replace(&format!("line {line}\n"), &format!("changed {line}\n"));
            let hash = compute_file_hash(&expected);
            assert!(hashes.insert(hash.clone()), "fixture tags must not collide");
            if mode == "intermediate" && line == 1 {
                tag = hash;
            }
        }
        let result = edit.execute("edit", json!({"patch": patch})).await.unwrap();
        assert!(body(&result).contains("(recovered:"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        let store = snapshots.lock().unwrap();
        assert_eq!(store.head("same.txt").unwrap().text, expected);
        // Successful writes still obey the shared session store's normal limits.
        assert!(!store.recognizes("same.txt", &original_hash));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Private recovery history must be discarded if a later section is invalid,
/// even after recovery succeeded and another file was staged.
#[tokio::test]
async fn hashline_recovered_preflight_failure_preserves_snapshot_history() {
    use ocean_hashline::{compute_file_hash, NoopLoopGuard, SnapshotStore};
    use ocean_runtime::tools::hashline_edit::HashlineEditTool;
    use ocean_runtime::types::AgentTool;
    use std::sync::Mutex;

    for (case, expected_error) in [
        ("stale", "stale hashline tag"),
        ("range", "apply other.txt:"),
        ("read", "read missing.txt:"),
        ("noop", "Stop re-issuing"),
    ] {
        let dir =
            std::env::temp_dir().join(format!("ocean-hl-discard-{case}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let original = "alpha\nbeta\n";
        let snapshots = Arc::new(Mutex::new(SnapshotStore::new(2, 2)));
        for path in ["same.txt", "other.txt"] {
            std::fs::write(dir.as_path().join(path), original).unwrap();
            snapshots.lock().unwrap().record(path, original, [(1, 2)]);
        }
        let edit = HashlineEditTool::new(
            Some(dir.as_path().to_path_buf()),
            snapshots.clone(),
            Arc::new(Mutex::new(NoopLoopGuard::new(1))),
        );
        let hash = compute_file_hash(original);
        let first_hash = compute_file_hash("FIRST\nbeta\n");
        let final_hash = compute_file_hash("FIRST\nBETA\n");
        let other_hash = compute_file_hash("OTHER\nbeta\n");
        let wrong_hash = compute_file_hash("unrelated\n");
        assert_ne!(wrong_hash, other_hash);
        let bad = match case {
            "stale" => format!("[other.txt#{wrong_hash}]\nSWAP 2:\n+bad\n"),
            "range" => format!("[other.txt#{other_hash}]\nDEL 99\n"),
            "read" => format!("[missing.txt#{hash}]\nDEL 1\n"),
            "noop" => format!("[other.txt#{other_hash}]\nSWAP 1:\n+OTHER\n"),
            _ => unreachable!(),
        };
        let first = format!(
            "[same.txt#{hash}]\nSWAP 1:\n+FIRST\n\
             [same.txt#{hash}]\nSWAP 2:\n+BETA\n\
             [other.txt#{hash}]\nSWAP 1:\n+OTHER\n"
        );
        let error = edit
            .execute("fail", json!({"patch": format!("{first}{bad}")}))
            .await
            .expect_err("late invalid section must reject the patch");
        assert!(error.contains(expected_error), "{case}: {error}");
        {
            let store = snapshots.lock().unwrap();
            for path in ["same.txt", "other.txt"] {
                assert_eq!(
                    std::fs::read_to_string(dir.as_path().join(path)).unwrap(),
                    original
                );
                assert_eq!(store.head(path).unwrap().text, original);
                assert!(store.by_hash(path, &hash).is_some());
            }
            assert!(store.by_hash("same.txt", &first_hash).is_none());
            assert!(store.by_hash("same.txt", &final_hash).is_none());
            assert!(store.by_hash("other.txt", &other_hash).is_none());
        }
        // The same original tags still work after failed speculative recovery.
        edit.execute("retry", json!({"patch": first}))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.as_path().join("same.txt")).unwrap(),
            "FIRST\nBETA\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.as_path().join("other.txt")).unwrap(),
            "OTHER\nbeta\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A tag minted only by an earlier staged section is known, even when a later
/// section changes its target so recovery must refuse the final operation.
#[tokio::test]
async fn staged_unrecoverable_tag_reports_drift_without_publishing_snapshots() {
    use ocean_hashline::{compute_file_hash, NoopLoopGuard, SnapshotStore};
    use ocean_runtime::tools::hashline_edit::HashlineEditTool;
    use ocean_runtime::types::AgentTool;
    use std::sync::Mutex;

    let dir = std::env::temp_dir().join(format!("ocean-hl-staged-hint-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let original = "alpha\nbeta\ngamma\n";
    let file = dir.join("same.txt");
    std::fs::write(&file, original).unwrap();
    let snapshots = Arc::new(Mutex::new(SnapshotStore::default()));
    snapshots
        .lock()
        .unwrap()
        .record("same.txt", original, [(1, 3)]);
    let edit = HashlineEditTool::new(
        Some(dir.clone()),
        snapshots.clone(),
        Arc::new(Mutex::new(NoopLoopGuard::default())),
    );
    let original_hash = compute_file_hash(original);
    let staged_hash = compute_file_hash("FIRST\nbeta\ngamma\n");
    let changed_hash = compute_file_hash("FIRST\nBETA\ngamma\n");
    assert_ne!(staged_hash, changed_hash);
    assert_ne!(original_hash, staged_hash);
    let patch = format!(
        "[same.txt#{original_hash}]\nSWAP 1:\n+FIRST\n\
         [same.txt#{staged_hash}]\nSWAP 2:\n+BETA\n\
         [same.txt#{staged_hash}]\nSWAP 2:\n+DIFFERENT\n"
    );
    let error = edit
        .execute("reject", json!({"patch": patch}))
        .await
        .expect_err("the stale target was changed by a staged section");
    assert!(
        error.contains("the file changed since you read it"),
        "{error}"
    );
    assert!(!error.contains("never seen"), "{error}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    {
        let store = snapshots.lock().unwrap();
        assert_eq!(store.head("same.txt").unwrap().text, original);
        assert!(store.recognizes("same.txt", &original_hash));
        assert!(!store.recognizes("same.txt", &staged_hash));
        assert!(!store.recognizes("same.txt", &changed_hash));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A mutation sink sees exactly the files a `hashline_edit` committed — also
/// when a later write of the same patch fails. `execute` can then only return
/// a plain error string, which the agent loop turns into an outcome with no
/// side effects, so the tool itself must report the writes that did land or
/// their deferred diagnostics and generation fences would go stale. The failing
/// file itself is never reported.
///
/// The failure must be injected at the commit boundary, after preflight.
/// Preflight canonicalizes and reads every section before any write, so a
/// directory or a missing file in place of `second.txt` is refused there
/// (`read second.txt: ...`) and never reaches the commit loop. A read-only
/// regular file keeps every preflight read intact and refuses only its write.
#[tokio::test]
async fn hashline_commit_failure_still_reports_the_files_it_wrote() {
    use async_trait::async_trait;
    use ocean_hashline::{compute_file_hash, NoopLoopGuard, SnapshotStore};
    use ocean_runtime::tools::hashline_edit::HashlineEditTool;
    use ocean_runtime::types::{AgentTool, MutationSink, ToolSideEffect};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recording {
        seen: Mutex<Vec<PathBuf>>,
    }

    #[async_trait]
    impl MutationSink for Recording {
        fn record(&self, mutation: &ToolSideEffect) {
            let ToolSideEffect::FileMutation { path, .. } = mutation else {
                panic!("only file mutations are recorded");
            };
            self.seen.lock().unwrap().push(path.clone());
        }
        async fn drain(&self) -> Option<String> {
            None
        }
    }

    let dir = std::env::temp_dir().join(format!("ocean-hl-commit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let original = "alpha\nbeta\n";
    for path in ["first.txt", "second.txt", "third.txt"] {
        std::fs::write(dir.join(path), original).unwrap();
    }
    let sink = Arc::new(Recording::default());
    let edit = HashlineEditTool::new(
        Some(dir.clone()),
        Arc::new(Mutex::new(SnapshotStore::default())),
        Arc::new(Mutex::new(NoopLoopGuard::default())),
    )
    .with_mutation_sink(sink.clone());
    let hash = compute_file_hash(original);
    let patch = format!(
        "[first.txt#{hash}]\nSWAP 1:\n+FIRST\n\
         [second.txt#{hash}]\nSWAP 1:\n+SECOND\n\
         [third.txt#{hash}]\nSWAP 1:\n+THIRD\n"
    );
    // Force the second commit to fail: `second.txt` stays a readable regular
    // file, but read-only, so preflight passes and only its write is refused.
    let second = dir.join("second.txt");
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(&second).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&second, permissions.clone()).unwrap();
    if running_as_root() {
        // Root writes through mode bits, so this failure cannot be induced
        // here; the scenario needs an ordinary user.
        permissions.set_mode(0o644);
        std::fs::set_permissions(&second, permissions).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        return;
    }

    let error = edit
        .execute("fail", json!({"patch": patch}))
        .await
        .expect_err("a failed commit is an error");
    assert!(
        error.contains("write second.txt:") && error.contains("already written: [\"first.txt\"]"),
        "the error still reports the committed path: {error}"
    );
    assert!(
        !error.contains("read second.txt"),
        "the failure happened at the commit boundary, not in preflight: {error}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("first.txt")).unwrap(),
        "FIRST\nbeta\n",
        "the first file was written before the failure"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("third.txt")).unwrap(),
        original,
        "nothing after the failing file was written"
    );
    assert_eq!(
        sink.seen.lock().unwrap().as_slice(),
        [dir.canonicalize().unwrap().join("first.txt")],
        "the file committed before the failure reaches the mutation sink; the \
         failing file and the never-attempted one do not"
    );
    permissions.set_mode(0o644);
    std::fs::set_permissions(&second, permissions).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
fn running_as_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn running_as_root() -> bool {
    false
}
