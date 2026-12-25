//! A print of a source file that has to be cut ends with the outline of the file.
#![cfg(unix)]

use std::path::Path;
use std::sync::Arc;

use ocean_runtime::{AgentTool, BuiltinProvider, CapabilityRegistry, SessionContext};
use serde_json::{json, Value};

/// 300 functions on 900 lines.
fn source(mark: &str) -> String {
    let filler = "x".repeat(60);
    (0..300)
        .map(|n| format!("fn part_{n}() {{\n    // {mark} {filler}\n}}\n"))
        .collect()
}

async fn tools(registry: &CapabilityRegistry, cwd: &Path, chat: &str) -> Vec<Arc<dyn AgentTool>> {
    let ctx = SessionContext {
        cwd: cwd.to_owned(),
        session_id: Some(chat.into()),
        artifacts: true,
        ..SessionContext::default()
    };
    registry.tools_for_session(&ctx).await
}

async fn run(tools: &[Arc<dyn AgentTool>], name: &str, args: Value) -> String {
    let tool = tools.iter().find(|tool| tool.name() == name).unwrap();
    let result = tool.execute("1", args).await.unwrap();
    let parts = result.content.iter().filter_map(|part| part.as_text());
    parts.collect::<Vec<_>>().join("\n")
}

fn has_outline(text: &str) -> bool {
    let count = text.matches("[outline of ").count();
    assert!(count < 2, "{text}");
    assert_eq!(count == 1, text.contains("\n448-450 fn part_149()\n"));
    count == 1
}

#[tokio::test]
async fn a_chat_gets_the_outline_of_a_cut_print_once_for_each_version() {
    let folder = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(folder.path().join(name), text).unwrap();
    write("a.rs", &source("first"));
    let registry = CapabilityRegistry::new(vec![Arc::new(BuiltinProvider::new())]);
    let chat = tools(&registry, folder.path(), "chat").await;

    let bash = |command: &str| run(&chat, "bash", json!({ "command": command }));
    let read = |args: Value| run(&chat, "read", args);

    // Nothing is missing in these.
    assert!(!has_outline(&bash("head -n 90 a.rs").await));
    assert!(!has_outline(
        &read(json!({ "path": "a.rs", "limit": 90 })).await
    ));

    let text = bash("cat a.rs").await;
    assert!(has_outline(&text), "{text}");
    assert!(text.contains("[exit 0]\n[outline of "), "{text}");
    assert!(text.contains("a.rs, 900 lines; "), "{text}");
    assert!(!has_outline(&bash("sed -n '1,800p' a.rs").await));
    assert!(!has_outline(&read(json!({ "path": "a.rs" })).await));

    // Another version, and another chat.
    write("a.rs", &source("other"));
    assert!(has_outline(&read(json!({ "path": "a.rs" })).await));
    let other = tools(&registry, folder.path(), "other chat").await;
    let text = run(
        &other,
        "bash",
        json!({ "command": "nl -ba a.rs | head -n 850" }),
    )
    .await;
    assert!(has_outline(&text), "{text}");

    // The next turn of the chat has new tools.
    let later = tools(&registry, folder.path(), "chat").await;
    let text = run(&later, "read", json!({ "path": "a.rs" })).await;
    assert!(!has_outline(&text), "{text}");

    // More than a print of one file.
    write("b.rs", &source("second"));
    assert!(!has_outline(&bash("cat b.rs b.rs").await));
    assert!(!has_outline(&bash("grep -n '' b.rs").await));
}

/// The parser nests the members of a long union, and this program runs the outline on
/// a thread of the same size as the daemon does.
#[tokio::test]
async fn a_generated_union_has_an_outline_too() {
    let folder = tempfile::tempdir().unwrap();
    let members: String = (0..12_000).map(|n| format!("  | 'icon-{n}'\n")).collect();
    let text = format!("export type IconName =\n{members};\n");
    std::fs::write(folder.path().join("icons.d.ts"), text).unwrap();
    let registry = CapabilityRegistry::new(vec![Arc::new(BuiltinProvider::new())]);
    let chat = tools(&registry, folder.path(), "chat").await;
    let text = run(&chat, "bash", json!({ "command": "cat icons.d.ts" })).await;
    assert!(
        text.contains("\n1-12002 type IconName = | 'icon-0'"),
        "{text}"
    );
}
