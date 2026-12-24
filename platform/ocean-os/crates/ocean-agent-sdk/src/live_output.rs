//! The live output of a running tool call, as every reader keeps it.

/// The newest output of one running tool call, put together from the pieces of
/// [`AgentTurnEvent::ToolCallChunk`](crate::AgentTurnEvent::ToolCallChunk).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveOutput {
    text: String,
    /// Where `text` ends in everything that the call has sent.
    end: u64,
}

impl LiveOutput {
    /// Take in one piece, and keep at most `keep` bytes. A piece that does not
    /// start where the text ends replaces it: something was missed.
    pub fn add(&mut self, offset: Option<u64>, chunk: &str, keep: usize) {
        let offset = offset.unwrap_or(self.end);
        if offset != self.end {
            self.text.clear();
        }
        self.end = offset + chunk.len() as u64;
        self.text.push_str(chunk);
        let old = self.text.len() - newest(&self.text, keep).len();
        self.text.drain(..old);
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Where the kept text starts in everything that the call has sent.
    pub fn offset(&self) -> u64 {
        self.end - self.text.len() as u64
    }

    /// The lines as a terminal shows them. A progress bar goes back to the start of
    /// its line with `\r` and writes over it.
    pub fn lines(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.text.lines().map(|line| {
            let line = line.trim_end_matches('\r');
            line.rsplit('\r').next().unwrap_or(line)
        })
    }

    /// The last line that shows something.
    pub fn last_line(&self) -> Option<&str> {
        self.lines().rev().find(|line| !line.trim().is_empty())
    }
}

/// The end of `text`, at most `keep` bytes. Starts at a line break, unless that
/// would hide more than half of it because its lines are long.
pub fn newest(text: &str, keep: usize) -> &str {
    let Some(start) = text.len().checked_sub(keep).filter(|start| *start > 0) else {
        return text;
    };
    let after_line_break = |at: &usize| text.as_bytes()[at - 1] == b'\n';
    let start = (start..=start + keep / 2)
        .find(after_line_break)
        .or_else(|| (start..=text.len()).find(|at| text.is_char_boundary(*at)));
    &text[start.unwrap_or(text.len())..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piece_is_added_at_the_end_and_replaces_the_text_anywhere_else() {
        let mut live = LiveOutput::default();
        live.add(Some(0), "one\n", 100);
        live.add(Some(4), "two\n", 100);
        live.add(None, "three\n", 100);
        assert_eq!((live.text(), live.offset()), ("one\ntwo\nthree\n", 0));

        live.add(Some(50), "later\n", 100);
        assert_eq!((live.text(), live.offset()), ("later\n", 50));
        // What a reader gets that joins again overlaps with what it has.
        live.add(Some(40), "all\nlater\n", 100);
        assert_eq!((live.text(), live.offset()), ("all\nlater\n", 40));
    }

    #[test]
    fn only_the_newest_text_stays() {
        let mut live = LiveOutput::default();
        for number in 0..1000 {
            let offset = live.offset() + live.text().len() as u64;
            live.add(Some(offset), &format!("line {number}\n"), 30);
        }
        assert_eq!(live.text(), "line 997\nline 998\nline 999\n");
        assert_eq!(live.offset() + 27, 8890);
    }

    #[test]
    fn the_newest_text_starts_at_a_line_break_or_a_character() {
        assert_eq!(newest("one\ntwo\n", 8), "one\ntwo\n");
        assert_eq!(newest("one\ntwo\n", 6), "two\n");
        assert_eq!(newest("ééééé", 5), "éé");
        // The only line break would leave next to nothing.
        assert_eq!(newest("0123456789\n", 8), "3456789\n");
        assert_eq!(newest("one", 0), "");
    }

    #[test]
    fn a_progress_bar_shows_its_last_state() {
        let mut live = LiveOutput::default();
        live.add(None, "start\r\n10%\r20%\r30%\r", 100);
        assert_eq!(live.lines().collect::<Vec<_>>(), ["start", "30%"]);
        assert_eq!(live.last_line(), Some("30%"));
        live.add(None, "\n\n", 100);
        assert_eq!(live.last_line(), Some("30%"));
        assert_eq!(LiveOutput::default().last_line(), None);
    }
}
