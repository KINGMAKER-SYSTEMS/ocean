//! What people and Ocean read of saved calls that went through `call_tool`.

use super::*;
use serde_json::json;

fn rows(calls: &[(&str, Value, &str)]) -> Vec<Message> {
    let mut rows = vec![Message::user_text("go")];
    for (tool, arguments, output) in calls {
        let mut round = scripted_assistant("");
        round.content = vec![Content::ToolCall {
            // Some providers number their calls from one in every round.
            id: "1".into(),
            name: "call_tool".into(),
            arguments: json!({"name": tool, "arguments": arguments}),
            thought_signature: None,
        }];
        rows.push(Message::Assistant(round));
        rows.push(Message::ToolResult(ocean_protocol::ToolResultMessage {
            tool_call_id: "1".into(),
            tool_name: "call_tool".into(),
            content: vec![Content::text(*output)],
            is_error: false,
            timestamp: 1,
        }));
    }
    rows
}

#[test]
fn saved_calls_are_read_as_calls_of_the_tool_that_ran() {
    let stat = json!({"id": "score", "kind": "stat", "props": 1});
    let patch = "[a.rs#1f]\nDEL 4";
    let calls = [
        ("component_render", stat.clone(), "rendered"),
        ("todo", json!({"op": "list"}), "1. [ ] ship it"),
        ("hashline_edit", json!({"patch": patch}), "applied"),
        // Gemini writes the arguments as text.
        ("lsp", json!(r#"{"action":"hover"}"#), "fn main"),
    ];
    let rows = rows(&calls);
    let names = calls.each_ref().map(|(tool, ..)| *tool);
    let mut session =
        session::Session::new_with_route(SessionId::new_v4(), "fake-ok".into(), "fake".into());
    session.replace_messages(rows.clone());

    let detail = session::session_detail(session.clone());
    // One user message, then two rows for each call.
    let shown = detail.transcript.iter().skip(2).step_by(2);
    let shown: Vec<_> = shown.map(|row| row.tool_name.as_deref().unwrap()).collect();
    assert_eq!(shown, names);
    let called = detail.tool_context.iter().filter(|row| row.kind == "call");
    let called: Vec<_> = called.map(|row| row.tool_name.as_str()).collect();
    assert_eq!(called, names);
    let last = detail.tool_context.iter().rfind(|row| row.kind == "call");
    assert_eq!(
        last.unwrap().arguments,
        Some(json!({"action": "hover"})),
        "the tool's own arguments"
    );
    assert_eq!(detail.messages, *json!(rows).as_array().unwrap());

    let newest = SessionWindow {
        limit: Some(1),
        ..Default::default()
    };
    let window = session::session_window(session.clone(), newest);
    assert_eq!(window.tool_context[0].tool_name, "lsp");
    assert_eq!(window.components.len(), 1);
    assert_eq!(window.components[0].arguments, Some(stat));

    let mut edits = session::EditRecord::default();
    edits.add(&rows, Path::new("/work"));
    let files = json!(edits)["files"].clone();
    assert_eq!(files, json!({"/work/a.rs": 1}));

    assert_eq!(handoff::open_tasks(&rows), "- ship it\n");
    let activity = advisor_activity::advisor_activity_view(&rows);
    let seen: Vec<_> = activity.calls.iter().map(|call| &call.tool_name).collect();
    assert_eq!(seen, names);
}
