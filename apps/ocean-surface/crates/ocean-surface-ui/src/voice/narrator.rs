//! Picks what to say while a reply is still being written.
//!
//! Each finished sentence is handed out once, as soon as more text follows it.
//! Only the text after the last tool call counts, so a "let me check" before a
//! tool is not read out. Pure: [`crate::tts`] does the speaking.

use crate::daemon::TURN_ERROR_BLOCK;
use crate::model::{Block, Role, Turn};
use crate::speech::{speakable, REST_ON_SCREEN, SPEAKABLE_MAX_CHARS};

/// Said when a turn fails, after any text that came before the failure.
pub const FAILURE_LINE: &str = "Sorry, that didn't go through.";
/// Said once when a spoken request has no first sentence after this long.
pub const WORKING_LINE: &str = "Working on it.";
pub const WORKING_AFTER_MS: u32 = 4_000;

/// A shorter sentence is said together with the next one.
const MIN_CHARS: usize = 20;
/// These end in a full stop without ending a sentence.
const SHORT_FORMS: &[&str] = &[
    "mr.", "mrs.", "ms.", "dr.", "st.", "vs.", "etc.", "e.g.", "i.e.", "no.", "approx.",
];

/// What to do after looking at a turn.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Speech {
    /// A tool call came after what was handed out: drop lines still waiting.
    pub drop_waiting: bool,
    /// New lines to say, in order.
    pub lines: Vec<String>,
}

/// The reply to the last message, if there is one. An older reply has been read, or
/// it is from before the chat was opened.
pub fn last_reply(turns: &[Turn]) -> Option<&Turn> {
    turns.last().filter(|turn| turn.role == Role::Assistant)
}

/// How far the reading of one turn has come.
#[derive(Debug, Default)]
pub struct Narrator {
    turn: Option<String>,
    tools: usize,
    /// Bytes handled of the text after the last tool call.
    done: usize,
    /// Characters handed out of that text.
    spoken: usize,
    said_any: bool,
    /// The spoken limit is reached.
    full: bool,
    ended: bool,
}

impl Narrator {
    /// Look at `turn` as it is now. `ended` hands out the unfinished tail too,
    /// and closes the turn: looking at it again says nothing.
    pub fn follow(&mut self, turn: &Turn, ended: bool) -> Speech {
        if turn.turn_id.is_none() {
            return Speech::default();
        }
        if self.turn != turn.turn_id {
            *self = Self {
                turn: turn.turn_id.clone(),
                ..Self::default()
            };
        }
        if self.ended {
            return Speech::default();
        }
        self.ended = ended;

        // The error block is written as a tool call, but it is not one.
        let failed = |block: &Block| matches!(block, Block::ToolCall { name, .. } if name == TURN_ERROR_BLOCK);
        let is_tool = |block: &Block| matches!(block, Block::ToolCall { .. }) && !failed(block);
        let text_of = |blocks: &[Block]| -> String {
            let text = blocks.iter().filter_map(|block| match block {
                Block::Text(text) => Some(text.as_str()),
                _ => None,
            });
            text.collect()
        };
        let tools = turn.blocks.iter().filter(|block| is_tool(block)).count();
        let after_tools = turn.blocks.iter().rposition(is_tool).map_or(0, |at| at + 1);
        let mut text = text_of(&turn.blocks[after_tools..]);

        let mut speech = Speech::default();
        if tools != self.tools {
            speech.drop_waiting = true;
            (self.tools, self.done, self.spoken, self.full) = (tools, 0, 0, false);
        }
        // The turn stopped at a tool call and nothing was said yet: say what
        // came before it instead of staying silent.
        if ended && !self.said_any && text.trim().is_empty() {
            text = text_of(&turn.blocks);
        }
        while let Some(length) = next_cut(text.get(self.done..).unwrap_or_default(), ended) {
            let line = speakable(&text[self.done..self.done + length]);
            self.done += length;
            if !line.is_empty() && !self.full {
                speech.lines.push(self.within_limit(line));
            }
        }
        if ended && turn.blocks.iter().any(failed) {
            speech.lines.push(FAILURE_LINE.to_owned());
        }
        self.said_any |= !speech.lines.is_empty();
        speech
    }

    fn within_limit(&mut self, line: String) -> String {
        let length = line.chars().count();
        if self.spoken + length > SPEAKABLE_MAX_CHARS {
            self.full = true;
            return REST_ON_SCREEN.to_owned();
        }
        self.spoken += length;
        self.full = line.ends_with(REST_ON_SCREEN);
        line
    }
}

/// Where the next piece to say ends in `rest`: after whole sentences, or after
/// a line. `None` waits for more text. Never inside a code block or a table.
fn next_cut(rest: &str, ended: bool) -> Option<usize> {
    let good = |cut: usize, in_table: bool| {
        let next = rest[cut..].trim_start().chars().next();
        rest[..cut].trim().chars().count() >= MIN_CHARS
            && next.is_some_and(|next| !(in_table && next == '|'))
    };
    let (mut at, mut in_code) = (0, false);
    for line in rest.split_inclusive('\n') {
        let start = at;
        at += line.len();
        let text = line.trim();
        if text.starts_with("```") || text.starts_with("~~~") {
            in_code = !in_code;
        }
        if in_code || text.is_empty() {
            continue;
        }
        let in_table = text.starts_with('|');
        if !in_table {
            // Every word that is followed by a space, with where it ends.
            let mut word_start = 0;
            for (space, _) in line.match_indices(char::is_whitespace) {
                let word = &line[word_start..space];
                word_start = space;
                if ends_sentence(word.trim_start()) && good(start + space, false) {
                    return Some(start + space);
                }
            }
        }
        if line.ends_with('\n') && good(at, in_table) {
            return Some(at);
        }
    }
    (ended && !rest.trim().is_empty()).then_some(rest.len())
}

fn ends_sentence(word: &str) -> bool {
    let word = word.trim_end_matches(['"', '\'', '”', '’', ')', ']', '*', '_', '`']);
    if word.ends_with(['!', '?']) {
        return true;
    }
    let plain = word
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    let Some(stem) = plain.strip_suffix('.') else {
        return false;
    };
    // "3." may start a list item and "J." may be an initial.
    !SHORT_FORMS.contains(&plain.as_str())
        && !stem.chars().all(|c| c.is_ascii_digit())
        && stem.chars().count() > 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ToolStatus;

    fn text(text: &str) -> Block {
        Block::Text(text.into())
    }

    fn tool(name: &str) -> Block {
        Block::ToolCall {
            call_id: "c1".into(),
            name: name.into(),
            args_preview: String::new(),
            output: "exit 1".into(),
            status: ToolStatus::Err,
            expanded: false,
            live: None,
        }
    }

    fn turn(id: &str, blocks: Vec<Block>) -> Turn {
        let mut turn = Turn::assistant(id.into());
        turn.blocks = blocks;
        turn
    }

    /// What is said for a finished turn that was never looked at before.
    fn whole(blocks: Vec<Block>) -> Vec<String> {
        Narrator::default().follow(&turn("t1", blocks), true).lines
    }

    #[test]
    fn a_sentence_is_said_once_more_text_follows_it() {
        let mut narrator = Narrator::default();
        let mut look = |so_far: &str, ended| {
            let turn = turn("t1", vec![text(so_far)]);
            narrator.follow(&turn, ended).lines
        };
        assert!(look("Here is the first", false).is_empty());
        assert!(look("Here is the first one.", false).is_empty());
        assert!(look("Here is the first one. ", false).is_empty());
        let first = "Here is the first one. And";
        assert_eq!(look(first, false), ["Here is the first one."]);
        assert!(look(first, false).is_empty());
        let all = "Here is the first one. And the last";
        assert_eq!(look(all, true), ["And the last"]);
        // A redraw after the end says nothing.
        assert!(look(all, true).is_empty());
        assert!(look(all, false).is_empty());
    }

    #[test]
    fn text_is_cut_only_where_a_sentence_ends() {
        for (written, said) in [
            (
                "Ask Dr. J. Smith, e.g. about version 3.5 today. Then go on.",
                &["Ask Dr. J. Smith, e.g. about version 3.5 today.", "Then go on."][..],
            ),
            ("Yes. No. Sure. It is all done now.", &["Yes. No. Sure. It is all done now."]),
            (
                "He said \"that is really fine.\" Then he left us.",
                &["He said \"that is really fine.\"", "Then he left us."],
            ),
            (
                "## What I found today\n\n1. The first of the things\n2. The second of the things",
                &["What I found today.", "The first of the things.", "The second of the things."],
            ),
            (
                "Run this to see all of it:\n```sh\nls. Then more. And more of it.\n```\nIt lists the files.",
                &["Run this to see all of it:", "I put the code on screen.", "It lists the files."],
            ),
            (
                "Here are the prices now:\n| a. b | c |\n|---|---|\n| 1 | 2 |\nThat is all of them.",
                &["Here are the prices now:", "I put the table on screen.", "That is all of them."],
            ),
            ("  \n ", &[]),
        ] {
            assert_eq!(whole(vec![text(written)]), said, "{written:?}");
            // One character at a time gives the same lines.
            let (mut narrator, mut lines) = (Narrator::default(), Vec::new());
            for (end, _) in written.char_indices().skip(1) {
                let part = turn("t1", vec![text(&written[..end])]);
                lines.extend(narrator.follow(&part, false).lines);
            }
            let all = turn("t1", vec![text(written)]);
            lines.extend(narrator.follow(&all, true).lines);
            assert_eq!(lines, said, "bit by bit: {written:?}");
        }
    }

    #[test]
    fn talk_before_a_tool_call_is_left_out() {
        let mut narrator = Narrator::default();
        let before = text("Let me look that up for you.");
        let look = turn("t1", vec![before.clone()]);
        assert_eq!(narrator.follow(&look, false), Speech::default());
        let calling = turn("t1", vec![before.clone(), tool("bash")]);
        let speech = narrator.follow(&calling, false);
        assert!(speech.drop_waiting && speech.lines.is_empty());
        let answer = text("It is raining in Prague.");
        let done = turn("t1", vec![before.clone(), tool("bash"), answer]);
        let speech = narrator.follow(&done, true);
        assert!(!speech.drop_waiting);
        assert_eq!(speech.lines, ["It is raining in Prague."]);
        // With no answer after the tool, that talk is all there is to say.
        assert_eq!(
            whole(vec![before, tool("bash")]),
            ["Let me look that up for you."]
        );
    }

    #[test]
    fn a_failed_turn_ends_with_the_failure_line() {
        // Busy local model, hung model, connect error: only the error block. A
        // hands-free user must hear that it failed.
        let error = || tool(TURN_ERROR_BLOCK);
        assert_eq!(whole(vec![error()]), [FAILURE_LINE]);
        assert_eq!(
            whole(vec![text("Here is part"), error()]),
            ["Here is part", FAILURE_LINE]
        );
        // An ordinary failed tool is part of a working turn, and a turn the
        // user cancelled has no error block.
        assert!(whole(vec![tool("bash")]).is_empty());
        let thinking = Block::Thinking {
            content: "hmm".into(),
            expanded: false,
        };
        assert!(whole(vec![thinking]).is_empty());
        let nameless = Turn::user("hi");
        let speech = Narrator::default().follow(&nameless, true);
        assert_eq!(speech, Speech::default());
    }

    #[test]
    fn an_older_reply_is_not_the_reply() {
        let mut turns = vec![Turn::user("hi"), turn("t1", vec![text("Hello.")])];
        let reply = last_reply(&turns).unwrap();
        assert_eq!(reply.turn_id.as_deref(), Some("t1"));
        // This one has not been sent, or its chat could not be loaded.
        turns.push(Turn::user("and now?"));
        assert!(last_reply(&turns).is_none());
    }

    #[test]
    fn a_long_reply_says_once_that_the_rest_is_on_screen() {
        for sentence in ["This one is a whole sentence. ", "and it never ends "] {
            let lines = whole(vec![text(&sentence.repeat(200))]);
            let said = lines.join(" ");
            let limit = SPEAKABLE_MAX_CHARS + REST_ON_SCREEN.len() + lines.len();
            assert!(said.chars().count() <= limit);
            assert_eq!(said.matches(REST_ON_SCREEN).count(), 1);
            assert!(said.ends_with(REST_ON_SCREEN));
        }
    }
}
