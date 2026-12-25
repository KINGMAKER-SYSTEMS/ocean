use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{backend::TestBackend, Terminal};

use super::*;
use crate::shell::{action::Action, component::Component};

struct Fixture {
    editor: EditorComponent,
    path: PathBuf,
    _folder: tempfile::TempDir,
}

impl Fixture {
    /// An open file with an `X` typed into it.
    fn new(text: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("notes.rs");
        fs::write(&path, text).unwrap();
        let mut editor = EditorComponent::new(folder.path().to_path_buf());
        editor.focused = true;
        editor.open(path.clone());
        let mut fixture = Self {
            editor,
            path,
            _folder: folder,
        };
        fixture.key(KeyCode::Enter);
        fixture.key(KeyCode::Char('X'));
        fixture
    }

    /// The same, and somebody else changed the file before it was saved.
    fn asked(text: &str, theirs: &str) -> Self {
        let mut fixture = Self::new(text);
        fs::write(&fixture.path, theirs).unwrap();
        fixture.save();
        assert!(fixture.editor.question().is_some());
        fixture
    }

    fn key(&mut self, code: KeyCode) {
        self.editor
            .handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn save(&mut self) {
        let key = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        self.editor.handle_key(key);
    }

    /// A key from somebody who has read the question.
    fn answer(&mut self, letter: char) {
        self.screen(90, 12);
        let asked = self.editor.question().unwrap();
        asked.resting_since = Instant::now().checked_sub(Duration::from_secs(1));
        self.key(KeyCode::Char(letter));
    }

    fn screen(&mut self, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| self.editor.draw(frame, frame.area()))
            .unwrap();
        let cells = terminal.backend().buffer().content();
        let rows = cells.chunks(width.into());
        let rows = rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>());
        rows.collect::<Vec<_>>().join("\n")
    }

    fn on_disk(&self) -> String {
        fs::read_to_string(&self.path).unwrap()
    }
}

#[test]
fn the_question_is_answered_by_reload_or_keep_mine() {
    let mut fixture = Fixture::asked("mine\n", "theirs\n");
    let screen = fixture.screen(110, 12);
    for text in [
        "Not saved: an agent or another program changed this file.",
        "(r) reload  (k) keep mine  (d) show both  (esc) back",
        "Xmine",
        "unsaved",
    ] {
        assert!(screen.contains(text), "{text}:\n{screen}");
    }
    fixture.answer('r');
    assert_eq!(fixture.on_disk(), "theirs\n");
    let screen = fixture.screen(110, 12);
    assert!(screen.contains("theirs") && !screen.contains("unsaved"));
    assert!(!screen.contains("Not saved"), "{screen}");

    let mut fixture = Fixture::asked("mine\n", "theirs\n");
    fixture.answer('k');
    assert_eq!(fixture.on_disk(), "Xmine\n");
    assert!(fixture.editor.question().is_none());
}

/// Somebody who types on after saving has not read the question, and a wrong key
/// would drop the text.
#[test]
fn keys_of_a_person_who_still_types_answer_nothing() {
    let mut fixture = Fixture::asked("mine", "theirs");
    fixture.key(KeyCode::Char('r'));
    fixture.screen(110, 12);
    fixture.key(KeyCode::Char('r'));
    fixture.key(KeyCode::Char('k'));
    fixture.editor.handle_paste("rk");
    assert_eq!(fixture.on_disk(), "theirs");
    let screen = fixture.screen(110, 12);
    assert!(screen.contains("One moment, then press the key again."));
    assert!(screen.contains("Xmine"), "{screen}");

    fixture.key(KeyCode::Esc);
    assert!(fixture.editor.question().is_none());
    fixture.key(KeyCode::Char('r'));
    let screen = fixture.screen(110, 12);
    assert!(screen.contains("Xrmine") && screen.contains("unsaved"));
    assert_eq!(fixture.on_disk(), "theirs");
}

#[test]
fn half_a_question_cannot_be_answered() {
    let mut fixture = Fixture::asked("mine", "theirs");
    fixture.screen(24, 6);
    let asked = fixture.editor.question().unwrap();
    assert!(!asked.shown);
    asked.resting_since = None;
    fixture.key(KeyCode::Char('r'));
    assert!(fixture.editor.question().is_some());
}

#[test]
fn both_texts_are_shown_and_scrolled() {
    let theirs: String = (0..40).map(|n| format!("their line {n}\n")).collect();
    let mut fixture = Fixture::asked("mine\n", &theirs);
    fixture.answer('d');
    let screen = fixture.screen(110, 12);
    for text in ["- their line 0", "(d) hide the changes", "+ yours"] {
        assert!(screen.contains(text), "{text}:\n{screen}");
    }
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 5,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    assert!(matches!(
        fixture.editor.handle_mouse(wheel),
        Some(Action::Render)
    ));
    let screen = fixture.screen(110, 12);
    assert!(!screen.contains("- their line 0"), "{screen}");
    for _ in 0..20 {
        fixture.key(KeyCode::PageDown);
    }
    let screen = fixture.screen(110, 12);
    assert!(screen.contains("+ Xmine"), "{screen}");
    fixture.answer('d');
    let screen = fixture.screen(110, 12);
    assert!(!screen.contains("+ Xmine"), "{screen}");
}

#[test]
fn a_removed_file_can_only_be_written_again() {
    let mut fixture = Fixture::new("mine");
    fs::remove_file(&fixture.path).unwrap();
    fixture.save();
    let screen = fixture.screen(110, 12);
    assert!(screen.contains("another program removed this file."));
    assert!(screen.contains(" (k) keep mine  (esc) back"), "{screen}");
    fixture.answer('r');
    assert!(fixture.editor.question().is_some());
    fixture.answer('k');
    assert_eq!(fixture.on_disk(), "Xmine");
}

#[test]
fn a_change_by_somebody_else_appears_by_itself() {
    let mut fixture = Fixture::new("mine");
    fixture.save();
    fs::write(&fixture.path, "theirs").unwrap();
    fixture.editor.next_look = Instant::now();
    assert!(matches!(fixture.editor.tick(), Some(Action::Render)));
    assert!(fixture.screen(110, 12).contains("theirs"));

    // Saving at once shows it as well, and does not put the old text back.
    fs::write(&fixture.path, "theirs again").unwrap();
    fixture.save();
    assert_eq!(fixture.on_disk(), "theirs again");
    assert!(fixture.screen(110, 12).contains("theirs again"));
}

#[cfg(unix)]
#[test]
fn a_failure_stays_on_the_screen_until_the_file_is_saved() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut fixture = Fixture::new("mine");
    let mode = |mode| fs::Permissions::from_mode(mode);
    fs::set_permissions(&fixture.path, mode(0o444)).unwrap();
    fixture.save();
    for _ in 0..2 {
        let screen = fixture.screen(110, 12);
        assert!(screen.contains("Not saved: Permission denied"), "{screen}");
        assert!(screen.contains("unsaved"), "{screen}");
        fixture.key(KeyCode::Char('Y'));
    }
    assert_eq!(fixture.on_disk(), "mine");
    fs::set_permissions(&fixture.path, mode(0o644)).unwrap();
    fixture.save();
    assert_eq!(fixture.on_disk(), "XYYmine");
    assert!(!fixture.screen(110, 12).contains("Not saved"));
}
