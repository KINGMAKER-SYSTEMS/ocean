//! Made-up payloads for `ocean hooks test`.

use std::path::Path;

use anyhow::{bail, ensure, Context};
use ocean_core::SessionKind;
use ocean_hooks::{
    payload::{About, EndReason, News, Outcome, Payload, Source, ToolUse, Trigger, Waiting},
    HookCommand, HookEvent,
};
use serde_json::{json, Map, Value};

/// A payload of `event` that the hook runs for, if there is one here. `changes` take the
/// place of its fields.
pub(super) async fn payload(
    hook: &HookCommand,
    event: HookEvent,
    cwd: &str,
    changes: &Map<String, Value>,
) -> anyhow::Result<Payload> {
    let about = About {
        cwd: cwd.into(),
        session_id: "00000000-0000-0000-0000-000000000000".into(),
        session_title: "A test of the hook".into(),
        turn_id: "00000000-0000-0000-0000-000000000000".into(),
        client_type: Some("tui".into()),
        kind: hook.kinds.first().copied().unwrap_or(SessionKind::Chat),
        agent: None,
        model: "test".into(),
        permission_mode: (!event.only_tells() && event != HookEvent::PreCompact)
            .then(|| "default".into()),
    };
    let duration_ms = hook.min_secs.saturating_mul(1000).max(90_000);
    let samples = news(event, Path::new(cwd), duration_ms);
    let samples = samples.into_iter();
    let samples: Vec<_> = samples
        .map(|news| Payload::new(news, about.clone()))
        .collect();
    let tool = changes.get("tool_name").and_then(Value::as_str);
    let is_of_tool = |sample: &&Payload| {
        let call = sample.news.call();
        tool.is_none_or(|tool| call.is_some_and(|call| call.tool_name == tool))
    };
    let mut named: Vec<_> = samples.iter().filter(is_of_tool).collect();
    if named.is_empty() {
        named.extend(&samples);
    }
    let mut sample = named[0];
    for fitting in named {
        if hook.wants(fitting).await {
            sample = fitting;
            break;
        }
    }

    let mut fields = serde_json::to_value(sample)?;
    for (name, value) in changes {
        fields[name] = value.clone();
    }
    let mut changed: Payload = serde_json::from_value(fields)
        .with_context(|| format!("`--with` does not fit {}", event.as_str()))?;
    let written = serde_json::to_value(&changed)?;
    for (name, value) in changes {
        ensure!(
            written.get(name) == Some(value),
            "{} has no field `{name}`",
            event.as_str()
        );
    }
    // What is written does not have Ocean's own name for the tool.
    if let (Some(call), Some(of_sample)) = (changed.news.call_mut(), sample.news.call()) {
        call.own_name = match call.tool_name == of_sample.tool_name {
            true => of_sample.own_name.clone(),
            false => call.tool_name.clone(),
        };
    }
    Ok(changed)
}

/// The fields of `--with`, and the event that they name.
pub(super) fn changes(
    text: Option<&str>,
) -> anyhow::Result<(Map<String, Value>, Option<HookEvent>)> {
    let Some(text) = text else {
        return Ok(Default::default());
    };
    let Ok(Value::Object(changes)) = serde_json::from_str(text) else {
        bail!("`--with` takes a JSON object with fields of the payload");
    };
    let event = changes.get("hook_event_name").cloned();
    let event = event.map(serde_json::from_value).transpose();
    Ok((changes, event.context("`--with` names an unknown event")?))
}

/// Something for every filter that an entry can have. Only the tools of a tool server
/// have to be named with `--with`.
fn news(event: HookEvent, cwd: &Path, duration_ms: u64) -> Vec<News> {
    match event {
        HookEvent::SessionStart => {
            let sources = Source::ALL.iter();
            let news = sources.map(|&source| News::SessionStart { source });
            news.collect()
        }
        HookEvent::UserPromptSubmit => vec![News::UserPromptSubmit {
            prompt: "Hello".into(),
        }],
        HookEvent::PreToolUse => {
            let calls = calls(cwd).into_iter();
            calls.map(|call| News::PreToolUse { call }).collect()
        }
        HookEvent::PostToolUse => {
            let news = calls(cwd).into_iter().map(|call| News::PostToolUse {
                tool_response: match call.tool_name.as_str() {
                    "Bash" => json!({
                        "stdout": "example.txt", "stderr": "", "interrupted": false, "isImage": false
                    }),
                    _ => "done".into(),
                },
                call,
                duration_ms,
            });
            news.collect()
        }
        HookEvent::PostToolUseFailure => {
            let calls = calls(cwd).into_iter();
            let news = calls.map(|call| News::PostToolUseFailure {
                call,
                error: "it did not work".into(),
                duration_ms,
            });
            news.collect()
        }
        HookEvent::PreCompact => {
            let triggers = Trigger::ALL.iter();
            let news = triggers.map(|&trigger| News::PreCompact { trigger });
            news.collect()
        }
        HookEvent::Stop => vec![News::Stop {
            stop_hook_active: false,
            last_assistant_message: "Done.".into(),
            duration_ms,
        }],
        HookEvent::TurnEnd => {
            let news = Outcome::ALL.iter().map(|&outcome| News::TurnEnd {
                outcome,
                duration_ms,
            });
            news.collect()
        }
        HookEvent::Notification => {
            let news = Waiting::ALL.iter().map(|&waiting| News::Notification {
                notification_type: waiting,
                duration_ms,
            });
            news.collect()
        }
        HookEvent::SessionEnd => {
            let reasons = EndReason::ALL.iter();
            let news = reasons.map(|&reason| News::SessionEnd { reason });
            news.collect()
        }
    }
}

fn calls(cwd: &Path) -> Vec<ToolUse> {
    let file = cwd.join("example.txt");
    let calls = [
        ("Bash", "bash", json!({"command": "ls"})),
        (
            "Write",
            "write",
            json!({"path": "example.txt", "file_path": file, "content": "hello"}),
        ),
        (
            "Edit",
            "edit",
            json!({"path": "example.txt", "file_path": file, "old_string": "a", "new_string": "b"}),
        ),
        (
            "Edit",
            "hashline_edit",
            json!({"patch": "[example.txt#1A2B]\nDEL 1\n", "file_path": file}),
        ),
        (
            "Edit",
            "ast_edit_apply",
            json!({
                "preview_id": "test", "path": "example.txt", "file_path": file,
            }),
        ),
        (
            "Read",
            "read",
            json!({"path": "example.txt", "file_path": file}),
        ),
        ("Glob", "glob", json!({"pattern": "*.txt"})),
        ("Grep", "grep", json!({"pattern": "hello"})),
        (
            "WebFetch",
            "web_fetch",
            json!({"url": "https://example.com/"}),
        ),
        ("WebSearch", "web_search", json!({"query": "hello"})),
    ];
    let calls = calls.map(|(tool_name, own_name, tool_input)| ToolUse {
        tool_name: tool_name.into(),
        tool_input,
        tool_use_id: "call_test".into(),
        own_name: own_name.into(),
    });
    calls.into()
}
