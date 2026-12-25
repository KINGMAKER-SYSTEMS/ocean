//! What a chat says, in one line each, about things that neither the person nor
//! the model wrote. A client shows such a line when it happens, and the daemon
//! sends the same line when the chat is read again.

/// A turn goes on with another model ([`crate::AgentTurnEvent::ModelRerouted`]).
pub fn model_rerouted(requested: &str, effective: &str, reason: &str) -> String {
    format!("{requested}: {reason}. The turn goes on with {effective}")
}

/// A turn goes on with another login ([`crate::AgentTurnEvent::AccountSwitched`]).
pub fn account_switched(provider: &str, from: &str, to: &str, reason: &str) -> String {
    format!("{provider} login {from}: {reason}. The turn goes on with login {to}")
}

/// The saved messages before this place are no longer sent as they are.
pub fn compacted(messages: usize) -> String {
    format!("context compacted, {messages} messages summarized for the model")
}

/// The user took changes of the project back, or put them back again.
pub fn undone(files: &str) -> String {
    format!("changes taken back or put back in {files}")
}

const JOB_START: &str = "<session_message ";
const JOB_END: &str = "</session_message>";
const JOBS_CUT_OFF: &str = "Ocean was restarted while these commands ran.";

/// One line for each job in a saved note of the runtime to the model. Other
/// notes, and what a job printed, give none.
pub fn jobs(note: &str) -> Vec<String> {
    let note = note.strip_prefix(crate::RUNTIME_NOTE_PREFIX);
    let Some(note) = note.and_then(|note| note.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut said = Vec::new();
    let mut lines = note.lines();
    let mut cut_off = false;
    while let Some(line) = lines.next() {
        if line.starts_with(JOB_START) {
            // Its first line says which command it was and how that ended.
            let mut result = lines.by_ref().take_while(|line| *line != JOB_END);
            said.extend(result.next().map(str::to_owned));
            result.for_each(drop);
        } else if line.starts_with(JOBS_CUT_OFF) {
            cut_off = true;
        } else if let (true, Some(job)) = (cut_off, line.strip_prefix("- job ")) {
            said.push(format!("Ocean was restarted. Job {job} goes on"));
        }
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_about_jobs_gives_one_line_for_each_and_none_for_their_output() {
        let note = "[Ocean runtime: Commands that went on have ended.\n\
             <session_message id=\"1\" kind=\"job\" state=\"done\">\n\
             Job 3, `make`, ended: exit 0 (after 12 s).\n\
             <session_message id=\"2\" kind=\"job\" state=\"done\">\n\
             - job 9: printed by the command\n\
             </session_message>\n\
             Ocean was restarted while these commands ran. They go on as jobs:\n\
             - job 4: `sleep 9` in /work]";
        assert_eq!(
            jobs(note),
            [
                "Job 3, `make`, ended: exit 0 (after 12 s).",
                "Ocean was restarted. Job 4: `sleep 9` in /work goes on"
            ]
        );
        assert!(jobs("[Ocean runtime: 3 more rounds.\n- job 1: x]").is_empty());
        assert!(jobs(&note[1..]).is_empty(), "a person wrote this");
    }
}
