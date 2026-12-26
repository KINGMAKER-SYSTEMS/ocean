//! Shapes rows for one request. The saved rows stay whole.

use ocean_protocol::{Content, Message, StopReason};

/// An answer that ran into its output limit is shortened from this length on.
const CUT_OFF_CHARS: usize = 64_000;
/// How much of its start, and of its end, is still sent.
const KEPT_CHARS: usize = 8_000;

/// The rows of a chat as the provider gets them.
pub(crate) fn shape(messages: &mut [Message]) {
    shape_for_turn(messages, messages.len());
}

/// The same for the agent loop, which counts the rounds of the turn that began at row
/// `turn_start` by its native runs, and tells models of those itself.
pub(crate) fn shape_for_turn(messages: &mut [Message], turn_start: usize) {
    shorten_cut_off_answers(messages);
    ocean_protocol::native_run::tell_models(&mut messages[..turn_start]);
}

/// Sends only the two ends of a very long answer that ran into its output limit:
/// a model that got there was mostly repeating itself. The result depends only
/// on the row, so every later request holds the same bytes.
fn shorten_cut_off_answers(messages: &mut [Message]) {
    for message in messages {
        let Message::Assistant(answer) = message else {
            continue;
        };
        let calls_tool = answer
            .content
            .iter()
            .any(|part| matches!(part, Content::ToolCall { .. }));
        if answer.stop_reason != StopReason::Length || calls_tool {
            continue;
        }
        let text: String = answer.content.iter().filter_map(Content::as_text).collect();
        let total = text.chars().count();
        if total <= CUT_OFF_CHARS {
            continue;
        }
        let start: String = text.chars().take(KEPT_CHARS).collect();
        let end: String = text.chars().skip(total - KEPT_CHARS).collect();
        let left_out = total - 2 * KEPT_CHARS;
        answer.content.retain(|part| part.as_text().is_none());
        answer.content.push(Content::text(format!(
            "{start}\n\n[Ocean left out {left_out} characters of an answer that ran into its \
             limit. They are still saved.]\n\n{end}"
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::AssistantMessage;

    fn answer(stop_reason: StopReason, content: Vec<Content>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            api: "test".into(),
            provider: "test".into(),
            model: "test".into(),
            usage: Default::default(),
            stop_reason,
            error_message: None,
            native_run: None,
            timestamp: 0,
        })
    }

    #[test]
    fn only_the_middle_of_a_long_cut_off_answer_is_left_out() {
        let thinking = Content::Thinking {
            thinking: "t".into(),
            thinking_signature: Some("signed".into()),
        };
        let long = format!(
            "{}{}{}",
            "ä".repeat(8_000),
            "m".repeat(48_001),
            "ö".repeat(8_000)
        );
        let mut rows = [answer(
            StopReason::Length,
            vec![thinking.clone(), Content::text(&long)],
        )];
        shorten_cut_off_answers(&mut rows);
        let sent = format!(
            "{}\n\n[Ocean left out 48001 characters of an answer that ran into its limit. They \
             are still saved.]\n\n{}",
            "ä".repeat(8_000),
            "ö".repeat(8_000)
        );
        let Message::Assistant(row) = &rows[0] else {
            unreachable!()
        };
        assert_eq!(row.content, [thinking, Content::text(sent)]);
    }

    #[test]
    fn other_answers_are_sent_whole() {
        let long = || Content::text("x".repeat(64_001));
        let call = Content::ToolCall {
            id: "call".into(),
            name: "read".into(),
            arguments: Default::default(),
            thought_signature: None,
        };
        let mut rows = [
            Message::user_text("x".repeat(64_001)),
            answer(StopReason::Stop, vec![long()]),
            answer(StopReason::Length, vec![long(), call]),
            answer(StopReason::Length, vec![Content::text("x".repeat(64_000))]),
        ];
        let before = serde_json::to_value(&rows).unwrap();
        shorten_cut_off_answers(&mut rows);
        assert_eq!(serde_json::to_value(&rows).unwrap(), before);
    }
}
