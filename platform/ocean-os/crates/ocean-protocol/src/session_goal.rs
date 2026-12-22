//! The session goal as it travels in a user message: one framed block right
//! after the surface flag, `[TUI] {HEADER}{body}{FOOTER}{the user's words}`.
//!
//! ocean-agent writes the block. Code that shortens or measures older messages
//! finds it here, so the frame has one definition.

use crate::types::{Content, Message};

pub const HEADER: &str = "[session goal]\n";
pub const FOOTER: &str = "\n[end session goal]\n\n";
/// Starts the line that carries an active goal. A block without it says that
/// the goal ended.
pub const ACTIVE_LINE: &str = "\nGoal: ";

/// Split a user message around its goal block: what comes before it, the block
/// with its frame, and the rest. `None` when no block follows the surface flag;
/// the same words anywhere else are the user's own.
pub fn split(text: &str) -> Option<(&str, &str, &str)> {
    let start = text.find(HEADER)?;
    let flag = text[..start].rsplit('\n').next()?;
    let flag = flag.strip_prefix('[')?.strip_suffix("] ")?;
    if flag.contains([' ', ']']) {
        return None;
    }
    let end = start + text[start..].find(FOOTER)? + FOOTER.len();
    Some((&text[..start], &text[start..end], &text[end..]))
}

/// The newest goal block in `messages` and the index of its message.
pub fn newest(messages: &[Message]) -> Option<(usize, &str)> {
    messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| {
            let Message::User { content, .. } = message else {
                return None;
            };
            let (_, block, _) = content
                .iter()
                .filter_map(Content::as_text)
                .find_map(split)?;
            Some((index, block))
        })
}

/// Whether `block` calls its goal active.
pub fn is_active(block: &str) -> bool {
    block.contains(ACTIVE_LINE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_block_right_after_the_surface_flag_is_one() {
        let block = format!("{HEADER}Keep at it.{ACTIVE_LINE}\"ship it\"{FOOTER}");
        for before in ["[TUI] ", "[?] ", "[surface switch: x]\n[WEB] "] {
            let text = format!("{before}{block}do\n\nthis");
            assert_eq!(split(&text), Some((before, block.as_str(), "do\n\nthis")));
        }
        for text in [
            block.clone(),
            format!("[TUI] what does this mean? {block}"),
            format!("[TUI] see [x] {block}"),
            format!("[TUI] {HEADER}never closed"),
            "[TUI] hello".into(),
        ] {
            assert_eq!(split(&text), None, "{text}");
        }
    }

    #[test]
    fn the_newest_block_wins() {
        let active = format!("{HEADER}Keep at it.{ACTIVE_LINE}\"ship it\"{FOOTER}");
        let ended = format!("{HEADER}It ended.{FOOTER}");
        let mut messages = vec![
            Message::user_text(format!("[TUI] {active}one")),
            Message::user_text("[TUI] two"),
        ];
        assert_eq!(newest(&messages), Some((0, active.as_str())));
        assert!(is_active(&active) && !is_active(&ended));
        messages.push(Message::user_text(format!("[TUI] {ended}three")));
        assert_eq!(newest(&messages), Some((2, ended.as_str())));
        assert_eq!(newest(&messages[1..2]), None);
    }
}
