//! The messages that begin a turn although no person typed them: the one with which Ocean
//! goes on with a chat by itself, because something that the chat waited for has ended,
//! and the task that a helper gets from another session. The web app compiles this file as
//! well, so that every screen tells them apart in the same way.

/// How such a message starts.
pub const MARKER: &str = "[Ocean woke this chat]";

/// The extension event that tells the clients of a chat that a turn is a wake. Its
/// `why` is what [`why`] says.
pub const EVENT: &str = "ocean.chat_woken";

/// Why Ocean woke the chat, in one line for people. `None` for every other message.
pub fn why(message: &str) -> Option<&str> {
    let (why, _) = message.strip_prefix(MARKER)?.split_once('\n')?;
    Some(why.trim())
}

/// The task that another session gave with this message, without what Ocean wrote around
/// it. `None` for every other message.
pub fn task(message: &str) -> Option<&str> {
    let (attributes, rest) = message
        .strip_prefix("<session_message ")?
        .split_once(">\n")?;
    let (task, _) = rest.split_once("\n</session_message>")?;
    attributes.contains("kind=\"task\"").then_some(task)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wake_is_told_apart_from_what_a_person_wrote() {
        let wake = format!("{MARKER} Job 3 has ended.\n\nNobody wrote this.");
        assert_eq!(why(&wake), Some("Job 3 has ended."));
        for typed in ["go on", "", &format!("what is {MARKER}\n?")] {
            assert_eq!(why(typed), None, "{typed}");
        }
    }

    #[test]
    fn a_task_is_shown_without_what_ocean_wrote_around_it() {
        let block = |kind: &str| {
            let attributes = format!("id=\"1\" kind=\"{kind}\" session=\"2\"");
            format!(
                "<session_message {attributes}>\ncount\nall\n</session_message>\nThis is a task."
            )
        };
        assert_eq!(task(&block("task")), Some("count\nall"));
        for other in [&block("result"), "count", "<session_message kind=\"task\">"] {
            assert_eq!(task(other), None, "{other}");
        }
    }
}
