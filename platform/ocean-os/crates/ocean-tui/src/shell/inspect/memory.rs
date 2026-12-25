//! The page of `/memory`: one row per saved note, for what is typed. The selected one
//! is shown whole, with where it counts and how old it is.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ocean_core::SavedNote;
use ratatui::{style::Style, text::Span};

use super::{colored, fit_cells, sanitize_line, since, Answer, Page, Panel, Topic};
use crate::shell::theme::{self, g};

/// So much of a project's name is before its notes.
const PROJECT_CELLS: usize = 20;

#[derive(Default)]
pub struct Search {
    typed: String,
    /// The list is not yet the one for what is typed.
    pub(super) waits: bool,
    /// Somebody has moved to a note, so a letter can mean it.
    pub(super) chosen: bool,
}

/// What a key does on this page and on no other.
#[derive(Debug, PartialEq)]
pub enum NoteKey {
    Nothing,
    /// Other words are typed now. The notes for them have to be asked for.
    Search,
    Forget(SavedNote),
}

impl Panel {
    pub(super) fn notes(&self) -> &[SavedNote] {
        match &self.answer {
            Some(Ok(answer)) => match &**answer {
                Answer::Memory(notes) => notes,
                _ => &[],
            },
            _ => &[],
        }
    }

    pub fn note(&self) -> Option<&SavedNote> {
        self.notes().get(self.selected)
    }

    pub fn note_key(&mut self, key: &KeyEvent) -> Option<NoteKey> {
        if self.topic != Topic::Memory {
            return None;
        }
        let command = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER;
        match key.code {
            KeyCode::Enter if self.search.waits => return Some(NoteKey::Nothing),
            KeyCode::Char(_) if key.modifiers.intersects(command) => return Some(NoteKey::Nothing),
            KeyCode::Char('x') if self.search.chosen => {
                let note = self.note().cloned();
                return Some(note.map_or(NoteKey::Nothing, NoteKey::Forget));
            }
            KeyCode::Char(letter) => self.search.typed.push(letter),
            KeyCode::Backspace if self.search.typed.pop().is_some() => {}
            KeyCode::Backspace => return Some(NoteKey::Nothing),
            _ => return None,
        }
        self.search.chosen = false;
        self.selected = 0;
        self.page = Page::default();
        Some(NoteKey::Search)
    }

    /// Begin with this search, as if somebody had typed it here.
    pub fn search_for(&mut self, typed: &str) {
        self.search.typed = typed.to_owned();
    }

    /// The next answer to show is that of `request`, and until then the last one.
    /// Returns what to search for.
    pub fn wait_for(&mut self, request: u64) -> String {
        self.request = request;
        self.search.waits = true;
        self.search.typed.clone()
    }

    /// What is typed, or its end if there is no room for all of it.
    pub(super) fn searched(&self, room: usize) -> String {
        let typed = sanitize_line(&self.search.typed);
        let room = room.saturating_sub("search  ".len());
        let hidden = typed.chars().count().saturating_sub(room);
        let shown: String = typed.chars().skip(hidden).collect();
        format!("search {shown}{} ", g("▏", "_"))
    }

    pub(super) fn keys(&self) -> &'static str {
        match (self.note(), self.search.chosen) {
            (None, _) => " esc close ",
            (_, false) => g(
                " ↑↓ choose · enter copy · esc close ",
                " up/down choose - enter copy - esc close ",
            ),
            (_, true) => g(
                " x forget · enter copy · esc close ",
                " x forget - enter copy - esc close ",
            ),
        }
    }
}

impl Page {
    pub(super) fn list_notes(&mut self, notes: &[SavedNote], selected: usize, search: &Search) {
        if notes.is_empty() {
            let why = match search.typed.trim() {
                "" => "No notes are saved yet. /memory add saves one.",
                _ => "No note has any of these words.",
            };
            self.say(why, theme::COMMENT);
        }
        for (index, note) in notes.iter().enumerate() {
            let start = self.rows.len();
            if index == selected {
                for line in note.text.lines().filter(|line| !line.trim().is_empty()) {
                    self.say(line, theme::FG);
                }
                let mut counts = match &note.project {
                    Some(project) => format!("only in {project}"),
                    None => "in every project".into(),
                };
                if note.local_only {
                    counts += ", only for chats that stay on your own computers";
                }
                let dot = g("·", "-");
                let age = since(note.updated_at.saturating_mul(1_000));
                let about = format!("{} {dot} {counts} {dot} {age}", note.kind);
                self.say(&about, theme::COMMENT);
                for row in &mut self.rows[start..] {
                    row.style = Style::default().bg(theme::BG_HL);
                }
            } else {
                let project = note.project.as_deref().map(sanitize_line);
                let project = project.map(|it| fit_cells(&it, PROJECT_CELLS) + "  ");
                let project = colored(&project.unwrap_or_default(), theme::COMMENT);
                let words: Vec<_> = note.text.split_whitespace().collect();
                let text = sanitize_line(&words.join(" "));
                let room = self.width.saturating_sub(project.width());
                let text = match Span::raw(text.as_str()).width() <= room {
                    true => text,
                    false => fit_cells(&text, room.saturating_sub(1)) + g("…", "~"),
                };
                let row = vec![project, colored(&text, theme::FG)];
                self.rows.push(row.into());
            }
            self.entries.push(start..self.rows.len());
        }
    }
}
