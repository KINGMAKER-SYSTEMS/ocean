use super::*;
use crate::shell::{
    client::tests::prepared_daemon,
    running::{NeedsYou, NoList, RunningList, RunningTurn},
};
use serde_json::{json, Value};

const CHAT: uuid::Uuid = uuid::Uuid::from_u128(7);

fn turns(value: Value) -> Vec<RunningTurn> {
    serde_json::from_value(value).unwrap()
}

fn needs(value: Value) -> Vec<NeedsYou> {
    serde_json::from_value(value).unwrap()
}

fn working(folder: &Path, started_ms: i64) -> Vec<RunningTurn> {
    turns(json!([{
        "turn": "t1", "chat": CHAT, "title": "Fix the build", "model": "glm-5.4",
        "folder": folder, "state": "running", "started_ms": started_ms, "tool": "bash",
    }]))
}

fn listed(running: Vec<RunningTurn>, needs_you: Vec<NeedsYou>) -> Action {
    Action::FlowRunning(Ok(RunningList {
        running,
        needs_you,
        helpers: Vec::new(),
    }))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[test]
fn a_running_turn_reveals_the_hidden_rail_by_its_title() {
    let mut app = offline_app();
    assert!(!app.show_tree);
    let work = listed(working(Path::new("/w/coast"), now_ms()), vec![]);
    assert!(app.action_repaints(&work));
    app.dispatch(work);
    assert!(app.flow_rail_visible());
    let screen = render_app_to_string(&mut app, 80, 24);
    assert!(screen.contains("FLOW"), "{screen}");
    assert!(screen.contains("● Fix the build"), "{screen}");
    assert!(screen.contains("glm-5.4 · bash · coast"), "{screen}");

    app.dispatch(listed(vec![], vec![]));
    assert!(app.flow_rail_visible(), "it stays until it is put away");
    app.dispatch(Action::Navigate(Nav::Files));
    app.dispatch(listed(working(Path::new("/w/coast"), now_ms()), vec![]));
    assert!(
        app.right_rail_mode == RightRailMode::Files,
        "a rail that somebody chose is not replaced"
    );
}

#[test]
fn a_rail_that_was_closed_stays_closed_until_flow_is_asked_for() {
    let mut app = offline_app();
    app.set_tree_visible_by_operator(false);
    app.dispatch(listed(working(Path::new("/w/coast"), now_ms()), vec![]));
    assert!(!app.show_tree);
    app.dispatch(Action::Navigate(Nav::Flow));
    assert!(app.flow_rail_visible());
    assert!(app.flow.focused);
}

#[tokio::test]
async fn enter_opens_the_chat_in_its_own_folder() {
    let mut app = offline_app();
    let first_root = PathBuf::from(&app.workspace_root);
    let folder = scratch_dir("flow open");
    app.dispatch(Action::Navigate(Nav::Flow));
    app.dispatch(listed(working(&folder, now_ms()), vec![]));
    app.on_crossterm(key_event(KeyCode::Enter));
    assert_eq!(app.session_id, Some(AgentSessionId(CHAT)));
    assert_eq!(PathBuf::from(&app.workspace_root), folder);
    assert!(app.center == Center::Chat && app.focus == Focus::Center);

    // The chat that is open already is not loaded again under its running turn.
    let binding = app.session_binding_generation;
    app.dispatch(Action::Navigate(Nav::Flow));
    app.on_crossterm(key_event(KeyCode::Enter));
    assert_eq!(app.session_binding_generation, binding);
    assert!(app.focus == Focus::Center);
    std::fs::remove_dir_all(first_root).unwrap();
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn an_opened_chat_is_seen_but_its_question_stays() {
    let entry = |id: &str, kind: &str, chat: uuid::Uuid| {
        json!({
            "id": id, "kind": kind, "chat": chat, "title": "t", "since_ms": 1, "text": "x",
        })
    };
    let answer = json!({ "ok": true, "running": [], "needs_you": [
        entry("asks", "question", CHAT),
        entry("failed", "failed", CHAT),
        entry("other", "failed", uuid::Uuid::from_u128(8)),
        entry("silent", "stuck", CHAT),
    ]});
    let ok = json!({ "ok": true }).to_string();
    let answers = [answer.to_string(), ok.clone(), ok].map(|body| ("200 OK", body));
    let (client, server) = prepared_daemon(answers.to_vec()).await;
    client
        .see_chat(AgentSessionId(CHAT), &FlowPoll::default())
        .await;
    let requests = server.await.unwrap();
    assert_eq!(requests[0].0, "GET /v1/running HTTP/1.1");
    let seen = "POST /v1/running/seen HTTP/1.1".to_owned();
    assert_eq!(requests[1], (seen.clone(), json!({ "id": "failed" })));
    assert_eq!(requests[2], (seen, json!({ "id": "silent" })));
}

#[tokio::test]
async fn the_chat_on_screen_is_no_news_and_seen_when_somebody_touches_the_terminal() {
    let entry = |id: &str, kind: &str, chat: u128| {
        json!({
            "id": id, "kind": kind, "chat": uuid::Uuid::from_u128(chat), "title": "t",
            "since_ms": 1, "text": "x",
        })
    };
    let mine = [entry("failed", "failed", 7), entry("silent", "stuck", 7)];
    let answer = json!({ "ok": true, "running": [], "needs_you": mine });
    let ok = json!({ "ok": true }).to_string();
    let answers = [answer.to_string(), ok.clone(), ok].map(|body| ("200 OK", body));
    let (client, server) = prepared_daemon(answers.to_vec()).await;
    let mut app = offline_app();
    app.client = client;
    app.session_id = Some(AgentSessionId(CHAT));
    app.dispatch(listed(vec![], vec![]));
    let ended = listed(vec![], needs(json!(mine)));
    app.dispatch(ended.clone());
    assert!(!app.show_tree, "the chat shows it already");
    app.on_input(CrosstermEvent::Resize(80, 24));
    assert!(!app.action_repaints(&ended), "nobody was there to see it");

    app.on_input(key_event(KeyCode::Char('a')));
    let requests = server.await.unwrap();
    let seen = "POST /v1/running/seen HTTP/1.1".to_owned();
    assert_eq!(requests[1], (seen.clone(), json!({ "id": "failed" })));
    assert_eq!(requests[2], (seen, json!({ "id": "silent" })));
    assert!(
        !app.flow.forget_open_chat(),
        "the next key asks for nothing"
    );

    // Its question and another chat's failure are news.
    app.dispatch(listed(vec![], needs(json!([entry("asks", "question", 7)]))));
    assert!(app.flow_rail_visible());
    app.show_tree = false;
    app.dispatch(listed(vec![], needs(json!([entry("other", "failed", 8)]))));
    assert!(app.flow_rail_visible());
    // So is this chat's while another center covers it.
    app.show_tree = false;
    app.center = Center::WorkflowGraph;
    app.dispatch(listed(vec![], needs(json!(mine))));
    assert!(app.flow_rail_visible());
}

#[tokio::test]
async fn an_older_daemon_answers_404_and_the_rail_says_so() {
    let answers = vec![("404 Not Found", String::new()), ("200 OK", "[]".into())];
    let (client, _server) = prepared_daemon(answers).await;
    assert_eq!(client.running().await, Err(NoList::Older));
    assert_eq!(client.running().await, Err(NoList::Unreachable));

    let mut app = offline_app();
    app.dispatch(Action::Navigate(Nav::Flow));
    app.dispatch(Action::FlowRunning(Err(NoList::Older)));
    let screen = render_app_to_string(&mut app, 80, 24);
    assert!(screen.contains("This daemon is older"), "{screen}");
    assert!(app.status.is_empty(), "no notice on every poll");
    app.on_crossterm(key_event(KeyCode::Char('g')));
    assert!(app.center == Center::WorkflowGraph);
    assert!(app.flow_rail_visible(), "the rail stays beside the graph");
}

#[test]
fn only_a_daemon_of_this_computer_is_asked_for_other_programs() {
    for (url, here) in [
        ("http://127.0.0.1:4780", true),
        ("http://localhost:4780", true),
        ("http://[::1]:4780", true),
        ("https://ocean.example", false),
        ("http://10.0.0.7:4780", false),
    ] {
        let client = DaemonClient::new(url).unwrap();
        assert_eq!(client.is_on_this_computer(), here, "{url}");
    }
}

fn program(folder: &Path, command: &str) -> Action {
    Action::FlowPrograms(
        serde_json::from_value(json!([{
            "program": "codex", "id": "s1", "title": "Port the parser", "folder": folder,
            "updated_ms": now_ms(), "active": true, "resume": command,
        }]))
        .unwrap(),
    )
}

#[cfg(unix)]
#[tokio::test]
async fn another_programs_session_goes_on_in_the_terminal_in_front_of_an_open_shell() {
    let mut app = offline_app();
    let first_root = PathBuf::from(&app.workspace_root);
    let folder = scratch_dir("flow program");
    std::fs::write(folder.join("proof"), "it runs here").unwrap();
    app.dispatch(Action::Navigate(Nav::Terminal));
    app.dispatch(listed(vec![], vec![]));
    app.dispatch(program(&folder, "cat proof; sleep 1; exit"));
    app.dispatch(Action::Navigate(Nav::Flow));
    render_app_to_string(&mut app, 120, 40);
    app.on_crossterm(key_event(KeyCode::Enter));
    assert!(app.focus == Focus::Term && app.show_term);

    let end = Instant::now() + Duration::from_secs(20);
    let mut screen = String::new();
    let mut ran = false;
    while Instant::now() < end {
        app.on_tick(Instant::now(), chrono::Utc::now());
        screen = render_app_to_string(&mut app, 120, 40);
        ran |= screen.contains("it runs here");
        if !screen.contains("exit goes back") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(ran, "{screen}");
    assert!(app.pty.is_active(), "the first shell is back: {screen}");
    std::fs::remove_dir_all(first_root).unwrap();
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_folder_that_is_gone_opens_no_shell() {
    let mut app = offline_app();
    app.dispatch(Action::Navigate(Nav::Flow));
    app.dispatch(listed(vec![], vec![]));
    app.dispatch(program(Path::new("/no/such/folder"), "codex resume s1"));
    app.on_crossterm(key_event(KeyCode::Enter));
    assert!(!app.pty.is_active());
    assert!(app.status.contains("the folder is gone"), "{}", app.status);
}

#[tokio::test]
async fn the_event_stream_asks_for_the_question_of_a_chat_that_was_opened() {
    let events = "id: 1\ndata: {}\n\n".to_owned();
    let waiting = json!({ "ok": true, "permissions": [] }).to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client = DaemonClient::new(&format!("http://{address}")).unwrap();
    let (actions, mut seen) = mpsc::unbounded_channel();
    client.spawn_global_event_stream(actions);
    client.refresh_permissions();
    let server = async {
        use crate::shell::client::tests::read_http_request;
        use tokio::io::AsyncWriteExt;
        let (mut stream, _) = listener.accept().await.unwrap();
        read_http_request(&mut stream).await;
        // The stream stays open, so nothing but the opened chat asks.
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
        let head = format!("{head}{events}");
        stream.write_all(head.as_bytes()).await.unwrap();
        let (mut asked, _) = listener.accept().await.unwrap();
        let (line, _) = read_http_request(&mut asked).await;
        assert_eq!(line, "GET /v1/permissions HTTP/1.1");
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}", waiting.len());
        let reply = format!("{head}\r\n\r\n{waiting}");
        asked.write_all(reply.as_bytes()).await.unwrap();
        let action = seen.recv().await;
        assert!(matches!(action, Some(Action::PendingPermissions(_))));
        drop(stream);
    };
    tokio::time::timeout(Duration::from_secs(20), server)
        .await
        .expect("nobody asked");
}

#[tokio::test]
async fn flow_rail_repaints_only_when_its_elapsed_labels_change() {
    let (start, wall) = (Instant::now(), chrono::Utc::now());
    let mut app = quiet_app(start);
    let started = |ago: chrono::Duration| (wall - ago).timestamp_millis();
    let coast = Path::new("/w/coast");

    // Under an hour the label counts seconds (`30m05`): once a second.
    let half_an_hour = started(chrono::Duration::minutes(30));
    app.dispatch(listed(working(coast, half_an_hour), vec![]));
    render_app_to_string(&mut app, 100, 30);
    app.flow.mark_clock_painted(wall);
    let frames = painted_frames(&mut app, start, wall, Duration::from_secs(10));
    assert!((9..=10).contains(&frames), "{frames} frames in 10 s");

    // Past an hour it counts minutes (`2h00`): a long run must not repaint an
    // unchanged label every second.
    let two_hours = started(chrono::Duration::seconds(2 * 3600 + 15));
    app.dispatch(listed(working(coast, two_hours), vec![]));
    app.flow.mark_clock_painted(wall);
    app.last_frame_at = start;
    app.last_tree_scan = start;
    let frames = painted_frames(&mut app, start, wall, Duration::from_secs(60));
    assert!(
        (1..=3).contains(&frames),
        "the `2h01` flip plus at most the half-minute age refresh: {frames} in 60 s"
    );
    std::fs::remove_dir_all(&app.workspace_root).unwrap();
}

#[tokio::test]
async fn the_clock_of_a_running_call_repaints_while_the_rail_is_hidden() {
    let (start, wall) = (Instant::now(), chrono::Utc::now());
    let mut app = quiet_app(start);
    let (session_id, turn_id) = (AgentSessionId(CHAT), ocean_agent_sdk::AgentTurnId::new_v4());
    app.dispatch(Action::SessionBound(session_id));
    let turn = AgentTurnEvent::TurnStarted {
        session_id,
        turn_id,
        model: None,
    };
    // Half a second of room, so that a slow test paints the same second.
    let started_at_ms = wall.timestamp_millis() - 42_500;
    let call = AgentTurnEvent::ToolCallStarted {
        session_id,
        turn_id,
        call: ocean_agent_sdk::ToolCall {
            id: ocean_agent_sdk::ToolCallId::new_v4(),
            name: "bash".into(),
            args_json: Value::Null,
        },
        started_at_ms: Some(started_at_ms.unsigned_abs()),
    };
    for event in [turn, call] {
        app.dispatch(Action::AgentEvent(Box::new(event)));
    }
    app.status.clear();
    assert!(!app.flow_rail_visible());
    let screen = render_app_to_string(&mut app, 100, 30);
    assert!(screen.contains("running 42s"), "{screen}");

    app.last_frame_at = start;
    let second = Duration::from_secs(1);
    assert!(!app.on_tick(start + second, wall));
    let later = wall + chrono::Duration::seconds(1);
    assert!(app.on_tick(start + 2 * second, later));
    std::fs::remove_dir_all(&app.workspace_root).unwrap();
}

#[test]
fn a_poll_with_the_same_list_does_not_repaint() {
    let mut app = offline_app();
    let entry = needs(json!([{
        "id": "a", "kind": "failed", "chat": CHAT, "title": "t", "since_ms": 1, "text": "x",
    }]));
    let answer = listed(vec![], entry);
    assert!(app.action_repaints(&answer));
    app.dispatch(answer.clone());
    assert!(!app.action_repaints(&answer));
}

/// Below the chat that sent it, and below no other.
#[test]
fn the_open_chat_shows_its_helpers() {
    let mut app = offline_app();
    app.session_id = Some(ocean_agent_sdk::AgentSessionId(CHAT));
    app.center = Center::Chat;
    let id = uuid::Uuid::from_u128(0x91aa << 112);
    let list = |chat: uuid::Uuid| {
        let list = json!({
            "running": [], "needs_you": [],
            "helpers": [{ "id": id, "chat": chat, "title": "reader: count", "doing": "thinks" }],
        });
        Action::FlowRunning(Ok(serde_json::from_value(list).unwrap()))
    };
    let line = "reader: count · thinks · /stop 91aa";
    app.dispatch(list(CHAT));
    let screen = render_app_to_string(&mut app, 120, 30);
    assert!(screen.contains(line), "{screen}");
    app.dispatch(list(id));
    let screen = render_app_to_string(&mut app, 120, 30);
    assert!(!screen.contains(line), "{screen}");
}
