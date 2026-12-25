//! The page of `/extensions`: one row per extension. The selected one also says
//! why it is as it is, and which command is the next step.

use crossterm::event::KeyCode;
use ocean_core::extensions::{
    ListedExtension, CHANGED_IN_TERMINAL, INSTALL_COMMAND, NO_EXTENSIONS,
};
use ratatui::{style::Style, text::Span};

use super::{bold, colored, Answer, Page, Panel};
use crate::shell::theme::{self, g};

impl Panel {
    fn extensions(&self) -> &[ListedExtension] {
        match &self.answer {
            Some(Ok(answer)) => match &**answer {
                Answer::Extensions(extensions) => extensions,
                _ => &[],
            },
            _ => &[],
        }
    }

    /// So many extensions or notes there are to choose from.
    pub(super) fn entries(&self) -> usize {
        self.extensions().len() + self.notes().len()
    }

    /// The command that the panel shows for the selected extension.
    pub fn command(&self) -> Option<String> {
        let selected = self.extensions().get(self.selected)?;
        Some(selected.view().command)
    }

    /// Moves the selection, and returns whether there is one to move.
    pub(super) fn select(&mut self, code: KeyCode) -> bool {
        let Some(last) = self.entries().checked_sub(1) else {
            return false;
        };
        let selected = match code {
            KeyCode::Up | KeyCode::Char('k') => self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.selected + 1,
            KeyCode::Home | KeyCode::PageUp => 0,
            KeyCode::End | KeyCode::PageDown => last,
            _ => return true,
        };
        self.show(selected.min(last));
        true
    }

    /// Selects what is at a row of the page.
    pub(super) fn select_at(&mut self, row: usize) {
        let mut entries = self.page.entries.iter();
        if let Some(clicked) = entries.position(|rows| rows.contains(&row)) {
            self.show(clicked);
        }
    }

    fn show(&mut self, selected: usize) {
        self.selected = selected;
        self.search.chosen = true;
        self.page = Page::default();
    }

    /// The first row to show, so that all of the selected entry is seen, and
    /// below the last one the remark too.
    pub(super) fn row_of_selection(&self) -> usize {
        let entries = &self.page.entries;
        let Some(rows) = entries.get(self.selected) else {
            return self.scroll;
        };
        let end = match entries.get(self.selected + 1) {
            Some(_) => rows.end,
            None => self.page.rows.len(),
        };
        let first = end.saturating_sub(self.visible());
        self.scroll.max(first).min(rows.start)
    }
}

impl Page {
    pub(super) fn list_extensions(&mut self, extensions: &[ListedExtension], selected: usize) {
        if extensions.is_empty() {
            self.say(NO_EXTENSIONS, theme::FG);
            self.say(INSTALL_COMMAND, theme::CYAN);
        }
        for (index, listed) in extensions.iter().enumerate() {
            let start = self.rows.len();
            let view = listed.view();
            let (mark, color) = match view.state.is_well() {
                Some(true) => (g("● ", "* "), theme::GREEN),
                Some(false) => (g("● ", "! "), theme::YELLOW),
                None => (g("○ ", "o "), theme::COMMENT),
            };
            let version = listed.extension.version.as_deref().unwrap_or_default();
            let row = vec![
                bold(listed.title()),
                colored(&format!(" {version}  "), theme::COMMENT),
                colored(view.state.label(), color),
                colored(&format!("  {}", listed.enabled_in()), theme::COMMENT),
            ];
            self.hang(vec![colored(mark, color)], row);
            if index == selected {
                let mut detail = |text: &str, color| {
                    self.hang(vec![Span::raw("  ")], vec![colored(text, color)]);
                };
                detail(&view.reason, theme::FG);
                detail(&format!("{}:", view.next), theme::COMMENT);
                detail(&view.command, theme::CYAN);
                for row in &mut self.rows[start..] {
                    row.style = Style::default().bg(theme::BG_HL);
                }
            }
            self.entries.push(start..self.rows.len());
        }
        self.blank();
        let mut remark = CHANGED_IN_TERMINAL.to_string();
        if !extensions.is_empty() {
            remark += " Enter copies the command.";
        }
        self.say(&remark, theme::COMMENT);
    }
}
