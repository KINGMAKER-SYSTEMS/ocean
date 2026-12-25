//! `/memory`: look through the saved notes, add one, and forget one after a yes. The
//! list itself is a page of `inspect.rs`.

use crossterm::event::{Event as CrosstermEvent, KeyCode, KeyEvent};
use ocean_core::{NoteAnswer, NoteResult, SavedNote};
use ratatui::{text::Line, Frame};
use std::sync::Arc;

use super::{
    card::{said, text, Attention, Card},
    inspect::{Answer, NoteKey, Topic},
    theme, truncate_str, Action, App,
};
use crate::shell::client::OwnerError;

const USAGE: &str = "usage: /memory [words], or /memory add [--personal] <note>";
/// So much of a note is enough to know it by.
const KNOWN_BY: usize = 300;

#[derive(Debug, Clone)]
pub enum MemoryAction {
    /// What stood behind `/memory`.
    Typed(String),
    Added(Result<Box<NoteAnswer>, OwnerError>),
    /// The answer for the note of this id.
    Forgotten(String, Result<(), OwnerError>),
}

/// The question before a note is forgotten.
pub(super) struct Forget {
    note: SavedNote,
    step: Step,
    pub(super) attention: Attention,
}

#[derive(PartialEq)]
enum Step {
    Asks,
    Runs,
    Failed(String),
}

/// What stands behind `word`, if `typed` begins with it.
fn after_word<'a>(typed: &'a str, word: &str) -> Option<&'a str> {
    let rest = typed.trim().strip_prefix(word)?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

impl App {
    pub(super) fn memory_action(&mut self, action: &MemoryAction) {
        match action {
            MemoryAction::Typed(typed) => match after_word(typed, "add") {
                Some(note) => self.add_note(note),
                None => {
                    self.open_panel(Topic::Memory);
                    if let Some(panel) = &mut self.inspect {
                        panel.search_for(typed);
                    }
                    self.find_notes();
                }
            },
            MemoryAction::Added(Ok(answer)) => self.added(answer),
            MemoryAction::Added(Err(error)) => self.set_notice(error.to_string()),
            MemoryAction::Forgotten(id, done) => {
                let asked = self.forget.as_mut().filter(|asked| asked.note.id == *id);
                match (done, asked) {
                    (Ok(()), Some(_)) => self.forget = None,
                    (Ok(()), None) => {}
                    (Err(error), Some(asked)) => asked.step = Step::Failed(error.to_string()),
                    (Err(error), None) => self.set_notice(error.to_string()),
                }
                self.find_notes();
            }
        }
    }

    fn add_note(&mut self, note: &str) {
        let (note, folder) = match after_word(note, "--personal") {
            Some(note) => (note, None),
            None => (note, Some(self.workspace_root.clone())),
        };
        if note.is_empty() {
            self.set_notice(USAGE.into());
            return;
        }
        let (client, tx, note) = (
            self.client.clone(),
            self.actions_tx.clone(),
            note.to_owned(),
        );
        tokio::spawn(async move {
            let saved = client.save_note(&note, folder.as_deref()).await;
            let _ = tx.send(Action::Memory(MemoryAction::Added(saved.map(Box::new))));
        });
    }

    fn added(&mut self, answer: &NoteAnswer) {
        let counts = match &answer.memory.project {
            Some(project) => format!("for {project}"),
            None => "for every project".into(),
        };
        let notice = match answer.result {
            NoteResult::Saved => format!("note saved {counts}"),
            NoteResult::Known => format!("this note was saved before {counts}"),
            NoteResult::Similar => {
                let request = self.open_panel(Topic::Memory);
                let only = Ok(Arc::new(Answer::Memory(vec![answer.memory.clone()])));
                if let Some(panel) = &mut self.inspect {
                    panel.answered(request, &only);
                }
                "not saved, because this note says nearly the same. Forget it first".into()
            }
        };
        self.set_notice(notice);
    }

    /// Ask for the notes that the open page is about.
    fn find_notes(&mut self) {
        let Some(panel) = self.inspect.as_mut() else {
            return;
        };
        if !panel.is(Topic::Memory) {
            return;
        }
        self.inspect_request += 1;
        let request = self.inspect_request;
        let typed = panel.wait_for(request);
        let (client, tx) = (self.client.clone(), self.actions_tx.clone());
        tokio::spawn(async move {
            let notes = client.notes(&typed).await;
            let answer = notes.map(|notes| Arc::new(Answer::Memory(notes)));
            let _ = tx.send(Action::InspectLoaded { request, answer });
        });
    }

    /// Whether the open panel took the key as one for its notes.
    pub(super) fn memory_key(&mut self, key: &KeyEvent) -> bool {
        let panel = self.inspect.as_mut();
        match panel.and_then(|panel| panel.note_key(key)) {
            None => return false,
            Some(NoteKey::Nothing) => {}
            Some(NoteKey::Search) => self.find_notes(),
            Some(NoteKey::Forget(note)) => {
                self.forget = Some(Forget {
                    note,
                    step: Step::Asks,
                    attention: Attention::new(),
                });
            }
        }
        true
    }

    /// Every event while the question is open. An answer on its way still comes when
    /// it is closed.
    pub(super) fn forget_event(&mut self, event: &CrosstermEvent) {
        let (Some(asked), CrosstermEvent::Key(key)) = (&mut self.forget, event) else {
            return;
        };
        if key.code == KeyCode::Esc {
            self.forget = None;
            return;
        }
        if asked.step != Step::Asks || !asked.attention.counts(key) {
            return;
        }
        match key.code {
            KeyCode::Char('y') => {
                asked.step = Step::Runs;
                let (client, tx) = (self.client.clone(), self.actions_tx.clone());
                let note = asked.note.clone();
                tokio::spawn(async move {
                    let done = client.forget_note(&note).await;
                    let _ = tx.send(Action::Memory(MemoryAction::Forgotten(note.id, done)));
                });
            }
            KeyCode::Char('n') => self.forget = None,
            _ => {}
        }
    }
}

impl Forget {
    pub(super) fn draw(&mut self, frame: &mut Frame) {
        let words: Vec<_> = self.note.text.split_whitespace().collect();
        let mut card = Card {
            title: "FORGET THIS NOTE?",
            widest: 76,
            lines: vec![
                said(&truncate_str(&words.join(" "), KNOWN_BY)),
                Line::default(),
                said("No chat is told of it again. Old chats and backups still have it."),
            ],
            keys: match self.step {
                Step::Asks => "y yes · n no",
                Step::Runs => "one moment…",
                Step::Failed(_) => "esc close",
            },
        };
        if let Step::Failed(error) = &self.step {
            card.lines.push(Line::default());
            card.lines.push(text(error, theme::RED));
        }
        self.attention.shown = card.draw(frame, &self.attention) && self.step == Step::Asks;
    }
}
