use super::*;
use crossterm::event::KeyModifiers;
use ratatui::{backend::TestBackend, Terminal};
use serde_json::{json, Value};

const CHAT: &str = "00000000-0000-0000-0000-00000000000a";

fn list(answer: Value) -> Result<RunningList, NoList> {
    Ok(serde_json::from_value(answer).unwrap())
}

/// A turn as the daemon lists it, started so many seconds ago.
fn turn(name: &str, seconds: i64) -> Value {
    json!({
        "turn": name, "chat": null, "title": name, "client": "tui", "kind": "chat",
        "model": "glm-5.4", "folder": "/home/ada/app", "state": "running",
        "started_ms": Utc::now().timestamp_millis() - seconds * 1000,
        "last_event_ms": null, "tool": "bash",
    })
}

fn need(id: &str, kind: &str, minutes: i64, text: &str) -> Value {
    json!({
        "id": id, "kind": kind, "chat": CHAT, "title": format!("About {id}"),
        "folder": "/home/ada/app", "text": text,
        "since_ms": Utc::now().timestamp_millis() - minutes * 60_000,
    })
}

fn programs(count: usize) -> Vec<ProgramSession> {
    let session = |n: usize| {
        json!({
            "program": "claude", "id": format!("s{n}"), "title": format!("Session {n}"),
            "folder": "/home/ada/my app", "updated_ms": Utc::now().timestamp_millis() - 7_200_000,
            "active": false, "resume": format!("claude --resume s{n}"),
        })
    };
    let sessions = (0..count).map(session).collect();
    serde_json::from_value(Value::Array(sessions)).unwrap()
}

fn drawn(flow: &mut FlowComponent, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| flow.draw(frame, frame.area()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = buffer.content().chunks(width as usize);
    rows.map(|row| {
        let text: String = row.iter().map(|cell| cell.symbol()).collect();
        text.trim_end()
            .trim_start_matches([' ', '▎', '▏'])
            .to_owned()
    })
    .collect()
}

fn press(flow: &mut FlowComponent, key: KeyCode) -> Option<Action> {
    flow.focused = true;
    flow.handle_key(KeyEvent::new(key, KeyModifiers::NONE))
}

#[test]
fn a_narrow_rail_names_what_waits_and_what_runs() {
    let mut flow = FlowComponent::default();
    assert!(drawn(&mut flow, 30, 20).contains(&"asking the daemon".to_owned()));
    let answer = json!({
        "ok": true,
        "needs_you": [need("stuck:1", "stuck", 12, "`bash` is still at work, and nothing came from it since.")],
        "running": [turn("Fix the build", 125), turn("", 4000)],
    });
    flow.set_running(list(answer));
    flow.set_programs(programs(1));
    let screen = drawn(&mut flow, 30, 24);
    let shown = [
        "NEEDS YOU 1",
        "◷ About stuck:1         12m",
        "bash is still at work,",
        "and nothing came from it",
        "since.",
        "",
        "RUNNING 2",
        "● Fix the build        2m05",
        "glm-5.4 · bash · app",
        // Without a title it goes by its folder, never by "session".
        "● app                  1h06",
        "glm-5.4 · bash · app",
        "",
        "OTHER PROGRAMS 1",
        "○ Session 0              2h",
        "Claude Code · my app",
    ];
    assert_eq!(screen[2..2 + shown.len()], shown, "{screen:#?}");
    assert_eq!(screen[23], "enter open · x seen");
}

#[test]
fn a_turn_that_ocean_started_says_so() {
    let mut flow = FlowComponent::default();
    let mut woken = turn("Fix the build", 5);
    woken["wake"] = json!(true);
    flow.set_running(list(json!({ "needs_you": [], "running": [woken] })));
    let screen = drawn(&mut flow, 60, 10);
    let detail = "glm-5.4 · woken by Ocean, bash · app";
    assert!(screen.contains(&detail.to_owned()), "{screen:#?}");

    // No provider could serve it.
    let mut waits = turn("Fix the build", 5);
    waits["wake"] = json!(true);
    waits["state"] = json!("waiting");
    waits["waiting"] = json!({
        "message": CHAT, "turn": CHAT, "provider": "GLM",
        "until_ms": Utc::now().timestamp_millis() + 10 * 60_000,
    });
    flow.set_running(list(json!({ "needs_you": [], "running": [waits] })));
    let screen = drawn(&mut flow, 60, 10);
    let detail = "woken by Ocean, waits for GLM · back in 10m";
    assert!(screen.contains(&detail.to_owned()), "{screen:#?}");
}

#[test]
fn a_running_chat_that_needs_somebody_is_listed_once() {
    let mut asking = turn("Write my plan", 9);
    asking["chat"] = json!(CHAT);
    let entry = need("question:1", "question", 0, "It asks to use `bash`.");
    let mut flow = FlowComponent::default();
    flow.set_running(list(json!({ "running": [asking], "needs_you": [entry] })));
    let screen = drawn(&mut flow, 40, 20).join("\n");
    assert!(screen.contains("About question:1"), "{screen}");
    assert!(!screen.contains("RUNNING"), "{screen}");
    assert!(!screen.contains("nothing runs"), "{screen}");
}

#[test]
fn a_kind_from_a_newer_daemon_is_still_listed() {
    let entry = need("paused:1", "paused", 3, "A person has to pay.");
    let mut flow = FlowComponent::default();
    flow.set_running(list(json!({ "running": [], "needs_you": [entry] })));
    let screen = drawn(&mut flow, 40, 20).join("\n");
    assert!(screen.contains("A person has to pay."), "{screen}");
}

#[test]
fn a_used_up_plan_says_when_it_is_back_and_has_no_chat_to_open() {
    let entry = json!({
        "id": "plan", "kind": "plan_empty", "chat": null, "title": "claude", "folder": null,
        "since_ms": Utc::now().timestamp_millis(), "text": "The plan of the login `work` is used up.",
        "until_ms": Utc::now().timestamp_millis() + 2 * 3_600_000,
    });
    let mut flow = FlowComponent::default();
    flow.set_running(list(json!({ "running": [], "needs_you": [entry] })));
    let screen = drawn(&mut flow, 60, 20).join("\n");
    assert!(screen.contains("back in 2h"), "{screen}");
    assert!(matches!(
        press(&mut flow, KeyCode::Enter),
        Some(Action::Status(_))
    ));
    let seen = press(&mut flow, KeyCode::Char('x'));
    assert!(matches!(seen, Some(Action::SeeEntry(id)) if id == "plan"));
}

#[test]
fn an_older_daemon_is_named_once_and_the_rest_still_works() {
    let mut flow = FlowComponent {
        factory: Some(FactoryCounts {
            working: 1,
            ci_wait: 0,
            queued: 0,
            needs_you: 0,
        }),
        ..FlowComponent::default()
    };
    assert!(!flow.set_running(Err(NoList::Older)));
    let screen = drawn(&mut flow, 30, 20).join("\n");
    assert_eq!(
        screen.matches("This daemon is older").count(),
        1,
        "{screen}"
    );
    assert!(screen.contains("FACTORY"), "{screen}");
    // The next poll says the same, so there is nothing to draw again.
    assert!(!flow.differs(&Err(NoList::Older)));
    assert!(press(&mut flow, KeyCode::Enter).is_none());
    let graph = press(&mut flow, KeyCode::Char('g'));
    assert!(matches!(graph, Some(Action::OpenWorkflowGraph)));
    let files = press(&mut flow, KeyCode::Char('f'));
    assert!(matches!(files, Some(Action::Navigate(Nav::Files))));
}

#[test]
fn a_silent_daemon_leaves_the_last_list_and_calls_it_stale() {
    let mut flow = FlowComponent::default();
    flow.set_running(list(
        json!({ "running": [turn("Fix the build", 5)], "needs_you": [] }),
    ));
    assert!(!flow.set_running(Err(NoList::Unreachable)));
    let screen = drawn(&mut flow, 40, 20).join("\n");
    assert!(screen.contains("Fix the build"), "{screen}");
    assert!(screen.contains("stale"), "{screen}");
}

#[test]
fn only_work_that_starts_and_new_entries_open_a_hidden_rail() {
    let failed = |id| need(id, "failed", 60, "It failed.");
    let answer = |running: Vec<Value>, needs: Vec<Value>| {
        list(json!({ "running": running, "needs_you": needs }))
    };
    let mut flow = FlowComponent::default();
    // The daemon was still starting.
    assert!(!flow.set_running(Err(NoList::Unreachable)));
    assert!(
        !flow.set_running(answer(vec![], vec![failed("a")])),
        "it waited before this terminal was there"
    );
    assert!(flow.set_running(answer(vec![], vec![failed("b"), failed("a")])));
    assert!(!flow.set_running(answer(vec![], vec![failed("b")])));
    assert!(flow.set_running(answer(vec![turn("one", 1)], vec![])));
    assert!(!flow.set_running(answer(vec![turn("two", 1)], vec![])));
}

#[test]
fn the_selected_row_stays_selected_and_on_screen_in_a_long_list() {
    let mut flow = FlowComponent::default();
    flow.set_running(list(json!({ "running": [], "needs_you": [] })));
    flow.set_programs(programs(500));
    let screen = drawn(&mut flow, 30, 20);
    let more = screen.iter().find(|line| line.ends_with(" more")).unwrap();
    assert!(more.starts_with("+49"), "{screen:#?}");

    for _ in 0..40 {
        press(&mut flow, KeyCode::Down);
    }
    let screen = drawn(&mut flow, 30, 20).join("\n");
    assert!(screen.contains("Session 40 "), "{screen}");
    let clicked = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 5,
        row: flow
            .hits
            .iter()
            .find(|(_, row)| *row == 39)
            .unwrap()
            .0
            .bottom()
            - 1,
        modifiers: KeyModifiers::NONE,
    };
    assert!(flow.handle_mouse(clicked).is_none(), "a click selects");
    drawn(&mut flow, 30, 20);

    // A new turn moves every row down, and the same one is still selected.
    flow.set_running(list(
        json!({ "running": [turn("one", 1)], "needs_you": [] }),
    ));
    assert!(matches!(
        press(&mut flow, KeyCode::Enter),
        Some(Action::ResumeProgram { command, .. }) if command == "claude --resume s39"
    ));
    for _ in 0..600 {
        press(&mut flow, KeyCode::Down);
    }
    let screen = drawn(&mut flow, 30, 20).join("\n");
    assert!(screen.contains("Session 499"), "{screen}");
    assert!(!screen.contains(" more"), "{screen}");
}

#[test]
fn titles_cannot_move_the_cursor_and_no_size_panics() {
    let mut flow = FlowComponent::default();
    let mut odd = turn("\u{1b}[31mred\t界界界界界界界界界界界界界界", 3);
    odd["tool"] = json!("a\u{7}b");
    let entry = need(
        "failed:1",
        "failed",
        1,
        "It failed: \u{1b}]0;x\u{7} a very long reason",
    );
    flow.set_running(list(json!({ "running": [odd], "needs_you": [entry] })));
    flow.set_programs(programs(3));
    flow.host = serde_json::from_value(json!({ "available": true, "load1": 1.0 })).ok();
    for width in 1..50 {
        for height in 1..30 {
            for row in 0..5 {
                flow.select(row);
                let screen = drawn(&mut flow, width, height).join("\n");
                assert!(!screen.contains(['\u{1b}', '\u{7}']));
            }
        }
    }
}

#[test]
fn the_clock_asks_for_a_frame_only_when_a_label_changes() {
    let mut flow = FlowComponent::default();
    flow.set_running(list(
        json!({ "running": [turn("one", 125)], "needs_you": [] }),
    ));
    drawn(&mut flow, 30, 20);
    let now = Utc::now();
    flow.mark_clock_painted(now);
    assert!(!flow.clock_moved(now));
    assert!(flow.clock_moved(now + chrono::Duration::seconds(1)));
    // Past an hour the label counts minutes.
    let later = now + chrono::Duration::hours(2);
    flow.mark_clock_painted(later);
    let label = |now| {
        flow.list
            .running
            .iter()
            .map(Row::Turn)
            .next()
            .unwrap()
            .clock(now)
    };
    assert_eq!(label(later), "2h02");
}
