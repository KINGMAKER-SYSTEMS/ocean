use std::{fs::OpenOptions, net::SocketAddr};

use axum::{body::Body, extract::ConnectInfo};

use super::*;

/// A home folder with invented sessions, last changed relative to `now`.
struct Home {
    dir: tempfile::TempDir,
    now: SystemTime,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            now: SystemTime::now(),
        }
    }

    fn write(&self, file: &str, age_secs: u64, lines: &[Value]) -> PathBuf {
        let path = self.dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        fs::write(&path, text).unwrap();
        self.touch(&path, age_secs);
        path
    }

    fn touch(&self, path: &Path, age_secs: u64) {
        let file = OpenOptions::new().append(true).open(path).unwrap();
        file.set_modified(self.now - Duration::from_secs(age_secs))
            .unwrap();
    }

    fn codex(&self, day: &str, id: &str, age_secs: u64, lines: &[Value]) -> PathBuf {
        self.write(
            &format!(".codex/sessions/{day}/rollout-{id}.jsonl"),
            age_secs,
            lines,
        )
    }

    fn sessions(&self) -> Vec<HostSession> {
        self.sessions_with(&mut SeenFiles::new())
    }

    fn sessions_with(&self, seen: &mut SeenFiles) -> Vec<HostSession> {
        sessions(self.dir.path(), self.now, seen)
    }
}

fn claude_says(cwd: &str, content: Value) -> Value {
    json!({"type": "user", "cwd": cwd, "isSidechain": false,
           "message": {"role": "user", "content": content}})
}

fn custom_title(name: &str) -> Value {
    json!({"type": "custom-title", "customTitle": name})
}

fn ai_title(name: &str) -> Value {
    json!({"type": "ai-title", "aiTitle": name})
}

fn codex_meta(id: &str, cwd: &str) -> Value {
    json!({"type": "session_meta",
           "payload": {"id": id, "cwd": cwd, "source": "cli", "thread_source": "user"}})
}

fn codex_says(text: &str) -> Value {
    json!({"type": "response_item",
           "payload": {"type": "message", "role": "user",
                       "content": [{"type": "input_text", "text": text}]}})
}

fn ids(sessions: &[HostSession]) -> Vec<&str> {
    sessions.iter().map(|session| session.id.as_str()).collect()
}

#[test]
fn each_program_is_listed_with_its_recorded_folder_and_resume_command() {
    let home = Home::new();
    // Claude Code and Pi write the space, the dash and the slash alike.
    home.write(
        ".claude/projects/-work-paper-boats/c-1.jsonl",
        300,
        &[
            json!({"type": "queue-operation"}),
            claude_says("/work/paper boats", json!("Fold the first boat")),
        ],
    );
    home.codex(
        "2026/01/02",
        "x-1",
        200,
        &[
            codex_meta("x-1", "/work/kite shop"),
            codex_says("Cut the tail"),
        ],
    );
    home.write(
        ".pi/agent/sessions/--work-tea-house--/2026_p-1.jsonl",
        10,
        &[
            json!({"type": "session", "id": "p-1", "cwd": "/work/tea house"}),
            json!({"type": "message", "message": {"role": "user",
                   "content": [{"type": "text", "text": "Boil\n  the\u{1b} water"}]}}),
        ],
    );

    let listed = serde_json::to_value(home.sessions()).unwrap();
    let changed = |age: u64| {
        let since = (home.now - Duration::from_secs(age))
            .duration_since(UNIX_EPOCH)
            .unwrap();
        since.as_millis() as u64
    };
    assert_eq!(
        listed,
        json!([
            {"program": "pi", "id": "p-1", "title": "Boil the water",
             "folder": "/work/tea house", "updated_ms": changed(10), "active": true,
             "resume": "pi --session p-1"},
            {"program": "codex", "id": "x-1", "title": "Cut the tail",
             "folder": "/work/kite shop", "updated_ms": changed(200), "active": false,
             "resume": "codex resume x-1"},
            {"program": "claude", "id": "c-1", "title": "Fold the first boat",
             "folder": "/work/paper boats", "updated_ms": changed(300), "active": false,
             "resume": "claude --resume c-1"},
        ])
    );
}

#[test]
fn the_newest_codex_session_is_found_behind_five_thousand_old_ones() {
    let home = Home::new();
    for number in 0..5_000 {
        let id = format!("old-{number}");
        home.codex(
            &format!("2025/{:02}/{:02}", 1 + number % 12, 1 + number % 28),
            &id,
            100_000 + number,
            &[codex_meta(&id, "/work"), codex_says("Old")],
        );
    }
    // It was started before all others and continued just now.
    home.codex(
        "2024/01/01",
        "newest",
        5,
        &[codex_meta("newest", "/work"), codex_says("New")],
    );

    let sessions = home.sessions();
    assert_eq!(sessions.len(), MAX_SESSIONS);
    assert_eq!(ids(&sessions[..3]), ["newest", "old-0", "old-1"]);
}

#[test]
fn sessions_nobody_can_go_on_with_are_left_out_and_not_counted() {
    let home = Home::new();
    home.codex(
        "2026/01/01",
        "mine",
        9_000,
        &[
            codex_meta("mine", "/work/factory/other"),
            codex_says("Mine"),
        ],
    );
    for number in 0..MAX_SESSIONS as u64 {
        let id = format!("skip-{number}");
        let mut meta = codex_meta(&id, "/work");
        match number % 4 {
            0 => meta["payload"]["cwd"] = json!("/home/ada/factory/worktrees/acme/web/7"),
            1 => meta["payload"]["cwd"] = json!("/home/ada/factory/scratch/usage"),
            2 => meta["payload"]["thread_source"] = json!("subagent"),
            _ => meta["payload"]["source"] = json!({"subagent": "review"}),
        }
        home.codex("2026/01/02", &id, number, &[meta, codex_says("Skip")]);
    }
    let mut helper = claude_says("/work", json!("Look around"));
    helper["isSidechain"] = json!(true);
    home.write(".claude/projects/-work/agent-1.jsonl", 1, &[helper]);
    let mut one_off = claude_says("/work", json!("Count the words"));
    one_off["entrypoint"] = json!("sdk-cli");
    home.write(".claude/projects/-work/one-off.jsonl", 1, &[one_off]);
    home.write(".claude/projects/-work/no-folder.jsonl", 1, &[json!({})]);
    for id in ["x; true", "--help", ""] {
        let meta = codex_meta(id, "/work");
        home.codex("2026/01/03", &format!("bad{id}"), 1, &[meta]);
    }

    assert_eq!(ids(&home.sessions()), ["mine"]);
}

#[test]
fn a_title_is_the_given_name_or_the_first_typed_words() {
    let home = Home::new();
    let title = |lines: &[Value]| {
        home.write(".claude/projects/-work/c.jsonl", 0, lines);
        home.sessions().remove(0).title
    };
    let says = |content| claude_says("/work", content);

    let mut meta = says(json!("Written by the program"));
    meta["isMeta"] = json!(true);
    let answer = json!({"type": "assistant",
                        "message": {"role": "assistant", "content": "An answer"}});
    let tool = says(json!([{"type": "tool_result", "content": "Output"}]));
    let command = says(json!(
        "<command-name>/x</command-name>\n<command-args></command-args>"
    ));
    let mixed = says(json!([
        {"type": "text", "text": "<system-reminder kind=\"a\">Rules</system-reminder>"},
        {"type": "text", "text": "<note>Hm</note> Plant <b>two</b> trees"},
    ]));
    assert_eq!(
        title(&[meta, answer, tool, command.clone(), mixed]).as_deref(),
        Some("Plant <b>two</b> trees")
    );
    assert_eq!(
        title(&[says(json!("<br> breaks the page"))]).as_deref(),
        Some("<br> breaks the page")
    );
    assert_eq!(
        title(&[says(json!("Plant")), ai_title("Trees")]).as_deref(),
        Some("Trees")
    );
    assert_eq!(
        title(&[
            says(json!("Plant")),
            custom_title("Orchard"),
            custom_title("Pear orchard"),
            ai_title("Trees"),
        ])
        .as_deref(),
        Some("Pear orchard"),
        "the user's last name counts before the program's"
    );
    assert_eq!(title(&[command]), None);
    assert_eq!(
        title(&[says(json!("ä".repeat(MAX_TITLE_CHARS + 1)))]),
        Some(format!("{}…", "ä".repeat(MAX_TITLE_CHARS)))
    );
}

/// Names stand anywhere in a file. One at either end is found, however much
/// lies between them, and the last one counts.
#[test]
fn a_name_is_found_at_both_ends_of_a_long_session() {
    let home = Home::new();
    let filler = json!({"type": "message", "message": {"role": "assistant",
                        "content": "x".repeat(3 * END_BYTES as usize / 2)}});
    let name = |name| json!({"type": "session_info", "name": name});
    let title = |later: &[Value]| {
        let mut lines = vec![
            json!({"type": "session", "id": "p", "cwd": "/work"}),
            json!({"type": "message", "message": {"role": "user", "content": "First words"}}),
            name("Old"),
            filler.clone(),
            filler.clone(),
        ];
        lines.extend_from_slice(later);
        home.write(".pi/agent/sessions/--work--/p.jsonl", 0, &lines);
        home.sessions().remove(0).title.unwrap()
    };
    assert_eq!(title(&[]), "Old");
    assert_eq!(title(&[name("New"), json!({"type": "message"})]), "New");
}

/// Claude Code moves the file along to the new folder's project and no longer
/// finds the session from the old one.
#[test]
fn a_moved_session_is_listed_in_the_folder_it_was_last_moved_to() {
    let home = Home::new();
    let folder = |later: &[Value]| {
        let mut lines = vec![claude_says("/work/old place", json!("Hang the lamp"))];
        lines.extend_from_slice(later);
        home.write(".claude/projects/-work-new-place/c.jsonl", 0, &lines);
        home.sessions().pop().map(|session| session.folder)
    };
    let moved = |to| json!({"type": "relocated", "relocatedCwd": to});
    let filler = claude_says("/work/old place", json!("x".repeat(END_BYTES as usize)));

    let moves = [moved("/work/hall"), moved("/work/new place")];
    assert_eq!(folder(&moves).as_deref(), Some("/work/new place"));
    // A later message from another folder does not move the session.
    let far = [moved("/work/hall"), filler, moved("/work/new place")];
    let far = [&far[..], &[claude_says("/work/shed", json!("Look"))]].concat();
    assert_eq!(folder(&far).as_deref(), Some("/work/new place"));
    assert_eq!(folder(&[moved("/home/ada/factory/scratch/usage")]), None);
}

#[test]
fn a_session_kept_in_two_folders_is_listed_once_as_it_was_last() {
    let home = Home::new();
    for (project, age, words) in [("-work-old", 60, "Before"), ("-work-new", 5, "After")] {
        let lines = [claude_says("/work", json!(words))];
        home.write(&format!(".claude/projects/{project}/c.jsonl"), age, &lines);
    }
    home.codex(
        "2026/12/24",
        "c",
        1,
        &[codex_meta("c", "/work"), codex_says("Mine")],
    );
    let listed = home.sessions();
    let titles: Vec<_> = listed.iter().filter_map(|s| s.title.as_deref()).collect();
    assert_eq!(titles, ["Mine", "After"]);
}

/// Claude Code keeps a pasted picture and the folder on the same line.
#[test]
fn a_session_that_begins_with_a_large_picture_is_listed() {
    let home = Home::new();
    let picture = "A".repeat(HEAD_BYTES as usize + 1);
    let says = claude_says(
        "/work",
        json!([
            {"type": "image", "source": {"type": "base64", "data": picture}},
            {"type": "text", "text": "Trace the coast"},
        ]),
    );
    home.write(".claude/projects/-work/c.jsonl", 0, &[says]);
    let listed = home.sessions().remove(0);
    assert_eq!(listed.folder, "/work");
    assert_eq!(listed.title.as_deref(), Some("Trace the coast"));
}

#[test]
fn codex_titles_follow_the_last_name_in_its_index() {
    let home = Home::new();
    home.codex(
        "2026/01/01",
        "a",
        1,
        &[
            codex_meta("a", "/work"),
            codex_says("# AGENTS.md instructions for /work\n\nBe kind"),
            codex_says("<environment_context>\n</environment_context>"),
            codex_says("Typed words"),
        ],
    );
    let mut seen = SeenFiles::new();
    let mut title = || home.sessions_with(&mut seen).remove(0).title.unwrap();
    assert_eq!(title(), "Typed words");

    home.write(
        ".codex/session_index.jsonl",
        1,
        &[
            json!({"id": "a", "thread_name": "First name"}),
            json!({"id": "a", "thread_name": "Second name"}),
        ],
    );
    assert_eq!(title(), "Second name");
}

#[test]
fn a_file_is_read_again_only_when_its_size_or_time_changed() {
    let home = Home::new();
    let file = ".claude/projects/-work/c.jsonl";
    let write = |age, words: &str| home.write(file, age, &[claude_says("/work", json!(words))]);
    let mut seen = SeenFiles::new();
    let mut title = || home.sessions_with(&mut seen).remove(0).title.unwrap();

    write(50, "Red");
    assert_eq!(title(), "Red");
    write(50, "Tan");
    assert_eq!(title(), "Red", "same size and time: not read");
    write(40, "Tan");
    assert_eq!(title(), "Tan");
    write(40, "Green");
    assert_eq!(title(), "Green");

    fs::remove_file(home.dir.path().join(file)).unwrap();
    assert!(home.sessions_with(&mut seen).is_empty());
    assert!(seen.is_empty(), "a removed file is forgotten");
}

#[test]
fn a_session_is_active_for_ninety_seconds_after_its_last_change() {
    let home = Home::new();
    let path = home.write(
        ".claude/projects/-work/c.jsonl",
        90,
        &[claude_says("/work", json!("Hello"))],
    );
    assert!(home.sessions()[0].active);
    home.touch(&path, 91);
    assert!(!home.sessions()[0].active);
}

#[tokio::test]
async fn a_caller_on_another_computer_gets_no_answer() {
    let peer: SocketAddr = "192.0.2.8:5".parse().unwrap();
    let request = Request::get("/v1/host-sessions")
        .header("host", "127.0.0.1:4780")
        .extension(ConnectInfo(peer))
        .body(Body::empty())
        .unwrap();
    let response = list(request).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"ok": false, "code": "not_this_computer"})
    );
}
