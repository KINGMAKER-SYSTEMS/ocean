//! `call_tool`: the one listed tool through which a model runs the tools that its
//! request does not list. A search result gives it their definitions.
//!
//! The saved call and its result keep this name, because Gemini pairs them by it
//! and a changed call would cost the provider's cache. Whoever shows or examines
//! saved messages reads them through [`with_targets`].

use std::borrow::Cow;

use serde_json::{json, Map, Value};

use crate::tool_args::{finalize_tool_arguments, invalid_tool_arguments_message};
use crate::types::{Content, Message, Tool};

pub const CALL_TOOL: &str = "call_tool";

/// With `arguments_as_text`, `arguments` is a string that holds the JSON object:
/// Gemini answers an object without listed properties with malformed calls.
pub fn definition(arguments_as_text: bool) -> Tool {
    let arguments = if arguments_as_text {
        json!({
            "type": "string",
            "description": "The tool's arguments, as its definition describes them, written as one JSON object, for example {\"path\":\"a.txt\"}"
        })
    } else {
        json!({
            "type": "object",
            "description": "The tool's arguments, as its definition describes them"
        })
    };
    Tool {
        name: CALL_TOOL.into(),
        description:
            "Run a tool whose definition a search_tools result in this conversation gives.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Exact name of the tool"
                },
                "arguments": arguments
            },
            "required": ["name", "arguments"],
            "additionalProperties": false
        }),
    }
}

/// The tool that a call with these `arguments` runs, and what the tool gets. An
/// error is the text for the model.
pub fn target(arguments: &Value) -> Result<(String, Value), String> {
    const SHAPE: &str = r#"tool not run: call_tool takes the tool's name in `name` and all of the tool's arguments in `arguments`, for example {"name":"some_tool","arguments":{"path":"a.txt"}}"#;
    let Some(call) = arguments.as_object() else {
        return Err(SHAPE.into());
    };
    let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
    if name.is_empty() {
        return Err(SHAPE.into());
    }
    let given = match call.get("arguments") {
        Some(Value::Object(given)) => Value::Object(given.clone()),
        Some(Value::String(text)) => finalize_tool_arguments(text),
        // A tool without arguments. Others beside `name` are in the wrong place.
        None | Some(Value::Null) if call.keys().all(|key| key == "name" || key == "arguments") => {
            Value::Object(Map::new())
        }
        _ => return Err(SHAPE.into()),
    };
    match invalid_tool_arguments_message(&given) {
        Some(error) => Err(format!("`arguments` for `{name}`: {error}")),
        None => Ok((name.to_owned(), given)),
    }
}

/// Puts each call that went through [`CALL_TOOL`], and its result, under the name
/// and the arguments of the tool that it was for.
pub fn show_targets(messages: &mut [Message]) {
    // The calls of the newest reply that have no result yet, oldest first: ids can
    // repeat, in a later reply and even in one.
    let mut open: Vec<(String, String)> = Vec::new();
    for message in messages {
        match message {
            Message::User { .. } => {}
            Message::Assistant(assistant) => {
                open.clear();
                for part in &mut assistant.content {
                    let Content::ToolCall {
                        id,
                        name,
                        arguments,
                        ..
                    } = part
                    else {
                        continue;
                    };
                    if name != CALL_TOOL {
                        continue;
                    }
                    if let Ok((tool, given)) = target(arguments) {
                        *name = tool;
                        *arguments = given;
                    }
                    open.push((id.clone(), name.clone()));
                }
            }
            Message::ToolResult(result) if result.tool_name == CALL_TOOL => {
                if let Some(call) = open.iter().position(|(id, _)| *id == result.tool_call_id) {
                    result.tool_name = open.remove(call).1;
                }
            }
            Message::ToolResult(_) => {}
        }
    }
}

/// `messages` after [`show_targets`]; a copy only when one of them needs it.
pub fn with_targets(messages: &[Message]) -> Cow<'_, [Message]> {
    let calls =
        |part: &Content| matches!(part, Content::ToolCall { name, .. } if name == CALL_TOOL);
    let uses_it = messages.iter().any(|message| {
        matches!(message, Message::Assistant(assistant) if assistant.content.iter().any(calls))
    });
    if !uses_it {
        return Cow::Borrowed(messages);
    }
    let mut messages = messages.to_vec();
    show_targets(&mut messages);
    Cow::Owned(messages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_gives_its_tool_and_arguments() {
        for (arguments, given) in [
            (json!({"path": "a"}), json!({"path": "a"})),
            (json!(r#"{"path": "a"}"#), json!({"path": "a"})),
            (json!(r#"{"path": "a",}"#), json!({"path": "a"})),
            (json!(""), json!({})),
            (Value::Null, json!({})),
        ] {
            let call = json!({"name": "lsp", "arguments": arguments});
            assert_eq!(target(&call), Ok(("lsp".into(), given)), "{call}");
        }
        assert_eq!(
            target(&json!({"name": "lsp"})),
            Ok(("lsp".into(), json!({})))
        );
    }

    #[test]
    fn a_call_in_another_shape_is_refused_with_the_right_one() {
        for call in [
            json!({}),
            Value::Null,
            json!({"name": "", "arguments": {}}),
            json!({"name": 5, "arguments": {}}),
            json!({"name": "lsp", "arguments": [1]}),
            json!({"name": "lsp", "path": "a"}),
        ] {
            let error = target(&call).unwrap_err();
            assert!(error.contains(r#""arguments":{"#), "{call}: {error}");
        }
        for (text, reason) in [("[1]", "not an object"), (r#"{"path": "#, "truncated")] {
            let error = target(&json!({"name": "lsp", "arguments": text})).unwrap_err();
            assert!(error.contains("`lsp`") && error.contains(reason), "{error}");
        }
    }

    fn messages(rows: Value) -> Vec<Message> {
        serde_json::from_value(rows).unwrap()
    }

    fn call(id: &str, name: &str, arguments: Value) -> Value {
        json!({
            "role": "assistant", "api": "a", "provider": "p", "model": "m", "usage": {},
            "stop_reason": "toolUse", "timestamp": 1,
            "content": [{"type": "toolCall", "id": id, "name": name, "arguments": arguments}]
        })
    }

    fn result(id: &str, name: &str) -> Value {
        json!({
            "role": "toolResult", "tool_call_id": id, "tool_name": name, "timestamp": 1,
            "is_error": false, "content": [{"type": "text", "text": "ok"}]
        })
    }

    #[test]
    fn saved_calls_show_the_tool_that_ran() {
        let saved = messages(json!([
            call(
                "1",
                CALL_TOOL,
                json!({"name": "todo", "arguments": r#"{"op":"list"}"#})
            ),
            result("1", CALL_TOOL),
            call("1", CALL_TOOL, json!({"arguments": {}})),
            result("1", CALL_TOOL),
            call("2", "read", json!({"path": "a"})),
            result("2", "read"),
        ]));
        let shown = json!(messages(json!([
            call("1", "todo", json!({"op": "list"})),
            result("1", "todo"),
            // No tool to name.
            call("1", CALL_TOOL, json!({"arguments": {}})),
            result("1", CALL_TOOL),
            call("2", "read", json!({"path": "a"})),
            result("2", "read"),
        ])));
        assert_eq!(json!(with_targets(&saved)), shown);
        assert!(matches!(with_targets(&saved[4..]), Cow::Borrowed(_)));
    }
}
