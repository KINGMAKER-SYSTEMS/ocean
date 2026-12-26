//! Translation from Ocean daemon [`AgentTurnEvent`]s to ACP [`SessionUpdate`]s.
//!
//! The only state is [`ShownTurn`]. The caller is responsible for
//! filtering events to the active session and for turn lifecycle (turn_started
//! / turn_finished drive the prompt response, not a SessionUpdate).
//!
//! Design notes:
//! - Ocean's interactive **components** (kanban/table/chart/…) have no ACP
//!   equivalent. Rather than drop them, we render a compact Markdown summary
//!   into the agent message stream so nothing is lost in the editor.
//! - Tool calls map onto ACP's tool-call lifecycle: started → `ToolCall`
//!   (Pending), chunk/finished → `ToolCallUpdate` (InProgress/Completed/Failed).

use agent_client_protocol::schema::{
    ContentBlock, ContentChunk, SessionUpdate, TextContent, ToolCall, ToolCallContent, ToolCallId,
    ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use ocean_agent_sdk::{
    live_output::LiveOutput, AgentTurnEvent, AgentTurnStatus, ToolCall as OceanToolCall, ToolResult,
};
use std::collections::HashMap;

/// How much live output of a call the editor gets with each piece.
const LIVE_OUTPUT_KEPT: usize = 8 * 1024;

/// What the editor knows of a turn.
#[derive(Default)]
pub struct ShownTurn {
    /// What the running calls have printed. An update replaces the content of a call in
    /// the editor, so each one has to repeat what came before.
    running: HashMap<uuid::Uuid, LiveOutput>,
    /// It was told that the disk with the folder does not answer.
    waits_for_disk: bool,
}

/// Wrap a plain string into an ACP text `ContentBlock`.
pub fn text_block(text: impl Into<String>) -> ContentBlock {
    ContentBlock::Text(TextContent::new(text))
}

/// Text that the editor's Markdown shows as it is. The fence is longer than any
/// run of backticks in the text, so nothing inside can close it.
pub fn verbatim_block(text: &str) -> ContentBlock {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    text_block(format!("{fence}\n{text}\n{fence}"))
}

fn text_chunk(text: impl Into<String>) -> ContentChunk {
    ContentChunk::new(text_block(text))
}

fn tool_content(text: impl Into<String>) -> ToolCallContent {
    // `ToolCallContent: From<T> where T: Into<ContentBlock>`.
    text_block(text).into()
}

/// Best-effort mapping from an Ocean tool name to an ACP [`ToolKind`] so the
/// editor can pick a sensible icon. Unknown tools fall back to `Other`.
fn tool_kind(name: &str) -> ToolKind {
    let n = name.to_ascii_lowercase();
    if n.contains("read") || n.contains("cat") || n.contains("view") || n.contains("ls") {
        ToolKind::Read
    } else if n.contains("write")
        || n.contains("edit")
        || n.contains("apply")
        || n.contains("patch")
    {
        ToolKind::Edit
    } else if n.contains("delete") || n.contains("rm") || n.contains("remove") {
        ToolKind::Delete
    } else if n.contains("move") || n.contains("rename") || n.contains("mv") {
        ToolKind::Move
    } else if n.contains("search") || n.contains("grep") || n.contains("find") || n.contains("glob")
    {
        ToolKind::Search
    } else if n.contains("fetch") || n.contains("http") || n.contains("web") || n.contains("curl") {
        ToolKind::Fetch
    } else if n.contains("bash")
        || n.contains("exec")
        || n.contains("run")
        || n.contains("shell")
        || n.contains("cmd")
    {
        ToolKind::Execute
    } else {
        ToolKind::Other
    }
}

/// Convert one daemon event into zero or one ACP session update.
///
/// Returns `None` for events that don't correspond to a streamed update
/// (turn lifecycle, session bookkeeping, component unmount, extensions) and for
/// output of a call that is not running.
pub fn event_to_update(event: &AgentTurnEvent, turn: &mut ShownTurn) -> Option<SessionUpdate> {
    match event {
        AgentTurnEvent::AssistantTextDelta { delta, .. } => {
            Some(SessionUpdate::AgentMessageChunk(text_chunk(delta.clone())))
        }

        // Failover honesty (OCEAN-275): tell the editor the turn was rerouted
        // to a different model than requested, as a visible message chunk.
        AgentTurnEvent::ModelRerouted {
            requested,
            effective,
            ..
        } => Some(SessionUpdate::AgentMessageChunk(text_chunk(format!(
            "⚠ {requested} unavailable — turn running on {effective} (fallback)\n"
        )))),

        AgentTurnEvent::Extension {
            extension, payload, ..
        } if extension == "ocean.local_only" => {
            let text = payload["text"].as_str()?;
            let line = text_chunk(format!("{text}\n"));
            Some(SessionUpdate::AgentMessageChunk(line))
        }

        // A spent plan handing work to a backup login is said out loud too.
        AgentTurnEvent::AccountSwitched {
            provider, from, to, ..
        } => Some(SessionUpdate::AgentMessageChunk(text_chunk(format!(
            "{provider} account {from} hit its limit; continuing on account {to}\n"
        )))),

        AgentTurnEvent::HookRan { message, .. } | AgentTurnEvent::Notice { message, .. } => Some(
            SessionUpdate::AgentMessageChunk(text_chunk(format!("{message}\n"))),
        ),

        // Network honesty: a silent reconnect is indistinguishable from a hung
        // agent in an editor, so say it out loud the same way a reroute does.
        AgentTurnEvent::ProviderRetrying {
            attempt,
            max_attempts,
            reason,
            ..
        } => Some(SessionUpdate::AgentMessageChunk(text_chunk(format!(
            "⚠ {reason} — reconnecting ({attempt}/{max_attempts})\n"
        )))),

        // A chat has no place for a ticking line, so it says once that the turn waits for
        // a disk, and nothing of a wait for a local model.
        AgentTurnEvent::ProviderWaiting { phase, .. } => {
            let waited = std::mem::replace(&mut turn.waits_for_disk, phase == "folder");
            (turn.waits_for_disk && !waited).then(|| {
                let line = "The disk with this folder does not answer. The turn goes on when \
                            it does.\n";
                SessionUpdate::AgentMessageChunk(text_chunk(line))
            })
        }

        AgentTurnEvent::ThinkingDelta { delta, .. } => {
            Some(SessionUpdate::AgentThoughtChunk(text_chunk(delta.clone())))
        }

        AgentTurnEvent::ToolCallStarted { call, .. } => {
            turn.running.insert(call.id.0, LiveOutput::default());
            Some(SessionUpdate::ToolCall(ocean_tool_to_acp(call)))
        }

        AgentTurnEvent::ToolCallChunk {
            call_id,
            offset,
            chunk,
            ..
        } => {
            let output = turn.running.get_mut(&call_id.0)?;
            output.add(*offset, chunk, LIVE_OUTPUT_KEPT);
            let shown: Vec<&str> = output.lines().collect();
            let mut fields = ToolCallUpdateFields::default();
            fields.status = Some(ToolCallStatus::InProgress);
            fields.content = Some(vec![tool_content(shown.join("\n"))]);
            Some(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                acp_tool_id(call_id),
                fields,
            )))
        }

        AgentTurnEvent::ToolCallFinished {
            call_id, result, ..
        } => {
            turn.running.remove(&call_id.0);
            Some(SessionUpdate::ToolCallUpdate(tool_result_update(
                call_id, result,
            )))
        }

        // Components: summarize as Markdown so the content survives in editors
        // that can't render the live component.
        AgentTurnEvent::ComponentRender { kind, props, .. } => Some(
            SessionUpdate::AgentMessageChunk(text_chunk(render_component_markdown(kind, props))),
        ),

        // No streamed update for these.
        AgentTurnEvent::TurnStarted { .. }
        | AgentTurnEvent::TurnFinished { .. }
        | AgentTurnEvent::SessionCreated { .. }
        | AgentTurnEvent::SessionConfigChanged { .. }
        | AgentTurnEvent::ComponentUnmount { .. }
        | AgentTurnEvent::BrowserActivity { .. }
        | AgentTurnEvent::SurfacePatch { .. }
        | AgentTurnEvent::SlackCanvas { .. }
        | AgentTurnEvent::SteeringDelivered { .. }
        | AgentTurnEvent::Extension { .. } => None,
    }
}

fn ocean_tool_to_acp(call: &OceanToolCall) -> ToolCall {
    let mut tc = ToolCall::new(acp_tool_id_from_uuid(&call.id.0), call.name.clone());
    tc.kind = tool_kind(&call.name);
    tc.status = ToolCallStatus::Pending;
    tc.raw_input = Some(call.args_json.clone());
    tc
}

fn tool_result_update(
    call_id: &ocean_agent_sdk::ToolCallId,
    result: &ToolResult,
) -> ToolCallUpdate {
    let status = if result.ok {
        ToolCallStatus::Completed
    } else {
        ToolCallStatus::Failed
    };
    // Also when there is none, because it replaces the live output.
    let content = match result.output.as_str() {
        "" => Vec::new(),
        output => vec![tool_content(output)],
    };
    let mut fields = ToolCallUpdateFields::default();
    fields.status = Some(status);
    fields.content = Some(content);
    fields.raw_output = result.metadata_json.clone();
    ToolCallUpdate::new(acp_tool_id(call_id), fields)
}

fn acp_tool_id(id: &ocean_agent_sdk::ToolCallId) -> ToolCallId {
    acp_tool_id_from_uuid(&id.0)
}

fn acp_tool_id_from_uuid(id: &uuid::Uuid) -> ToolCallId {
    ToolCallId::new(id.to_string())
}

/// Render an Ocean component as a compact Markdown block. We special-case the
/// common, easily-linearized kinds and fall back to a fenced JSON dump so the
/// information is always present even for kinds we don't format explicitly.
fn render_component_markdown(kind: &str, props: &serde_json::Value) -> String {
    match kind {
        "markdown" => props
            .get("content")
            .or_else(|| props.get("markdown"))
            .and_then(|v| v.as_str())
            .map(|s| format!("\n{s}\n"))
            .unwrap_or_else(|| fenced_json(kind, props)),

        "table" => render_table(props).unwrap_or_else(|| fenced_json(kind, props)),

        "callout" => {
            let variant = props
                .get("variant")
                .and_then(|v| v.as_str())
                .unwrap_or("info");
            let title = props.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let body = props
                .get("body")
                .or_else(|| props.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let head = if title.is_empty() {
                format!("**[{}]**", variant.to_uppercase())
            } else {
                format!("**[{}] {}**", variant.to_uppercase(), title)
            };
            format!("\n> {head}\n>\n> {}\n", body.replace('\n', "\n> "))
        }

        "code" => {
            let lang = props.get("language").and_then(|v| v.as_str()).unwrap_or("");
            let code = props
                .get("code")
                .or_else(|| props.get("content"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            format!("\n```{lang}\n{code}\n```\n")
        }

        // Generic fallback: a labeled fenced JSON block. Nothing is lost.
        _ => fenced_json(kind, props),
    }
}

fn render_table(props: &serde_json::Value) -> Option<String> {
    let columns = props.get("columns")?.as_array()?;
    let rows = props.get("rows")?.as_array()?;

    let columns: Vec<(&str, &str)> = columns
        .iter()
        .map(|column| {
            let key = column.get("key").and_then(serde_json::Value::as_str);
            let header = column
                .get("label")
                .and_then(serde_json::Value::as_str)
                .or(key)
                .or_else(|| column.as_str())
                .unwrap_or_default();
            (header, key.unwrap_or(header))
        })
        .collect();

    let headers: Vec<String> = columns
        .iter()
        .map(|(header, _)| escape_table_text(header))
        .collect();
    let mut out = String::from("\n| ");
    out.push_str(&headers.join(" | "));
    out.push_str(" |\n| ");
    out.push_str(
        &headers
            .iter()
            .map(|_| "---")
            .collect::<Vec<_>>()
            .join(" | "),
    );
    out.push_str(" |\n");

    for row in rows {
        let cells: Vec<String> = match row {
            serde_json::Value::Array(arr) => arr.iter().map(cell_to_string).collect(),
            serde_json::Value::Object(_) => columns
                .iter()
                .map(|(_, key)| row.get(*key).map(cell_to_string).unwrap_or_default())
                .collect(),
            other => vec![cell_to_string(other)],
        };
        out.push_str("| ");
        out.push_str(&cells.join(" | "));
        out.push_str(" |\n");
    }
    Some(out)
}

fn cell_to_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => escape_table_text(s),
        serde_json::Value::Null => String::new(),
        other => escape_table_text(&other.to_string()),
    }
}

fn escape_table_text(text: &str) -> String {
    // Flatten line endings to one space so every Markdown row stays on one line.
    text.replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
}

fn fenced_json(kind: &str, props: &serde_json::Value) -> String {
    let pretty = serde_json::to_string_pretty(props).unwrap_or_else(|_| props.to_string());
    format!("\n**[component: {kind}]**\n```json\n{pretty}\n```\n")
}

/// Map a finished turn's Ocean status to the ACP stop reason for the prompt
/// response. `EndTurn` is the success case; failures and cancellations map to
/// their ACP equivalents.
pub fn stop_reason_for(status: &AgentTurnStatus) -> agent_client_protocol::schema::StopReason {
    use agent_client_protocol::schema::StopReason;
    match status {
        AgentTurnStatus::Completed => StopReason::EndTurn,
        AgentTurnStatus::Cancelled => StopReason::Cancelled,
        AgentTurnStatus::Failed => StopReason::Refusal,
        // Queued/Running shouldn't appear on a TurnFinished, but if they do,
        // treat as a normal end so the editor isn't left hanging.
        AgentTurnStatus::Queued | AgentTurnStatus::Running => StopReason::EndTurn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::StopReason;
    use ocean_agent_sdk::{AgentSessionId, AgentTurnId};
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn a_chat_that_stays_on_the_owners_computers_says_so() {
        let told = |extension: &str| {
            let event = AgentTurnEvent::Extension {
                extension: extension.into(),
                payload: json!({"local_only": true, "text": "This chat stays."}),
                scope: Some(AgentSessionId(Uuid::from_u128(1))),
            };
            event_to_update(&event, &mut ShownTurn::default())
        };
        let Some(SessionUpdate::AgentMessageChunk(chunk)) = told("ocean.local_only") else {
            panic!("the editor is not told");
        };
        assert_eq!(chunk.content, text_block("This chat stays.\n"));
        assert!(told("ocean.session_title_changed").is_none());
    }

    #[test]
    fn tool_kind_classifies_names_case_insensitively_and_in_order() {
        for (name, expected) in [
            ("READ_file", ToolKind::Read),
            ("write_file", ToolKind::Edit),
            ("rm_file", ToolKind::Delete),
            ("rename_file", ToolKind::Move),
            ("grep_text", ToolKind::Search),
            ("web_fetch", ToolKind::Fetch),
            ("run_command", ToolKind::Execute),
            ("web_search", ToolKind::Search),
            ("read_file", ToolKind::Read),
            ("list_tools", ToolKind::Read),
        ] {
            assert_eq!(tool_kind(name), expected, "{name}");
        }
    }

    #[test]
    fn markdown_component_uses_content_or_markdown_then_json_fallback() {
        assert_eq!(
            render_component_markdown("markdown", &json!({"content": "hello"})),
            "\nhello\n"
        );
        assert_eq!(
            render_component_markdown("markdown", &json!({"markdown": "world"})),
            "\nworld\n"
        );
        let props = json!({"content": 7});
        assert_eq!(
            render_component_markdown("markdown", &props),
            format!(
                "\n**[component: markdown]**\n```json\n{}\n```\n",
                serde_json::to_string_pretty(&props).unwrap()
            )
        );
    }

    #[test]
    fn callout_component_formats_title_variant_and_each_body_line() {
        assert_eq!(
            render_component_markdown("callout", &json!({"body":"one\ntwo"})),
            "\n> **[INFO]**\n>\n> one\n> two\n"
        );
        assert_eq!(
            render_component_markdown(
                "callout",
                &json!({"variant":"warning", "title":"Care", "body":"text"})
            ),
            "\n> **[WARNING] Care**\n>\n> text\n"
        );
    }

    #[test]
    fn code_component_formats_language_and_defaults_to_empty_language() {
        assert_eq!(
            render_component_markdown("code", &json!({"language":"rust", "code":"fn main() {}"})),
            "\n```rust\nfn main() {}\n```\n"
        );
        assert_eq!(
            render_component_markdown("code", &json!({"code":"text"})),
            "\n```\ntext\n```\n"
        );
    }

    #[test]
    fn escape_table_text_escapes_backslashes_before_pipes() {
        assert_eq!(escape_table_text(r"a\b|c\|d"), r"a\\b\|c\\\|d");
    }

    #[test]
    fn escape_table_text_flattens_each_line_ending_to_one_space() {
        assert_eq!(escape_table_text("a\r\nb\rc\nd"), "a b c d");
    }

    #[test]
    fn cell_to_string_formats_and_escapes_json_values() {
        assert_eq!(cell_to_string(&json!(null)), "");
        assert_eq!(cell_to_string(&json!(-12.5)), "-12.5");
        assert_eq!(cell_to_string(&json!(true)), "true");
        assert_eq!(cell_to_string(&json!(false)), "false");
        assert_eq!(cell_to_string(&json!("a|b\nc")), r"a\|b c");
        assert_eq!(
            cell_to_string(&json!({"nested": {"text": r"a\b|c"}})),
            r#"{"nested":{"text":"a\\\\b\|c"}}"#
        );
    }

    #[test]
    fn fenced_json_labels_and_pretty_prints_objects() {
        assert_eq!(
            fenced_json("chart", &json!({"count": 2})),
            "\n**[component: chart]**\n```json\n{\n  \"count\": 2\n}\n```\n"
        );
        assert_eq!(
            fenced_json("empty", &json!({})),
            "\n**[component: empty]**\n```json\n{}\n```\n"
        );
    }

    #[test]
    fn unknown_component_uses_labeled_json_block() {
        let props = json!({"value": 1});
        assert_eq!(
            render_component_markdown("widget", &props),
            format!(
                "\n**[component: widget]**\n```json\n{}\n```\n",
                serde_json::to_string_pretty(&props).unwrap()
            )
        );
    }
    #[test]
    fn object_rows_use_column_keys_with_display_labels() {
        let props = json!({
            "columns": [{"key": "name", "label": "Name"}, {"key": "score"}],
            "rows": [{"name": "a", "Name": "wrong", "score": 7}, {"name": "b"}],
        });
        assert_eq!(
            render_component_markdown("table", &props),
            "\n| Name | score |\n| --- | --- |\n| a | 7 |\n| b |  |\n"
        );
    }

    #[test]
    fn object_rows_fall_back_to_display_headers_without_keys() {
        let props = json!({
            "columns": ["name", {"label": "Score"}],
            "rows": [{"name": "a", "Score": 7}],
        });
        assert_eq!(
            render_component_markdown("table", &props),
            "\n| name | Score |\n| --- | --- |\n| a | 7 |\n"
        );
    }

    #[test]
    fn array_rows_use_position() {
        let props = json!({
            "columns": [{"key": "name", "label": "Name"}, "score", "active"],
            "rows": [["a", 7, true], ["b", null, false]],
        });
        assert_eq!(
            render_component_markdown("table", &props),
            "\n| Name | score | active |\n| --- | --- | --- |\n| a | 7 | true |\n| b |  | false |\n"
        );
    }

    #[test]
    fn table_escapes_headers_and_cells_without_changing_lookup() {
        let props = json!({
            "columns": ["A|B\nC"],
            "rows": [
                {"A|B\nC": "first|second\r\nthird\rfourth\nfifth"},
                ["backslash\\|pipe"],
                [{"nested": "a|b"}],
                "one|cell",
            ],
        });
        assert_eq!(
            render_component_markdown("table", &props),
            concat!(
                "\n| A\\|B C |\n| --- |\n",
                "| first\\|second third fourth fifth |\n",
                "| backslash",
                r"\\\|",
                "pipe |\n",
                "| {\"nested\":\"a\\|b\"} |\n",
                "| one\\|cell |\n",
            )
        );
    }

    #[test]
    fn incomplete_tables_fall_back_to_fenced_json() {
        for (props, expected) in [
            (json!({"rows": []}), "{\n  \"rows\": []\n}"),
            (json!({"columns": []}), "{\n  \"columns\": []\n}"),
        ] {
            assert_eq!(
                render_component_markdown("table", &props),
                format!("\n**[component: table]**\n```json\n{expected}\n```\n")
            );
        }
    }

    #[test]
    fn render_table_returns_none_without_column_or_row_arrays() {
        assert_eq!(render_table(&json!({"rows": []})), None);
        assert_eq!(render_table(&json!({"columns": "name", "rows": []})), None);
        assert_eq!(render_table(&json!({"columns": ["name"]})), None);
        assert_eq!(
            render_table(&json!({"columns": ["name"], "rows": {"a": 1}})),
            None
        );
    }

    #[test]
    fn render_table_header_falls_back_from_label_to_key_to_bare_string() {
        let props = json!({
            "columns": [{"key": "k", "label": "Label"}, {"key": "only"}, "bare"],
            "rows": [],
        });
        assert_eq!(
            render_table(&props),
            Some(String::from(
                "\n| Label | only | bare |\n| --- | --- | --- |\n"
            ))
        );
    }

    #[test]
    fn render_table_object_rows_look_up_column_keys_and_blank_missing_ones() {
        let props = json!({
            "columns": [{"key": "k", "label": "Label"}, "bare"],
            "rows": [{"k": "x", "bare": 2}, {"k": "y"}, {"bare": null}],
        });
        assert_eq!(
            render_table(&props),
            Some(String::from(
                "\n| Label | bare |\n| --- | --- |\n| x | 2 |\n| y |  |\n|  |  |\n"
            ))
        );
    }

    #[test]
    fn render_table_array_rows_use_position() {
        let props = json!({
            "columns": ["x", "y", "z"],
            "rows": [["a", 7, null, true]],
        });
        assert_eq!(
            render_table(&props),
            Some(String::from(
                "\n| x | y | z |\n| --- | --- | --- |\n| a | 7 |  | true |\n"
            ))
        );
    }

    #[test]
    fn render_table_scalar_rows_fill_one_cell() {
        let props = json!({"columns": ["v"], "rows": ["solo", 3]});
        assert_eq!(
            render_table(&props),
            Some(String::from("\n| v |\n| --- |\n| solo |\n| 3 |\n"))
        );
    }

    #[test]
    fn render_table_escapes_pipes_in_headers_and_cells() {
        let props = json!({
            "columns": [{"label": "A|B", "key": "k"}],
            "rows": [{"k": "x|y"}, ["p|q"], "r|s"],
        });
        assert_eq!(
            render_table(&props),
            Some(String::from(
                "\n| A\\|B |\n| --- |\n| x\\|y |\n| p\\|q |\n| r\\|s |\n"
            ))
        );
    }

    fn one_update(event: &AgentTurnEvent) -> Option<SessionUpdate> {
        event_to_update(event, &mut ShownTurn::default())
    }

    #[test]
    fn acp_tool_id_is_the_uuid_hyphenated_string() {
        let id = Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        assert_eq!(id.to_string(), "01234567-89ab-cdef-0123-456789abcdef");
        assert_eq!(acp_tool_id_from_uuid(&id), ToolCallId::new(id.to_string()));
    }

    #[test]
    fn assistant_text_becomes_a_message_chunk() {
        let update = one_update(&AgentTurnEvent::AssistantTextDelta {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            delta: "hello".into(),
        });
        let Some(SessionUpdate::AgentMessageChunk(chunk)) = update else {
            panic!("expected an assistant message chunk");
        };
        assert_eq!(chunk.content, text_block("hello"));
    }

    #[test]
    fn a_wait_for_a_disk_is_told_once_and_one_for_a_model_never() {
        let mut turn = ShownTurn::default();
        let phases = ["folder", "folder", "over", "gate", "first_token", "folder"];
        let told = phases.map(|phase| {
            let event = AgentTurnEvent::ProviderWaiting {
                session_id: AgentSessionId(Uuid::nil()),
                turn_id: AgentTurnId(Uuid::nil()),
                phase: phase.into(),
                elapsed_s: 10,
                ahead: None,
            };
            event_to_update(&event, &mut turn).is_some()
        });
        assert_eq!(told, [true, false, false, false, false, true]);
    }

    #[test]
    fn thinking_becomes_a_thought_chunk() {
        let update = one_update(&AgentTurnEvent::ThinkingDelta {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            delta: "thinking".into(),
        });
        let Some(SessionUpdate::AgentThoughtChunk(chunk)) = update else {
            panic!("expected an assistant thought chunk");
        };
        assert_eq!(chunk.content, text_block("thinking"));
    }

    #[test]
    fn tool_call_starts_pending_with_classified_kind() {
        let id = Uuid::from_u128(1);
        let args = json!({"path": "file.txt"});
        for (name, kind) in [
            ("read_file", ToolKind::Read),
            ("offshore_dispatch", ToolKind::Edit),
            ("surface_patch", ToolKind::Edit),
        ] {
            let update = one_update(&AgentTurnEvent::ToolCallStarted {
                session_id: AgentSessionId(Uuid::nil()),
                turn_id: AgentTurnId(Uuid::nil()),
                call: OceanToolCall {
                    id: ocean_agent_sdk::ToolCallId(id),
                    name: name.into(),
                    args_json: args.clone(),
                },
                started_at_ms: None,
            });
            let Some(SessionUpdate::ToolCall(call)) = update else {
                panic!("expected a tool call");
            };
            assert_eq!(call.tool_call_id, ToolCallId::new(id.to_string()));
            assert_eq!(call.title, name);
            assert_eq!(call.kind, kind);
            assert_eq!(call.status, ToolCallStatus::Pending);
            assert_eq!(call.raw_input.as_ref(), Some(&args));
        }
    }

    #[test]
    fn finished_tool_call_reports_status_and_output() {
        let id = Uuid::from_u128(1);
        let metadata = json!({"count": 1});
        for (ok, status) in [
            (true, ToolCallStatus::Completed),
            (false, ToolCallStatus::Failed),
        ] {
            let update = one_update(&AgentTurnEvent::ToolCallFinished {
                session_id: AgentSessionId(Uuid::nil()),
                turn_id: AgentTurnId(Uuid::nil()),
                call_id: ocean_agent_sdk::ToolCallId(id),
                result: ToolResult {
                    ok,
                    output: "result".into(),
                    metadata_json: Some(metadata.clone()),
                },
            });
            let Some(SessionUpdate::ToolCallUpdate(update)) = update else {
                panic!("expected a tool call update");
            };
            assert_eq!(update.tool_call_id, ToolCallId::new(id.to_string()));
            assert_eq!(update.fields.status, Some(status));
            assert_eq!(update.fields.content, Some(vec![tool_content("result")]));
            assert_eq!(update.fields.raw_output.as_ref(), Some(&metadata));
        }
    }

    #[test]
    fn live_output_grows_until_the_result_replaces_it() {
        let id = ocean_agent_sdk::ToolCallId(Uuid::from_u128(1));
        let (session_id, turn_id) = (AgentSessionId(Uuid::nil()), AgentTurnId(Uuid::nil()));
        let chunk = |offset, chunk: &str| AgentTurnEvent::ToolCallChunk {
            session_id,
            turn_id,
            call_id: id.clone(),
            offset: Some(offset),
            chunk: chunk.into(),
        };
        let mut running = ShownTurn::default();
        let mut shown = |event| {
            let Some(SessionUpdate::ToolCallUpdate(update)) = event_to_update(&event, &mut running)
            else {
                return None;
            };
            Some((update.fields.status, update.fields.content))
        };
        let live = |text: &str| {
            let content = vec![tool_content(text)];
            Some((Some(ToolCallStatus::InProgress), Some(content)))
        };

        assert_eq!(shown(chunk(0, "early\n")), None, "the call has not started");
        shown(AgentTurnEvent::ToolCallStarted {
            session_id,
            turn_id,
            call: OceanToolCall {
                id: id.clone(),
                name: "bash".into(),
                args_json: json!({}),
            },
            started_at_ms: Some(1),
        });
        assert_eq!(shown(chunk(0, "one\n")), live("one"));
        assert_eq!(shown(chunk(4, "10%\r20%\r")), live("one\n20%"));
        assert_eq!(shown(chunk(100, "after a gap\n")), live("after a gap"));
        let finished = AgentTurnEvent::ToolCallFinished {
            session_id,
            turn_id,
            call_id: id.clone(),
            result: ToolResult {
                ok: true,
                output: String::new(),
                metadata_json: None,
            },
        };
        let nothing = Some((Some(ToolCallStatus::Completed), Some(Vec::new())));
        assert_eq!(shown(finished), nothing);
        assert_eq!(shown(chunk(112, "late\n")), None, "the call has ended");
    }

    #[test]
    fn turn_started_has_no_session_update() {
        assert!(one_update(&AgentTurnEvent::TurnStarted {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            model: None,
        })
        .is_none());
    }

    #[test]
    fn terminal_status_maps_to_acp_stop_reason() {
        for (status, reason) in [
            (AgentTurnStatus::Completed, StopReason::EndTurn),
            (AgentTurnStatus::Cancelled, StopReason::Cancelled),
            (AgentTurnStatus::Failed, StopReason::Refusal),
        ] {
            assert_eq!(stop_reason_for(&status), reason);
        }
    }
}
