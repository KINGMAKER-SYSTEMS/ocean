//! What a native CLI did, shown like the calls of any other model. The program ran its
//! tools itself, so no row of the chat holds them, only the record of its answer.

use ocean_core::{SessionToolContext, SessionTranscriptEntry};
use ocean_protocol::{
    native_run::{NativeRun, NativeRunEnd, NativeStepState},
    AssistantMessage, Message,
};
use serde_json::Value;

/// How much a line of the chat quotes of what a failed program said.
const QUOTED_CHARS: usize = 400;

/// The steps of the answer at `row`, oldest first: each call, and its result.
pub(super) fn steps(
    row: usize,
    message: &Message,
) -> Vec<(SessionToolContext, SessionToolContext)> {
    let Some((answer, run)) = run_of(message) else {
        return Vec::new();
    };
    let steps = (run.earlier_steps..).zip(&run.steps);
    steps
        .map(|(number, step)| {
            let call = SessionToolContext {
                kind: "call".into(),
                tool_call_id: format!("native-{row}-{number}"),
                // As the runtime named it when it was live.
                tool_name: format!("native_{}::{}", answer.provider, step.tool),
                arguments: Some(Value::Object(step.arguments.clone())),
                is_error: None,
                text: String::new(),
            };
            let result = SessionToolContext {
                kind: "result".into(),
                arguments: None,
                is_error: Some(step.state != NativeStepState::Ok),
                text: match step.state {
                    NativeStepState::Unfinished => "did not finish".into(),
                    NativeStepState::Ok | NativeStepState::Error => String::new(),
                },
                ..call.clone()
            };
            (call, result)
        })
        .collect()
}

pub(super) fn entry(
    result: SessionToolContext,
    message: &Message,
    call: usize,
) -> SessionTranscriptEntry {
    SessionTranscriptEntry {
        role: "tool".into(),
        timestamp_ms: run_of(message).map(|(answer, _)| answer.timestamp),
        text: result.text,
        images: Vec::new(),
        tool_call_id: Some(result.tool_call_id),
        tool_name: Some(result.tool_name),
        is_error: result.is_error,
        call: Some(call),
    }
}

/// What the program did not get of the chat, as it was said when it started.
pub(super) fn left_out(message: &Message) -> Option<String> {
    let (answer, run) = run_of(message)?;
    run.left_out(&answer.provider)
}

/// How the program ended, if there is something to say, for the person who started it. A
/// run that was stopped says so in its answer.
pub(super) fn ending(message: &Message) -> Option<String> {
    let (answer, run) = run_of(message)?;
    let name = run.version.as_ref().unwrap_or(&answer.provider);
    let line = match run.end {
        NativeRunEnd::Finished | NativeRunEnd::MaxTurns | NativeRunEnd::Stopped => return None,
        NativeRunEnd::NoClosingEvent => {
            format!("{name} ended without saying that its work was done")
        }
        NativeRunEnd::CutOff => {
            format!("{name} stopped in the middle of the answer, at its model's output limit")
        }
        NativeRunEnd::Failed => name.clone() + &failure(run),
    };
    Some(line)
}

fn failure(run: &NativeRun) -> String {
    let mut line = match (run.exit_code, run.signal) {
        (Some(code), _) => format!(" ended with exit code {code}"),
        (None, Some(signal)) => format!(" was ended by signal {signal}"),
        (None, None) => " failed".into(),
    };
    if let Some(said) = &run.error_text {
        let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
        line.push_str(": ");
        line.extend(said.chars().take(QUOTED_CHARS));
    }
    line
}

/// Bytes that the steps add to a page.
pub(super) fn bytes(message: &Message) -> usize {
    let steps = run_of(message).map(|(_, run)| run.steps.iter());
    let size = |step: &ocean_protocol::native_run::NativeStep| {
        let arguments = step.arguments.values().filter_map(Value::as_str);
        2 * step.tool.len() + arguments.map(str::len).sum::<usize>()
    };
    steps.into_iter().flatten().map(size).sum()
}

fn run_of(message: &Message) -> Option<(&AssistantMessage, &NativeRun)> {
    let Message::Assistant(answer) = message else {
        return None;
    };
    Some((answer, answer.native_run.as_deref()?))
}
