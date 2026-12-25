use super::*;

/// Esc leaves the question and not the editor. The next one goes to the chat.
#[test]
fn esc_belongs_to_the_question_of_the_editor() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("notes.txt");
    std::fs::write(&path, "mine").unwrap();
    let mut app = offline_app();
    app.dispatch(Action::OpenFile(path.clone()));
    let mut press = |app: &mut App, code, modifiers| {
        let key = crossterm::event::KeyEvent::new(code, modifiers);
        app.on_crossterm(CrosstermEvent::Key(key));
    };
    render_app_to_string(&mut app, 120, 30);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut app, KeyCode::Char('X'), KeyModifiers::NONE);
    std::fs::write(&path, "theirs").unwrap();
    press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let screen = render_app_to_string(&mut app, 120, 30);
    assert!(screen.contains("Not saved: an agent or"), "{screen}");
    assert!(app.editor.question().unwrap().shown);
    // In a window that is too small, the question is not on the screen.
    render_app_to_string(&mut app, 30, 6);
    assert!(!app.editor.question().unwrap().shown);

    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.center == Center::Editor && app.editor.question().is_none());
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.center == Center::Chat);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs");
}
