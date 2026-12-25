//! The line that takes the place of the composer after ⌃N: a sentence for the
//! agent, or none. Whatever is typed stays out of the draft of the next message.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ocean_core::{PermissionDecision, PermissionId};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};

use super::{
    approval::cut,
    chat::{paste_text, sanitize_line},
};
use crate::shell::theme::{self, g};

pub(super) struct Denial {
    pub(super) permission_id: PermissionId,
    tool: String,
    reason: String,
}

/// What a key came to.
pub(super) enum Typed {
    More,
    /// The question goes on waiting.
    Back,
    No(PermissionDecision),
}

impl Denial {
    pub(super) fn new(permission_id: PermissionId, tool: &str) -> Self {
        Self {
            permission_id,
            tool: sanitize_line(tool),
            reason: String::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.reason.is_empty()
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Typed {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return Typed::Back,
            KeyCode::Enter => return self.no(),
            KeyCode::Char('n') if control => return self.no(),
            KeyCode::Char('u') if control => self.reason.clear(),
            KeyCode::Char('w') if control => {
                let kept = self.reason.trim_end();
                let word = kept.rfind(' ').map_or(0, |space| space + 1);
                self.reason.truncate(word);
            }
            KeyCode::Backspace => drop(self.reason.pop()),
            KeyCode::Char(letter) if !control => self.reason.push(letter),
            _ => {}
        }
        Typed::More
    }

    fn no(&self) -> Typed {
        let reason = self.reason.trim();
        Typed::No(PermissionDecision::Deny {
            reason: (!reason.is_empty()).then(|| reason.to_owned()),
        })
    }

    pub(super) fn paste(&mut self, text: &str) {
        self.reason.push_str(&paste_text(text).replace('\n', " "));
    }

    /// What it says, and what was typed. `waits` is whether the question is still
    /// open.
    fn lines(&self, width: u16, waits: bool) -> [Vec<String>; 2] {
        let tool = &self.tool;
        let head = if waits {
            format!("Deny {tool}: tell the agent why, or nothing · enter deny · esc back")
        } else {
            format!("{tool} was answered already, so this is not sent · esc close")
        };
        let typed = format!("{}{}", self.reason, g("▏", "_"));
        let room = usize::from(width.saturating_sub(2)).max(1);
        [head, typed].map(|text| cut(&text, room))
    }

    /// The rows it asks for.
    pub(super) fn rows(&self, width: u16, waits: bool) -> u16 {
        let rows = self.lines(width, waits).concat().len();
        u16::try_from(rows).unwrap_or(u16::MAX)
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, waits: bool) {
        let bed = Style::default().bg(theme::BG_HL);
        let color = if waits { theme::RED } else { theme::COMMENT };
        let [head, mut typed] = self.lines(area.width, waits);
        let head = head
            .into_iter()
            .map(|line| Line::styled(line, bed.fg(color)));
        let mut lines: Vec<_> = head.collect();
        // The end is what somebody types at.
        let room = usize::from(area.height).saturating_sub(lines.len()).max(1);
        let hidden = typed.len().saturating_sub(room);
        let text = bed.fg(theme::FG).add_modifier(Modifier::BOLD);
        lines.extend(typed.drain(hidden..).map(|line| Line::styled(line, text)));
        frame.render_widget(Block::default().style(bed), area);
        for row in 0..area.height {
            let bar = Span::styled(g("▎", "|"), bed.fg(color));
            frame.render_widget(bar, Rect::new(area.x, area.y + row, 1, 1));
        }
        let inner = Rect {
            x: area.x + 2,
            width: area.width.saturating_sub(2),
            ..area
        };
        frame.render_widget(Paragraph::new(lines), inner.intersection(area));
    }
}
