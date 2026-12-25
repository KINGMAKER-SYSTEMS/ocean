//! What stands above the text of a tab: why it was not saved, and the question what
//! to do with a file that somebody else changed.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::Line,
    widgets::{Paragraph, Wrap},
    Frame,
};

use super::EditorComponent;
use crate::shell::{
    app::card::Attention,
    components::chat::{diff_line, sanitize_line},
    editor::{Conflict, EditorTab},
    panel, theme,
};

impl EditorComponent {
    /// The question in the tab on the screen. Until it is answered, all keys are for it.
    pub(in crate::shell) fn question(&mut self) -> Option<&mut Attention> {
        let conflict = self.tab()?.conflict.as_mut()?;
        Some(&mut conflict.attention)
    }

    pub(super) fn answer(&mut self, key: &KeyEvent) {
        let page = self.last_body_h.max(1);
        let hl = &self.hl;
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let Some(conflict) = &mut tab.conflict else {
            return;
        };
        let letter = match key.code {
            KeyCode::Esc => {
                tab.conflict = None;
                return;
            }
            KeyCode::Up => return scroll(conflict, -1),
            KeyCode::Down => return scroll(conflict, 1),
            KeyCode::PageUp => return scroll(conflict, -page.cast_signed()),
            KeyCode::PageDown => return scroll(conflict, page.cast_signed()),
            _ if !conflict.attention.counts(key) => return,
            KeyCode::Char(letter) => letter.to_ascii_lowercase(),
            _ => return,
        };
        match letter {
            'k' => tab.keep_mine(),
            'd' if !conflict.gone() => tab.show_both(),
            'r' if !conflict.gone() => {
                tab.reload(hl);
                self.text_is_new();
            }
            _ => {}
        }
    }
}

pub(super) fn scroll(conflict: &mut Conflict, by: isize) {
    conflict.scroll = conflict.scroll.saturating_add_signed(by);
}

/// Draws what there is to say, and returns what is left for the text.
pub(super) fn draw(frame: &mut Frame, body: Rect, tab: &mut EditorTab) -> Rect {
    let (words, color): (_, Color) = match (&tab.conflict, &tab.problem) {
        (Some(conflict), _) => (question(conflict), theme::YELLOW),
        (None, Some(problem)) => (vec![sanitize_line(problem).into()], theme::RED),
        (None, None) => return body,
    };
    let words = Paragraph::new(words)
        .style(Style::default().fg(color).bg(theme::SLATE))
        .wrap(Wrap { trim: false });
    let rows = words.line_count(body.width);
    let height = body.height.min(rows.try_into().unwrap_or(u16::MAX));
    frame.render_widget(words, Rect { height, ..body });
    if let Some(conflict) = &mut tab.conflict {
        conflict.attention.shown = rows <= usize::from(body.height);
    }
    Rect::new(body.x, body.y + height, body.width, body.height - height)
}

fn question(conflict: &Conflict) -> Vec<Line<'static>> {
    let (what, keys) = match (conflict.gone(), &conflict.both) {
        (true, _) => ("removed", "(k) keep mine  (esc) back"),
        (_, None) => (
            "changed",
            "(r) reload  (k) keep mine  (d) show both  (esc) back",
        ),
        (_, Some(_)) => (
            "changed",
            "(r) reload  (k) keep mine  (d) hide the changes  (esc) back",
        ),
    };
    let keys = match conflict.attention.hurried() {
        true => "One moment, then press the key again.",
        false => keys,
    };
    let what = format!("Not saved: an agent or another program {what} this file.");
    vec![what.into(), keys.into()]
}

/// Draws what saving would change in the file, if the person asked for that.
pub(super) fn draw_both(frame: &mut Frame, area: Rect, body: Rect, tab: &mut EditorTab) -> bool {
    let Some(conflict) = &mut tab.conflict else {
        return false;
    };
    let Some(rows) = &conflict.both else {
        return false;
    };
    let lines: Vec<Line> = rows.iter().map(|row| diff_line(row, usize::MAX)).collect();
    let text = Paragraph::new(lines)
        .style(Style::default().bg(theme::BG))
        .wrap(Wrap { trim: false });
    let last = text.line_count(body.width);
    let last = last.saturating_sub(body.height.into());
    conflict.scroll = conflict.scroll.min(last).min(u16::MAX.into());
    frame.render_widget(text.scroll((conflict.scroll as u16, 0)), body);
    panel::footer(frame, area, " - on the disk  + yours · ↑↓ scroll");
    true
}

#[cfg(test)]
mod tests;
