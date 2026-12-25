//! PtyComponent — hosts the workbench's embedded project terminal.
//! Wraps `shell::pty::TermPane` and renders it with tui-term. Ocean's sessions
//! are resumed in chat; those of other programs run here.

use std::path::Path;

use crossterm::event::KeyEvent;
use ratatui::{layout::Rect, style::Style, widgets::Block, Frame};
use tui_term::widget::PseudoTerminal;

use crate::shell::{action::Action, component::Component, panel, pty::TermPane, theme};

#[derive(Default)]
pub struct PtyComponent {
    /// The open shells; the last one is on screen. Another program's session
    /// gets a shell of its own, and when that ends the one beneath is back.
    terms: Vec<TermPane>,
    last_area: Rect,
    pub focused: bool,
}

impl PtyComponent {
    pub fn is_active(&self) -> bool {
        !self.terms.is_empty()
    }

    /// Spawn a shell in `cwd`, size it to the last drawn area, and type `line`.
    pub fn open(&mut self, cwd: &Path, line: &str) -> anyhow::Result<()> {
        let (rows, cols) = self.body_size();
        let mut term = TermPane::new(cwd, rows, cols)?;
        term.send(line.as_bytes());
        self.terms.push(term);
        Ok(())
    }

    fn body_size(&self) -> (u16, u16) {
        // Inside the border.
        let rows = self.last_area.height.saturating_sub(2).max(2);
        let cols = self.last_area.width.saturating_sub(2).max(8);
        (rows, cols)
    }
}

impl Component for PtyComponent {
    fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if !self.focused {
            return None;
        }
        if let Some(t) = self.terms.last_mut() {
            t.send_key(key);
        }
        None
    }

    /// Bracketed paste: forward to the child terminal (bracket-aware — see
    /// `TermPane::paste`).
    fn handle_paste(&mut self, text: &str) -> Option<Action> {
        if !self.focused {
            return None;
        }
        if let Some(t) = self.terms.last_mut() {
            t.paste(text);
        }
        None
    }

    fn tick(&mut self) -> Option<Action> {
        // The covered shells are pumped too, or their output would pile up. Only
        // the last one is on screen.
        let mut printed = false;
        for term in &mut self.terms {
            printed = term.pump();
        }
        let open = self.terms.len();
        self.terms.retain_mut(|term| !term.has_ended());
        (printed || self.terms.len() < open).then_some(Action::Render)
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.last_area = area;
        let body = panel::draw(frame, area, "", None, self.focused);
        if body.width == 0 {
            return;
        }
        // Terminal content sits on the dark void, like CTRL's embedded shells.
        frame.render_widget(
            Block::default().style(Style::default().bg(theme::BG_DARK)),
            body,
        );

        if let Some(t) = self.terms.last_mut() {
            t.resize(body.height.max(2), body.width.max(8));
            frame.render_widget(PseudoTerminal::new(t.parser.screen()), body);
        }
        // The footer row stays for stable panel geometry.
        let hint = if self.terms.len() > 1 {
            "exit goes back to the shell before"
        } else {
            ""
        };
        panel::footer(frame, area, hint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_ends_gives_way_to_the_one_before() {
        let folder = tempfile::tempdir().unwrap();
        let mut pty = PtyComponent::default();
        pty.open(folder.path(), "").unwrap();
        pty.open(folder.path(), "exit\r").unwrap();
        assert_eq!(pty.terms.len(), 2);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while pty.terms.len() > 1 && std::time::Instant::now() < end {
            pty.tick();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(pty.terms.len(), 1, "only the shell that ended is gone");
        assert!(pty.is_active());
    }

    fn with_area(width: u16, height: u16) -> PtyComponent {
        PtyComponent {
            last_area: Rect::new(0, 0, width, height),
            ..PtyComponent::default()
        }
    }

    #[test]
    fn default_component_is_not_active() {
        let pty = PtyComponent::default();
        assert!(!pty.is_active());
        assert!(!pty.focused);
    }

    #[test]
    fn key_and_paste_ignored_when_unfocused() {
        let mut pty = PtyComponent::default();
        assert!(!pty.focused);
        assert!(pty.handle_key(key('a')).is_none());
        assert!(pty.handle_paste("hello").is_none());
        assert!(!pty.is_active());
    }

    #[test]
    fn key_and_paste_ignored_when_focused_without_terminal() {
        let mut pty = PtyComponent {
            focused: true,
            ..PtyComponent::default()
        };
        assert!(pty.handle_key(key('a')).is_none());
        assert!(pty.handle_paste("hello").is_none());
        assert!(!pty.is_active());
    }

    #[test]
    fn body_size_clamps_zero_area_to_minimum() {
        assert_eq!(PtyComponent::default().body_size(), (2, 8));
    }

    #[test]
    fn body_size_clamps_tiny_area_to_minimum() {
        assert_eq!(with_area(3, 1).body_size(), (2, 8));
    }

    #[test]
    fn body_size_subtracts_border_from_area() {
        assert_eq!(with_area(40, 20).body_size(), (18, 38));
    }
}
