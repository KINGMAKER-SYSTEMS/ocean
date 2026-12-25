//! What a hook says with its exit code and its output. The rules are those of
//! Claude Code: exit code 2 stops the action, and so does JSON that asks for it.

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{Failure, Finished, HookCommand, HookEvent, OnFailure};

/// The most of one text that a hook can add to a chat, in bytes.
const MAX_TEXT: usize = 8 * 1024;

/// Fields that change something in Claude Code and nothing in Ocean.
const WITHOUT_EFFECT: [&str; 7] = [
    "updatedInput",
    "updatedToolOutput",
    "updatedMCPToolOutput",
    "initialUserMessage",
    "sessionTitle",
    "systemMessage",
    "terminalSequence",
];

/// What one hook said.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Said {
    /// Why the action may not happen.
    pub block: Option<String>,
    /// Why a person has to decide about it.
    pub ask: Option<String>,
    /// What the model should know.
    pub context: Option<String>,
    /// What it asked for that Ocean does not do.
    pub ignored: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Output {
    r#continue: Option<bool>,
    stop_reason: Option<String>,
    decision: Option<Decision>,
    reason: Option<String>,
    hook_specific_output: Option<Specific>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Specific {
    permission_decision: Option<Permission>,
    permission_decision_reason: Option<String>,
    additional_context: Option<String>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Decision {
    Block,
    #[serde(alias = "allow")]
    Approve,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Permission {
    Allow,
    Deny,
    /// `defer` leaves the decision to whoever runs Claude Code. Here that is the
    /// person.
    #[serde(alias = "defer")]
    Ask,
}

/// What a hook said when its program ended like this. An error means that it failed.
pub(crate) fn read(
    hook: &HookCommand,
    event: HookEvent,
    finished: &Finished,
) -> Result<Said, Failure> {
    let Finished {
        status,
        stdout,
        stderr,
    } = finished;
    let stdout = stdout.trim();
    let stderr = cut(stderr.trim(), MAX_TEXT);
    let failure = || Failure::exited(*status, &stderr);
    if event.only_tells() {
        return match status.success() {
            true => Ok(Said::default()),
            false => Err(failure()),
        };
    }

    // An answer that is cut off or has something beside it must not pass for silence.
    let beside_text = event == HookEvent::PreToolUse && stdout.contains("\n{");
    let printed =
        (stdout.starts_with('{') || beside_text).then(|| serde_json::from_str::<Output>(stdout));
    match (status.code(), printed) {
        (Some(0), None) => Ok(Said {
            context: event
                .takes_plain_text()
                .then(|| cut(stdout, MAX_TEXT))
                .filter(|text| !text.is_empty()),
            ..Said::default()
        }),
        (Some(0), Some(output)) => {
            let output = output.map_err(|error| {
                Failure::new("it printed JSON that is no answer to this event", error)
            })?;
            Ok(output.said(event))
        }
        (Some(2), printed) => {
            if event == HookEvent::Stop && stdout.is_empty() && lost_its_script(hook, &stderr) {
                return Err(failure());
            }
            let output = printed.and_then(Result::ok).unwrap_or_default();
            let goes_on = event == HookEvent::Stop && output.r#continue == Some(false);
            let mut said = output.said(event);
            if !goes_on && said.block.as_deref().is_none_or(str::is_empty) {
                said.block = Some(stderr);
            }
            Ok(said)
        }
        (_, Some(Ok(output))) if hook.on_failure == OnFailure::Continue => Ok(output.said(event)),
        _ => Err(failure()),
    }
}

/// Whether an interpreter says that it cannot open the script that `args` names. Some
/// shells, Python and Perl end with 2 then, which is no answer. A program that does run
/// can name other files that are missing, so only this one line about such a file counts.
fn lost_its_script(hook: &HookCommand, stderr: &str) -> bool {
    let opened = ["cannot open ", "can't open ", "Can't open "]
        .iter()
        .find_map(|says| stderr.split_once(says));
    let Some((_, opened)) = opened.filter(|_| !stderr.contains('\n')) else {
        return false;
    };
    let (file, _) = opened.split_once(": ").unwrap_or((opened, ""));
    let file = file.trim_end_matches(['\'', '"']);
    let name = file.rsplit('/').next().unwrap_or_default();
    !name.is_empty() && hook.args.iter().any(|arg| arg.contains(name))
}

impl Output {
    fn said(self, event: HookEvent) -> Said {
        let specific = self.hook_specific_output.unwrap_or_default();
        let rest = self.rest.iter().chain(&specific.rest);
        let mut ignored: Vec<_> = rest
            .filter(|(name, value)| WITHOUT_EFFECT.contains(&name.as_str()) && !value.is_null())
            .map(|(name, _)| format!("`{name}`"))
            .collect();
        if specific.permission_decision == Some(Permission::Allow)
            || self.decision == Some(Decision::Approve)
        {
            ignored.push("to allow the action, which only a person can".into());
        }

        let halts = self.r#continue == Some(false);
        let halts_action = halts && event.can_block();
        if halts && !halts_action && event != HookEvent::Stop {
            ignored.push("`continue: false`".into());
        }
        let refuses = halts_action
            || self.decision == Some(Decision::Block)
            || specific.permission_decision == Some(Permission::Deny);
        // Claude Code has no limit for what a `Stop` hook tells the model to do.
        let limit = match event {
            HookEvent::Stop => usize::MAX,
            _ => MAX_TEXT,
        };
        let text = |text: Option<String>| {
            let text = cut(text?.trim(), limit);
            (!text.is_empty()).then_some(text)
        };
        let reason = text(specific.permission_decision_reason)
            .or_else(|| text(self.reason))
            .or_else(|| text(self.stop_reason))
            .unwrap_or_default();
        let mut asks = !refuses && specific.permission_decision == Some(Permission::Ask);
        if asks && event != HookEvent::PreToolUse {
            ignored.push("a person, who is asked only about tools".into());
            asks = false;
        }
        let mut said = Said {
            block: refuses.then(|| reason.clone()),
            ask: asks.then_some(reason),
            context: text(specific.additional_context),
            ignored,
        };
        if event == HookEvent::Stop {
            // Both send the model back to work, and `continue: false` wins.
            let work = said.block.take().filter(|reason| !reason.is_empty());
            said.block = work.or(said.context.take()).filter(|_| !halts);
        }
        said
    }
}

/// The first `limit` bytes of `text`, with a mark if something is missing.
pub fn cut(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let end = (0..=limit).rev().find(|end| text.is_char_boundary(*end));
    format!("{} [cut]", &text[..end.unwrap_or_default()])
}
