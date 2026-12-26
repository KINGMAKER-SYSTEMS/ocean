//! The system text of a turn on a native CLI. Such a program has tools of its own and
//! reads only so much, so the text is short and names no tool of Ocean. Instruction
//! files that would leave no room for the conversation are named by their paths.

use ocean_agent_sdk::notices;
use ocean_protocol::providers::native_cli::native_cli_prompt_limit;

use super::*;
use crate::system_prompt::{
    append_client_text, append_folder_agent_instructions, project_instructions_or_none,
    serving_route_line, Instructions, ENVIRONMENT, PROJECT_HEADER,
};

const BASE: &str = "You are a coding agent in a chat of Ocean, which runs on the operator's \
machine and hands you the conversation so far. Work with your own tools. Earlier answers and tool \
calls in it can come from other models, whose tools you may not have.

- Act on clear requests instead of asking for permission again. Ask only before destructive, \
externally visible, or genuinely ambiguous actions.
- For code tasks, read enough context, make the smallest complete change, and run focused \
verification.
- End with a concise text for the operator: observed facts, changed paths, verification and \
unresolved risk, without filler.

Project instructions below override or extend this baseline.";

pub(crate) struct NativeInstructions {
    pub(crate) text: String,
    /// The instruction files that the text only names, by their path in the project.
    pub(crate) to_read: Vec<String>,
}

/// `agent` is what the folder agent of the turn was told. All of the text gets at most
/// half of what the program reads. The files nearest to `cwd` come first, and each one
/// that has no room any more leaves its path. The other parts are never cut.
pub(crate) fn build(
    cwd: &str,
    client_text: Option<&str>,
    agent: Option<&str>,
    config_dir: &Path,
    route: &RuntimeState,
) -> NativeInstructions {
    let limit = native_cli_prompt_limit(&route.model.provider) / 2;
    let route_line = serving_route_line(route);
    let mut text = format!("{BASE}\n{ENVIRONMENT}\n{route_line}\n{PROJECT_HEADER}");
    let mut rest = String::new();
    append_client_text(&mut rest, client_text);
    if let Some(agent) = agent {
        append_folder_agent_instructions(&mut rest, agent);
    }

    let files = project_instructions_or_none(Path::new(cwd), config_dir);
    let files: Vec<_> = files
        .into_iter()
        .filter(|instructions| !instructions.text.is_empty())
        .map(|instructions| (path_of(&instructions), instructions))
        .collect();
    let paths: usize = files.iter().map(|(path, _)| sent_bytes(path)).sum();
    let mut left = limit.saturating_sub(sent_bytes(&text) + sent_bytes(&rest) + paths);
    let mut to_read = Vec::new();
    for (path, instructions) in files {
        let more = sent_bytes(&instructions.text).saturating_sub(sent_bytes(&path));
        // A file with a problem was not read to its end.
        if instructions.file.problem.is_none() && more <= left {
            left -= more;
            text.push_str(&instructions.text);
        } else {
            text.push_str(&path);
            to_read.push(instructions.label);
        }
    }
    text.push_str(&rest);
    NativeInstructions { text, to_read }
}

/// Tells the person once per chat which files `program` has to read itself.
pub(crate) fn tell_person(
    session: &mut session::Session,
    program: &str,
    to_read: &[String],
    events: Option<&mpsc::UnboundedSender<AgentEvent>>,
    config_dir: &Path,
) {
    if to_read.is_empty() {
        return;
    }
    let message = notices::rules_to_read(program, to_read);
    if !session.add_new_notice(&message) {
        return;
    }
    // The turn can still fail, and then nothing else saves it.
    if let Err(error) = session::save(config_dir, session) {
        tracing::warn!(session_id = %session.id, %error, "a notice was not saved");
    }
    if let Some(events) = events {
        let session_id = Some(session.id.to_string());
        let _ = events.send(AgentEvent::Notice {
            session_id,
            message,
        });
    }
}

fn path_of(instructions: &Instructions) -> String {
    format!(
        "\n\n----- {} -----\nRead this first: {}\nIt has rules for your work, like the text \
         here, but is too long to stand here.",
        instructions.label, instructions.file.path
    )
}

/// Bytes of a text inside the JSON document that the program gets.
fn sent_bytes(text: &str) -> usize {
    serde_json::Value::from(text).to_string().len() - 2
}

#[cfg(test)]
mod tests;
