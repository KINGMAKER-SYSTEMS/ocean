use super::*;
use crate::shell::{app::memory::MemoryAction, client::tests::prepared_daemon};
use serde_json::{json, Value};

fn note(id: &str, text: &str) -> Value {
    json!({
        "id": id, "revision": 3, "kind": "fact", "text": text, "updated_at": 5, "project": null,
    })
}

fn list(notes: &[Value]) -> (&'static str, String) {
    let list = json!({ "ok": true, "memories": notes });
    ("200 OK", list.to_string())
}

type Requests = tokio::task::JoinHandle<Vec<(String, Value)>>;

/// An app whose daemon gives these answers, and the owner's key.
async fn app(answers: Vec<(&'static str, String)>) -> (App, tempfile::NamedTempFile, Requests) {
    let (mut client, server) = prepared_daemon(answers).await;
    let key = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key.path(), "test-operator-key").unwrap();
    client.owner_key = key.path().to_owned();
    let mut app = offline_app();
    app.client = client;
    app.workspace_root = "/w".into();
    (app, key, server)
}

fn typed(app: &mut App, typed: &str) {
    app.dispatch(Action::Memory(MemoryAction::Typed(typed.into())));
}

/// Take in the daemon's answer.
async fn settle(app: &mut App) {
    let action = tokio::time::timeout(Duration::from_secs(60), app.actions_rx.recv()).await;
    app.dispatch(action.expect("an answer in time").expect("an answer"));
}

fn press(app: &mut App, code: KeyCode) {
    app.on_crossterm(key_event(code));
}

/// The rows of a card, without what is around them.
fn shown(app: &mut App) -> String {
    let screen = render_app_to_string(app, 100, 30);
    let words = screen.split(|c: char| c.is_whitespace() || "│┌┐└┘─".contains(c));
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

#[tokio::test]
async fn typing_asks_for_the_notes_that_fit() {
    let phones = note("a", "Phones are charged at night.");
    let found = list(&[phones]);
    let answers = vec![found.clone(), found, list(&[])];
    let (mut app, _key, server) = app(answers).await;
    typed(&mut app, "");
    assert!(shown(&mut app).contains("loading…"));
    settle(&mut app).await;
    assert!(shown(&mut app).contains("Phones are charged at night."));
    for letter in ['p', 'x'] {
        press(&mut app, KeyCode::Char(letter));
        settle(&mut app).await;
    }
    let screen = shown(&mut app);
    assert!(screen.contains("search px"), "{screen}");
    assert!(screen.contains("No note has any of these words."));
    assert!(app.forget.is_none());
    assert_eq!(app.chat.composer_text(), "");
    press(&mut app, KeyCode::Esc);
    assert!(app.inspect.is_none());

    let requests = server.await.unwrap();
    let asked: Vec<_> = requests.into_iter().map(|(line, _)| line).collect();
    assert_eq!(
        asked,
        ["", "p", "px"].map(|q| format!("GET /v1/memory?q={q} HTTP/1.1"))
    );
}

#[tokio::test]
async fn enter_copies_the_note() {
    let (mut app, _key, _server) = app(vec![list(&[note("a", "Phones.")])]).await;
    typed(&mut app, "phones");
    settle(&mut app).await;
    press(&mut app, KeyCode::Enter);
    let copied = app.actions_rx.try_recv();
    assert!(matches!(copied, Ok(Action::CopyToClipboard(text)) if text == "Phones."));
    assert!(app.inspect.is_none());
}

/// Typed ahead or pasted, `xy` forgets nothing.
#[tokio::test]
async fn a_note_is_forgotten_only_after_a_yes() {
    let (old, new) = (note("a b", "Phones are old."), note("c", "Deploys."));
    let changed = json!({ "ok": false, "error": "note_changed", "message": "It has changed." });
    let answers = vec![
        list(&[old.clone(), new.clone()]),
        ("409 Conflict", changed.to_string()),
        list(&[old, new.clone()]),
        ("200 OK", json!({ "ok": true }).to_string()),
        list(&[new]),
    ];
    let (mut app, _key, server) = app(answers).await;
    typed(&mut app, "");
    settle(&mut app).await;
    press(&mut app, KeyCode::Up);
    for failed in [true, false] {
        press(&mut app, KeyCode::Char('x'));
        let card = shown(&mut app);
        assert!(card.contains("FORGET THIS NOTE? Phones are old."), "{card}");
        press(&mut app, KeyCode::Char('y'));
        assert!(app.actions_rx.try_recv().is_err());
        let rest = Instant::now().checked_sub(Duration::from_secs(1));
        app.forget.as_mut().unwrap().attention.resting_since = rest;
        app.card_tick();
        assert!(shown(&mut app).contains("y yes · n no"));
        press(&mut app, KeyCode::Char('y'));
        settle(&mut app).await;
        settle(&mut app).await;
        assert_eq!(app.forget.is_some(), failed);
        if failed {
            let card = shown(&mut app);
            assert!(card.contains("It has changed. esc close"), "{card}");
            press(&mut app, KeyCode::Esc);
        }
    }
    let screen = shown(&mut app);
    assert!(
        screen.contains("Deploys.") && !screen.contains("Phones"),
        "{screen}"
    );
    let requests = server.await.unwrap();
    let forget = (
        "POST /v1/memory/a%20b/forget HTTP/1.1".to_owned(),
        json!({ "revision": 3 }),
    );
    assert_eq!([&requests[1], &requests[3]], [&forget, &forget]);
}

#[tokio::test]
async fn a_note_is_added_to_the_project_or_to_all() {
    let answer = |result: &str, project: Value| {
        let mut memory = note("a", "Phones are charged at night.");
        memory["project"] = project;
        let answer = json!({ "ok": true, "result": result, "memory": memory });
        ("200 OK", answer.to_string())
    };
    let refused = json!({ "ok": false, "error": "note_refused", "message": "Too long." });
    let answers = vec![
        answer("saved", json!("ocean")),
        answer("known", Value::Null),
        ("400 Bad Request", refused.to_string()),
        answer("similar", Value::Null),
    ];
    let (mut app, _key, server) = app(answers).await;
    for (line, notice) in [
        ("add  Phones are charged. ", "note saved for ocean"),
        (
            "add --personal Phones are charged.",
            "this note was saved before for every project",
        ),
        ("add --personally", "Too long."),
    ] {
        typed(&mut app, line);
        settle(&mut app).await;
        assert_eq!(app.status, notice);
        assert!(app.inspect.is_none());
    }
    typed(&mut app, "add Phones are charged at noon.");
    settle(&mut app).await;
    assert!(app.status.starts_with("not saved, because"));
    // The note in the way is on the screen, to forget it.
    assert!(shown(&mut app).contains("Phones are charged at night."));
    press(&mut app, KeyCode::Esc);

    for nothing in ["add", "add --personal "] {
        typed(&mut app, nothing);
        assert!(app.status.starts_with("usage: /memory"), "{}", app.status);
    }
    let sent: Vec<_> = server.await.unwrap();
    let sent: Vec<_> = sent.into_iter().map(|(_, body)| body).collect();
    assert_eq!(
        sent,
        [
            json!({ "text": "Phones are charged.", "cwd": "/w" }),
            json!({ "text": "Phones are charged.", "cwd": null }),
            json!({ "text": "--personally", "cwd": "/w" }),
            json!({ "text": "Phones are charged at noon.", "cwd": "/w" }),
        ]
    );
}

/// It ignores the search and does not say which text a note has.
#[tokio::test]
async fn an_older_daemon_is_said_to_be_too_old() {
    let older = json!({ "id": "a", "kind": "fact", "text": "Phones.", "updated_at": 5 });
    let (mut app, _key, _server) = app(vec![list(&[older])]).await;
    typed(&mut app, "zebra");
    settle(&mut app).await;
    let screen = shown(&mut app);
    assert!(screen.contains("does not support /memory yet"), "{screen}");
}
