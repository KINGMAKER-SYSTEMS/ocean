//! Approval cards in the transcript: what a waiting one shows, which one ⌃Y, ⌃R
//! and ⌃N act on, and which of its rows have been on screen.

use std::{
    ops::Range,
    time::{Duration, Instant},
};

use ocean_core::{always_allow, CardLineKind, PermissionCard, PermissionId};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::chat::sanitize_line;
use crate::shell::theme::{self, g};

/// The card of a call that waits for an answer. Long lines are cut here, not by
/// the transcript's own wrapping, so every row keeps its bar and text in a value
/// cannot pass for another part of the screen. The answers have no bar.
pub(super) fn card_lines(
    tool: &str,
    does: &str,
    card: &PermissionCard,
    can_always_allow: bool,
    width: u16,
) -> Vec<Line<'static>> {
    let bar = Style::default().fg(theme::YELLOW);
    let text = Style::default().fg(theme::FG);
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!("  {} approval needed: ", g("⚠", "!")),
            bar.add_modifier(Modifier::BOLD),
        ),
        Span::styled(sanitize_line(tool), text.add_modifier(Modifier::BOLD)),
    ])];
    // The bar takes four cells, the indent of a cut line two.
    let room = usize::from(width).saturating_sub(6).max(1);
    let does = (sanitize_line(does), text);
    let details = card.lines.iter().map(|line| {
        let color = match line.kind {
            CardLineKind::Field => theme::FG,
            CardLineKind::Kept => theme::COMMENT,
            CardLineKind::Removed => theme::RED,
            CardLineKind::Added => theme::GREEN,
        };
        (line.text.clone(), text.fg(color))
    });
    for (line, style) in std::iter::once(does).chain(details) {
        for (index, piece) in cut(&line, room).into_iter().enumerate() {
            let indent = if index == 0 { "" } else { "  " };
            lines.push(Line::from(vec![
                Span::styled(format!("  {} ", g("▎", "|")), bar),
                Span::styled(format!("{indent}{piece}"), style),
            ]));
        }
    }

    let key = |letter, answer: &str| format!("{}{letter} {answer}", g("⌃", "^"));
    let mut answers = vec![key('Y', "Allow once")];
    if can_always_allow {
        answers.push(key('R', &always_allow(tool)));
    }
    answers.push(key('N', "Deny"));
    let one_row = answers.join(" · ");
    if UnicodeWidthStr::width(one_row.as_str()) <= room {
        answers = vec![one_row];
    }
    for piece in answers.iter().flat_map(|answer| cut(answer, room)) {
        lines.push(Line::styled(
            format!("    {piece}"),
            text.fg(theme::COMMENT),
        ));
    }
    lines
}

/// Cut a line into pieces of at most `width` cells.
pub(super) fn cut(line: &str, width: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut piece = String::new();
    let mut used = 0;
    for grapheme in line.graphemes(true) {
        let cells = UnicodeWidthStr::width(grapheme);
        if used > 0 && used + cells > width {
            pieces.push(std::mem::take(&mut piece));
            used = 0;
        }
        piece.push_str(grapheme);
        used += cells;
    }
    pieces.push(piece);
    pieces
}

/// Nobody reads a call faster than this. A key that is held down, or was meant
/// for something else, must not allow a call that has just come up.
const READING_TIME: Duration = Duration::from_secs(1);

/// A waiting card, as the last frame drew it.
struct Card {
    permission_id: PermissionId,
    can_always_allow: bool,
    /// Its rows in the wrapped transcript.
    rows: Range<usize>,
    /// Which of those rows have been on screen at this width.
    seen: Vec<bool>,
    width: u16,
    /// When it can have been read, once all of it has been on screen.
    read_at: Option<Instant>,
}

/// The waiting cards of the last frame. Empty when that frame did not show the
/// transcript, so nothing it hid can be answered.
#[derive(Default)]
pub(super) struct ApprovalCards {
    cards: Vec<Card>,
    /// The transcript rows that were on screen.
    on_screen: Range<usize>,
}

/// What the keys stand for: ⌃Y, ⌃R and ⌃N.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Choice {
    Allow,
    /// And every later call of the tool, until the run ends.
    AllowAll,
    Deny,
}

/// What a press of such a key does.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Press {
    Answer(PermissionId),
    /// Answer nothing yet and bring this transcript row into view.
    Show(usize),
    /// Answer nothing: nobody can have read the card yet.
    Wait,
    /// Answer nothing: a yes for the run does not count for this call.
    OnlyOnce,
}

impl ApprovalCards {
    /// Record a frame: each waiting card as `(id, can_always_allow, rows)`, and
    /// the transcript rows on screen.
    pub(super) fn drawn(
        &mut self,
        cards: impl Iterator<Item = (PermissionId, bool, Range<usize>)>,
        on_screen: Range<usize>,
        width: u16,
    ) {
        let mut before = std::mem::take(&mut self.cards);
        self.cards = cards
            .map(|(permission_id, can_always_allow, rows)| {
                let (mut seen, read_at) = before
                    .iter_mut()
                    .find(|card| card.permission_id == permission_id && card.width == width)
                    .map(|card| (std::mem::take(&mut card.seen), card.read_at))
                    .unwrap_or_default();
                seen.resize(rows.len(), false);
                for (row, seen) in rows.clone().zip(&mut seen) {
                    *seen |= on_screen.contains(&row);
                }
                let all_seen = seen.iter().all(|seen| *seen);
                Card {
                    permission_id,
                    can_always_allow,
                    rows,
                    seen,
                    width,
                    read_at: read_at.or_else(|| all_seen.then(|| Instant::now() + READING_TIME)),
                }
            })
            .collect();
        self.on_screen = on_screen;
    }

    /// The card the keys act on: the first one on screen. A card whose heading
    /// has scrolled away counts only when no other is in view.
    fn current(&self) -> Option<usize> {
        let mut in_view = (0..self.cards.len()).filter(|&index| {
            let rows = &self.cards[index].rows;
            rows.start < self.on_screen.end && self.on_screen.start < rows.end
        });
        let first = in_view.next()?;
        if self.cards[first].rows.start < self.on_screen.start {
            return Some(in_view.next().unwrap_or(first));
        }
        Some(first)
    }

    /// Only a card the person can see is answered. It is allowed only after all of
    /// it has been on screen for `READING_TIME`; a press before that starts the
    /// time again, so a held key never allows it. `waiting` are the cards still
    /// open now: the last frame can show one that has since settled.
    pub(super) fn press(&mut self, waiting: &[PermissionId], choice: Choice) -> Press {
        let current = self
            .current()
            .filter(|&index| waiting.contains(&self.cards[index].permission_id));
        let Some(current) = current else {
            // A card that no frame has drawn is at the end of the transcript.
            let mut open = self.cards.iter();
            let first = open.find(|card| waiting.contains(&card.permission_id));
            return Press::Show(first.map_or(usize::MAX, |card| card.rows.start));
        };
        let card = &mut self.cards[current];
        if choice == Choice::AllowAll && !card.can_always_allow {
            return Press::OnlyOnce;
        }
        if choice != Choice::Deny {
            if let Some(unseen) = card.seen.iter().position(|seen| !seen) {
                return Press::Show(card.rows.start + unseen);
            }
            let now = Instant::now();
            if card.read_at.is_some_and(|read_at| now < read_at) {
                card.read_at = Some(now + READING_TIME);
                return Press::Wait;
            }
        }
        Press::Answer(card.permission_id)
    }

    #[cfg(test)]
    pub(super) fn reading_time_passes(&mut self) {
        for card in &mut self.cards {
            card.read_at = card.read_at.map(|read_at| read_at - READING_TIME);
        }
    }

    /// The row on screen that names the card the keys act on, when several wait.
    pub(super) fn marked_row(&self) -> Option<usize> {
        let current = self.current().filter(|_| self.cards.len() > 1)?;
        let rows = &self.cards[current].rows;
        rows.start.checked_sub(self.on_screen.start)
    }

    /// The sign that a waiting card is not wholly on screen.
    pub(super) fn out_of_view(&self) -> Option<String> {
        let rows = &self.cards.get(self.current().unwrap_or(0))?.rows;
        let above = self.on_screen.start.min(rows.end);
        let above = above.saturating_sub(rows.start);
        let below = self.on_screen.end.max(rows.start);
        let below = rows.end.saturating_sub(below);
        let lines = |count| format!("{count} more line{}", if count == 1 { "" } else { "s" });
        match (above, below) {
            (0, 0) => None,
            (_, 0) => Some(format!("approval: {} above", lines(above))),
            (0, _) => Some(format!("approval: {} below", lines(below))),
            _ => Some(format!("approval: {} above, {below} below", lines(above))),
        }
    }
}

#[cfg(test)]
mod tests {
    use ocean_core::CardLine;
    use ratatui::widgets::{Paragraph, Wrap};

    use super::*;

    /// A row the transcript wrapped again would start without a bar, and could
    /// then show anything.
    #[test]
    fn every_row_of_a_card_starts_with_its_bar_and_fits() {
        let details = [
            "path: 日本語 ❤️❤️❤️ 🇯🇵 e\u{301} ".repeat(9),
            "x".repeat(300),
            String::new(),
        ];
        let card = PermissionCard {
            title: None,
            lines: details
                .map(|text| CardLine {
                    kind: CardLineKind::Field,
                    text,
                })
                .into(),
        };
        for width in 8..90 {
            let lines = card_lines("land_pr", "why", &card, true, width);
            let answers = lines
                .iter()
                .position(|line| line.to_string().contains("⌃Y"))
                .unwrap();
            for (row, line) in lines.iter().enumerate().skip(1) {
                let start = if row < answers { "  ▎ " } else { "    " };
                assert!(line.to_string().starts_with(start), "{line}");
                let rows = Paragraph::new(line.clone())
                    .wrap(Wrap { trim: false })
                    .line_count(width);
                assert_eq!(rows, 1, "at {width}: {line}");
            }
        }
    }
}
