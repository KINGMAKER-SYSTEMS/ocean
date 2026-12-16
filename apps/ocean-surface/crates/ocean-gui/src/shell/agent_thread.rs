use super::agent::{AgentBlock, AgentEvent, AgentState, AgentTurn, ToolStatus};
use super::canvas::{CanvasLedger, prompt_with_canvas_context};
use super::daemon::{ModelInfo, ProjectInfo, SessionSummary};
use super::gui_control::{ComponentId, GuiCommand, REGION_CHAT_INLINE, RegionId};

pub(super) fn compact_text_stat(text: &str) -> String {
    match text.chars().count() {
        0 => "waiting".to_string(),
        1 => "1 char".to_string(),
        count => format!("{count} chars"),
    }
}

pub(super) fn tool_call_summary(args_preview: &str, output: &str, status: ToolStatus) -> String {
    let output_stat = if output.is_empty() {
        match status {
            ToolStatus::Running => "waiting".to_string(),
            ToolStatus::Ok => "no output".to_string(),
            ToolStatus::Err => "error output pending".to_string(),
        }
    } else {
        compact_text_stat(output)
    };

    if args_preview.trim().is_empty() || args_preview == "{}" {
        output_stat
    } else {
        format!("{args_preview} · {output_stat}")
    }
}

/// Render a permission request's args JSON into a compact, single-line summary
/// for the approval banner. Objects render as `key: value` pairs; everything
/// else is shown inline. Mirrors the web surface's `summarize_args` (OCEAN-64),
/// kept short so the card stays scannable.
pub(super) fn permission_args_summary(args: &serde_json::Value) -> String {
    match args {
        serde_json::Value::Null => String::new(),
        serde_json::Value::Object(map) if !map.is_empty() => map
            .iter()
            .map(|(key, value)| {
                let rendered = match value {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                format!("{key}: {rendered}")
            })
            .collect::<Vec<_>>()
            .join(" · "),
        other => other.to_string(),
    }
}

/// Pull a readable label out of agent component props, checking the common
/// content-bearing keys in priority order before falling back to a scalar
/// value or `None`.
pub(super) fn render_props_text(props: &serde_json::Value) -> Option<String> {
    if let Some(object) = props.as_object() {
        for key in [
            "text", "markdown", "title", "label", "body", "content", "heading", "summary",
        ] {
            if let Some(text) = object.get(key).and_then(serde_json::Value::as_str)
                && !text.trim().is_empty()
            {
                return Some(text.to_string());
            }
        }
        return None;
    }

    match props {
        serde_json::Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

pub(super) fn current_model_toolbar_label(
    current: &Option<String>,
    models: &[ModelInfo],
) -> String {
    let Some(current) = current.as_deref() else {
        return "pending".to_string();
    };

    models
        .iter()
        .find(|model| model.id == current)
        .map(|model| {
            if model.label.is_empty() {
                model.id.clone()
            } else {
                model.label.clone()
            }
        })
        .unwrap_or_else(|| current.to_string())
}

pub(super) fn current_project_toolbar_label(
    current: &Option<String>,
    projects: &[ProjectInfo],
) -> String {
    let Some(current) = current.as_deref() else {
        return "no project".to_string();
    };
    projects
        .iter()
        .find(|p| p.id == current)
        .map(|p| {
            if p.name.is_empty() {
                p.id.clone()
            } else {
                p.name.clone()
            }
        })
        .unwrap_or_else(|| current.to_string())
}

pub(super) fn current_session_toolbar_label(agent: &AgentState) -> String {
    if !agent.session_title.trim().is_empty() {
        return agent.session_title.clone();
    }

    agent
        .session_id
        .as_deref()
        .map(short_session_label)
        .unwrap_or_else(|| "new session".to_string())
}

pub(super) fn session_title_hint(prompt: &str) -> Option<String> {
    let title = prompt.trim().chars().take(60).collect::<String>();
    (!title.is_empty()).then_some(title)
}

pub(super) fn short_session_label(session_id: &str) -> String {
    let short = session_id.chars().take(8).collect::<String>();
    format!("session {short}")
}

pub(super) fn compact_session_title(session: &SessionSummary) -> String {
    if !session.title.trim().is_empty() {
        session.title.clone()
    } else {
        short_session_label(&session.id)
    }
}

pub(super) fn turns_from_session_transcript(
    entries: Vec<super::daemon::SessionTranscriptEntry>,
) -> Vec<AgentTurn> {
    let mut turns = Vec::new();

    for entry in entries {
        if entry.text.trim().is_empty() && entry.tool_name.is_none() {
            continue;
        }

        match entry.role.as_str() {
            "user" => turns.push(AgentTurn::user(entry.text)),
            "assistant" => {
                let mut turn = AgentTurn::assistant(format!("snapshot-{}", turns.len()));
                if entry.is_error.unwrap_or(false) {
                    turn.blocks.push(AgentBlock::ToolCall {
                        call_id: format!("snapshot-error-{}", turns.len()),
                        name: "assistant_error".to_string(),
                        args_preview: String::new(),
                        output: entry.text,
                        status: ToolStatus::Err,
                        expanded: true,
                    });
                } else {
                    turn.blocks.push(AgentBlock::Text(entry.text));
                }
                turns.push(turn);
            }
            "tool" => {
                let mut turn = AgentTurn::assistant(format!("snapshot-tool-{}", turns.len()));
                turn.blocks.push(AgentBlock::ToolCall {
                    call_id: format!("snapshot-tool-{}", turns.len()),
                    name: entry.tool_name.unwrap_or_else(|| "tool".to_string()),
                    args_preview: String::new(),
                    output: entry.text,
                    status: if entry.is_error.unwrap_or(false) {
                        ToolStatus::Err
                    } else {
                        ToolStatus::Ok
                    },
                    expanded: false,
                });
                turns.push(turn);
            }
            _ => {}
        }
    }

    turns
}

pub(super) fn build_submit_prompt(prompt: &str, native_ledger: Option<&CanvasLedger>) -> String {
    // The native canvas is the one and only turn-context source. No tab gate and
    // no legacy `prompt_with_surface_context` call: the SurfaceLedger block must
    // never ride alongside the native block again.
    prompt_with_canvas_context(prompt, native_ledger)
}

pub(super) fn gui_command_for_agent_event(
    event: &AgentEvent,
    component_already_mounted: bool,
) -> Option<GuiCommand> {
    match event {
        AgentEvent::SessionCreated { session_id, .. } => Some(GuiCommand::OpenSession {
            session_id: session_id.clone(),
        }),
        AgentEvent::TurnStarted { session_id, .. } => Some(GuiCommand::SwitchSession {
            session_id: session_id.clone(),
        }),
        AgentEvent::ComponentRender {
            component_id,
            kind,
            props,
            replace,
            ..
        } => Some(GuiCommand::MountComponent {
            region: RegionId::from(REGION_CHAT_INLINE),
            component_id: ComponentId::from(component_id.as_str()),
            kind: kind.clone(),
            props: props.clone(),
            replace: *replace || component_already_mounted,
        }),
        AgentEvent::ComponentUnmount { component_id, .. } => Some(GuiCommand::UnmountComponent {
            component_id: ComponentId::from(component_id.as_str()),
        }),
        // Surface patches drive the native canvas ledger directly (Slice 6),
        // not the gui_control component tree — no GuiCommand to emit.
        AgentEvent::SurfacePatch { .. }
        | AgentEvent::Other
        | AgentEvent::Extension { .. }
        | AgentEvent::BrowserActivity { .. }
        | AgentEvent::AssistantTextDelta { .. }
        | AgentEvent::ThinkingDelta { .. }
        | AgentEvent::ToolCallStarted { .. }
        | AgentEvent::ToolCallChunk { .. }
        | AgentEvent::ToolCallFinished { .. }
        | AgentEvent::TurnFinished { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::agent::AgentRole;
    use super::*;

    #[test]
    fn compact_stats_summarize_hidden_agent_blocks() {
        assert_eq!(compact_text_stat(""), "waiting");
        assert_eq!(compact_text_stat("a"), "1 char");
        assert_eq!(compact_text_stat("abc"), "3 chars");
        assert_eq!(
            tool_call_summary("{\"cmd\":\"pwd\"}", "/repo", ToolStatus::Ok),
            "{\"cmd\":\"pwd\"} · 5 chars"
        );
        assert_eq!(tool_call_summary("{}", "", ToolStatus::Running), "waiting");
    }

    #[test]
    fn toolbar_labels_prefer_catalogue_and_titles() {
        let agent = AgentState {
            model: Some("gpt-5.5".to_string()),
            session_title: "Daily Room".to_string(),
            ..Default::default()
        };

        assert_eq!(
            current_model_toolbar_label(
                &agent.model,
                &[ModelInfo {
                    id: "gpt-5.5".to_string(),
                    provider: "openai-codex".to_string(),
                    label: "GPT-5.5 (Codex)".to_string(),
                }]
            ),
            "GPT-5.5 (Codex)"
        );
        assert_eq!(current_session_toolbar_label(&agent), "Daily Room");
    }

    #[test]
    fn session_snapshot_transcript_becomes_agent_turns() {
        let turns = turns_from_session_transcript(vec![
            super::super::daemon::SessionTranscriptEntry {
                role: "user".to_string(),
                text: "hello".to_string(),
                tool_name: None,
                is_error: None,
            },
            super::super::daemon::SessionTranscriptEntry {
                role: "tool".to_string(),
                text: "/repo".to_string(),
                tool_name: Some("pwd".to_string()),
                is_error: Some(false),
            },
        ]);

        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].role, AgentRole::User);
        assert_eq!(turns[1].role, AgentRole::Assistant);
    }

    #[test]
    fn render_props_text_prefers_content_bearing_keys() {
        assert_eq!(
            render_props_text(&serde_json::json!({ "title": "Sales brief" })).as_deref(),
            Some("Sales brief")
        );
        // `text` wins over `title` when both are present.
        assert_eq!(
            render_props_text(&serde_json::json!({ "title": "T", "text": "Body" })).as_deref(),
            Some("Body")
        );
        // Blank strings are skipped in favor of the next candidate key.
        assert_eq!(
            render_props_text(&serde_json::json!({ "text": "  ", "label": "Fallback" })).as_deref(),
            Some("Fallback")
        );
        // A bare string payload is used directly.
        assert_eq!(
            render_props_text(&serde_json::json!("just text")).as_deref(),
            Some("just text")
        );
        // Nothing readable yields None.
        assert_eq!(render_props_text(&serde_json::json!({ "count": 3 })), None);
        assert_eq!(render_props_text(&serde_json::Value::Null), None);
    }

    #[test]
    fn component_render_event_becomes_gui_mount_command() {
        let command = gui_command_for_agent_event(
            &AgentEvent::ComponentRender {
                session_id: "s1".to_string(),
                component_id: "approval-1".to_string(),
                kind: "confirm".to_string(),
                props: serde_json::json!({ "title": "Restart daemon" }),
                replace: false,
            },
            false,
        )
        .expect("component render should map to a gui command");

        assert_eq!(
            command,
            super::super::gui_control::GuiCommand::MountComponent {
                region: super::super::gui_control::RegionId::from(
                    super::super::gui_control::REGION_CHAT_INLINE
                ),
                component_id: super::super::gui_control::ComponentId::from("approval-1"),
                kind: "confirm".to_string(),
                props: serde_json::json!({ "title": "Restart daemon" }),
                replace: false,
            }
        );
    }

    #[test]
    fn permission_args_summary_renders_object_as_inline_pairs() {
        let summary = permission_args_summary(&serde_json::json!({ "cmd": "cargo check" }));
        assert_eq!(summary, "cmd: cargo check");
    }

    #[test]
    fn permission_args_summary_handles_null_and_scalars() {
        assert_eq!(permission_args_summary(&serde_json::Value::Null), "");
        assert_eq!(
            permission_args_summary(&serde_json::json!("rm -rf /tmp/x")),
            "\"rm -rf /tmp/x\""
        );
    }

    /// OCEAN-168 / Slice 9: turn-context must come from the native CanvasLedger
    /// ONLY. OCEAN-154 had shipped BOTH the native `<ocean_canvas_context>` block
    /// AND the legacy `<ocean_surface_context>` (SurfaceLedger / tldraw-era) block
    /// on the Surface tab, feeding the agent two overlapping canvas descriptions —
    /// the real intent-loss bug this slice closes. The send path now folds in the
    /// single native block via `build_submit_prompt`; this test asserts the legacy
    /// double-block is gone.
    #[test]
    fn submit_prompt_injects_only_the_native_canvas_context_not_the_legacy_block() {
        use super::super::canvas::{
            ActorRef as CanvasActorRef, CanvasComponentPatch, CanvasLedger, CanvasMode,
            ComponentId, Rect, SurfacePatch,
        };

        let mut ledger = CanvasLedger::new("canvas:main", "sess-1", CanvasMode::Freeform);
        ledger.apply_patch(
            SurfacePatch::UpsertComponent {
                component: CanvasComponentPatch {
                    id: ComponentId::new("brief-1"),
                    kind: "brief_card".to_string(),
                    rect: Some(Rect::new(420.0, 120.0, 320.0, 220.0)),
                    z_index: None,
                    content: serde_json::json!({ "title": "Sales Brief" }),
                    metadata: serde_json::Value::Null,
                },
            },
            CanvasActorRef::agent(Some("sage".into())),
            1_000,
        );

        let out = build_submit_prompt("what is on the canvas?", Some(&ledger));

        // The user's prompt still leads.
        assert!(out.starts_with("what is on the canvas?"));
        // The single authoritative (native) canvas block is present, with the live
        // component id so the model reuses it.
        assert!(
            out.contains("<ocean_canvas_context>"),
            "native canvas context block must be injected"
        );
        assert!(
            out.contains("brief-1"),
            "native component id must reach the model"
        );
        // The legacy SurfaceLedger / tldraw-era block must NOT also be appended.
        assert!(
            !out.contains("<ocean_surface_context>"),
            "legacy surface-context block must not ride alongside the native block (OCEAN-168)"
        );
        assert!(
            !out.contains("<ocean_surface_contract>"),
            "legacy surface contract must not be injected either"
        );
    }

    /// With no native canvas yet, the send path injects no canvas block at all —
    /// not the native one and not the demoted legacy one. Keeps non-canvas turns
    /// clean and proves the legacy block is fully off the prompt path.
    #[test]
    fn submit_prompt_with_no_native_canvas_injects_no_context_block() {
        let out = build_submit_prompt("hello", None);
        assert_eq!(out, "hello");
        assert!(!out.contains("<ocean_canvas_context>"));
        assert!(!out.contains("<ocean_surface_context>"));
    }
}
