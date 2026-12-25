//! The message with which Ocean goes on with a chat by itself, because something
//! that the chat waited for has ended. Nobody typed it. The web app compiles this
//! file as well, so that every screen tells it apart in the same way.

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
}
