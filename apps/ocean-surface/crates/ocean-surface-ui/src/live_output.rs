//! What a running tool call prints, put together from `tool_call_chunk` frames.
//! The same rules as `ocean_agent_sdk::live_output` in the daemon's workspace.

use serde::{Deserialize, Serialize};

/// How much of the output stays.
const KEPT: usize = 16 * 1024;

/// What there is to show of a running call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveCall {
    /// Unix time, if the daemon said it.
    pub started_at_ms: Option<u64>,
    text: String,
    /// Where `text` ends in everything that the call has sent.
    end: u64,
}

impl LiveCall {
    pub fn new(started_at_ms: Option<u64>) -> Self {
        Self {
            started_at_ms,
            ..Self::default()
        }
    }

    /// Take in one piece. One that does not start where the text ends replaces it:
    /// something was missed.
    pub fn add(&mut self, offset: Option<u64>, chunk: &str) {
        let offset = offset.unwrap_or(self.end);
        if offset != self.end {
            self.text.clear();
        }
        self.end = offset + chunk.len() as u64;
        self.text.push_str(chunk);
        if let Some(start) = self.text.len().checked_sub(KEPT).filter(|start| *start > 0) {
            let rest = &self.text.as_bytes()[start - 1..start + KEPT / 2];
            let line = rest.iter().position(|byte| *byte == b'\n');
            let start = line.map_or(start, |line| start + line);
            let start = (start..).find(|at| self.text.is_char_boundary(*at));
            self.text.drain(..start.unwrap_or(0));
        }
    }

    /// The lines as a terminal shows them. A progress bar goes back to the start of
    /// its line with `\r` and writes over it.
    pub fn lines(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.text.lines().map(|line| {
            let line = line.trim_end_matches('\r');
            line.rsplit('\r').next().unwrap_or(line)
        })
    }

    /// All `lines` as one text.
    pub fn shown(&self) -> String {
        self.lines().collect::<Vec<_>>().join("\n")
    }

    /// The last line that shows something.
    pub fn last_line(&self) -> Option<&str> {
        self.lines().rev().find(|line| !line.trim().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piece_is_added_at_the_end_and_replaces_the_text_anywhere_else() {
        let mut call = LiveCall::default();
        call.add(Some(0), "one\n");
        call.add(Some(4), "é\n");
        call.add(Some(7), "three\n");
        assert_eq!(call.shown(), "one\né\nthree");
        call.add(Some(100), "after a gap\n");
        assert_eq!(call.shown(), "after a gap");
    }

    #[test]
    fn only_the_newest_text_stays() {
        let mut call = LiveCall::default();
        for _ in 0..100 {
            call.add(None, &"0123456789\n".repeat(100));
        }
        assert!((KEPT - 11..=KEPT).contains(&call.text.len()));
        assert!(call.lines().all(|line| line == "0123456789"));

        let mut call = LiveCall::default();
        call.add(None, &"é".repeat(KEPT));
        call.add(None, "!");
        assert!((KEPT - 2..=KEPT).contains(&call.text.len()));
        assert!(call.text.ends_with("éé!"));
    }

    #[test]
    fn a_progress_bar_shows_its_last_state() {
        let mut call = LiveCall::default();
        call.add(None, "start\r\n10%\r20%\r\n\n");
        assert_eq!(call.shown(), "start\n20%\n");
        assert_eq!(call.last_line(), Some("20%"));
    }
}
