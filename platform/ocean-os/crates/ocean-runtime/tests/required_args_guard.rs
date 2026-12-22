//! A tool's `required` list must match what the tool really needs.
//!
//! The runtime refuses a call that lacks a key its schema calls required, so a
//! schema that asks for too much blocks calls that would have worked. This runs
//! every built-in tool with a good call, then again without each required key.

use std::path::Path;
use std::time::Duration;

use ocean_runtime::capability::{CapabilityRegistry, SessionContext, SharedTool};
use serde_json::{json, Value};

/// Tools whose good call cannot succeed in a test, with the reason. They are
/// still run without each required key, and must name the missing key.
const NO_GOOD_CALL: &[(&str, &str)] = &[
    ("web_fetch", "needs the network"),
    ("web_extract", "needs the network"),
    ("hashline_edit", "needs a tag from an earlier read"),
    ("ast_edit_apply", "needs a preview the operator approved"),
    ("component_wait", "waits for a person to click"),
];

/// The smallest valid call for each tool that requires anything.
fn minimal_args(tool: &str) -> Option<Value> {
    Some(match tool {
        "read" => json!({"path": "a.rs"}),
        "write" => json!({"path": "new.txt", "content": "x"}),
        "edit" => json!({"path": "edit.txt", "old_string": "old", "new_string": "new"}),
        "bash" => json!({"command": "true"}),
        "ls" => json!({"path": "."}),
        "grep" | "glob" => json!({"pattern": "a.rs"}),
        "todo" => json!({"action": "list"}),
        "component_render" => json!({"id": "g", "kind": "text"}),
        "component_unmount" => json!({"id": "g"}),
        "component_wait" => json!({"id": "g", "timeout_ms": 1}),
        "surface_patch" => {
            json!({"canvas_id": "canvas:main", "patches": [{"op": "delete_component", "component_id": "g"}]})
        }
        "slack_canvas" => json!({"op": "create", "title": "t", "markdown": "m"}),
        "ast_grep" => json!({"path": "a.rs", "query": "(identifier) @target"}),
        "ast_edit" => {
            json!({"path": "a.rs", "query": "(identifier) @target", "replacement": "b"})
        }
        "web_fetch" | "web_extract" => json!({"url": "https://example.com"}),
        "hashline_edit" => json!({"patch": "[a.rs#0000]\nDEL 1"}),
        "ast_edit_apply" => json!({"preview_id": "none"}),
        _ => return None,
    })
}

async fn run(tool: &SharedTool, args: Value) -> Result<(), String> {
    match tokio::time::timeout(Duration::from_secs(10), tool.execute("c", args)).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(error),
        Err(_) => panic!("{}: hung for 10 seconds", tool.name()),
    }
}

fn write_fixtures(dir: &Path) {
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(dir.join("edit.txt"), "old\n").unwrap();
}

#[tokio::test]
async fn every_required_key_is_really_required() {
    let dir = tempfile::tempdir().unwrap();
    write_fixtures(dir.path());
    let ctx = SessionContext {
        cwd: dir.path().canonicalize().unwrap(),
        session_id: Some("guard".into()),
        hashline: true,
        artifacts: true,
        code_intelligence: true,
        structural_edits: true,
        command_output_minimization: true,
        ..SessionContext::default()
    };
    let tools = CapabilityRegistry::builtin_only()
        .tools_for_session(&ctx)
        .await;
    let mut problems = Vec::new();
    let mut checked = 0;
    for tool in &tools {
        let name = tool.name();
        let schema = tool.parameters();
        let required: Vec<&str> = schema["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if required.is_empty() {
            continue;
        }
        let Some(good) = minimal_args(name) else {
            problems.push(format!(
                "{name}: add its smallest valid call to minimal_args"
            ));
            continue;
        };
        let can_succeed = !NO_GOOD_CALL.iter().any(|(tool, _)| *tool == name);
        if can_succeed {
            // Proves the call is valid, so a later error is about the key.
            if let Err(error) = run(tool, good.clone()).await {
                problems.push(format!("{name}: the call in minimal_args failed: {error}"));
                continue;
            }
        }
        for key in required {
            let mut without = good.clone();
            let removed = without.as_object_mut().unwrap().remove(key);
            assert!(removed.is_some(), "{name}: minimal_args lacks `{key}`");
            checked += 1;
            match run(tool, without).await {
                Ok(()) => problems.push(format!(
                    "{name}: the schema requires `{key}` but the tool ran without it. \
                     Drop `{key}` from `required`, or make the tool refuse without it."
                )),
                Err(error) if !can_succeed && !error.contains(key) => problems.push(format!(
                    "{name}: without `{key}` it failed for another reason: {error}"
                )),
                Err(_) => {}
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    assert!(checked >= 20, "only {checked} required keys were checked");
}
