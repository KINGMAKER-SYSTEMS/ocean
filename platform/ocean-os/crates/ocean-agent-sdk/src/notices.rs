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

/// The instruction files `files` were too long for `program`, which was told to read
/// them itself.
pub fn rules_to_read(program: &str, files: &[String]) -> String {
    format!(
        "{program} has to read {} itself: there was no room for that in its instructions",
        files.join(", ")
    )
}

/// The user took changes of the project back, or put them back again.
pub fn undone(files: &str) -> String {
    format!("changes taken back or put back in {files}")
}

const START: &str = "<session_message ";
const END: &str = "</session_message>";
const JOBS_CUT_OFF: &str = "Ocean was restarted while these commands ran.";

/// One line for each job, result of a helper and question in a saved note of the
/// runtime to the model. Other notes, and what a job printed or a helper wrote, give
/// none.
pub fn results(note: &str) -> Vec<String> {
    let note = note.strip_prefix(crate::RUNTIME_NOTE_PREFIX);
    let Some(note) = note.and_then(|note| note.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut said = Vec::new();
    let mut lines = note.lines();
    let mut cut_off = false;
    while let Some(line) = lines.next() {
        if let Some(attributes) = line.strip_prefix(START) {
            let mut text = lines.by_ref().take_while(|line| *line != END);
            let of = |name: &str| {
                let (_, value) = attributes.split_once(&format!("{name}=\""))?;
                value.split('"').next()
            };
            let from = of("from").unwrap_or("helper");
            said.extend(match of("kind") {
                // Its first line says which command it was and how that ended.
                Some("job") => text.next().map(str::to_owned),
                Some("result") => {
                    let state = of("state").unwrap_or("done");
                    Some(format!("Helper {from} has ended: {state}."))
                }
                Some("question") => Some(format!("Helper {from} asks something.")),
                _ => None,
            });
            text.for_each(drop);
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
            results(note),
            [
                "Job 3, `make`, ended: exit 0 (after 12 s).",
                "Ocean was restarted. Job 4: `sleep 9` in /work goes on"
            ]
        );
        assert!(results("[Ocean runtime: 3 more rounds.\n- job 1: x]").is_empty());
        assert!(results(&note[1..]).is_empty(), "a person wrote this");
    }

    #[test]
    fn a_note_about_helpers_says_who_has_ended_or_asks_and_not_what_they_wrote() {
        let note = "[Ocean runtime: <session_message id=\"1\" kind=\"result\" from=\"reader\" \
             session=\"2\" state=\"done\" task=\"read it\">\n\
             Job 3 is what I was asked about.\n\
             </session_message>\n\
             This is a report from another session.\n\
             <session_message id=\"3\" kind=\"question\" from=\"asker\" session=\"4\">\n\
             which one?\n\
             </session_message>\n\
             <session_message id=\"5\" kind=\"answer\">\n\
             the second\n\
             </session_message>\n\
             Still open: 1]";
        let lines = [
            "Helper reader has ended: done.",
            "Helper asker asks something.",
        ];
        assert_eq!(results(note), lines);
    }
}
