use super::*;
use crate::shell::client::JobWait;
use crossterm::event::KeyModifiers;
use ocean_core::{CacheTokens, ContextParts, DiffBase, LineCounts};
use ratatui::{backend::TestBackend, Terminal};
use serde_json::{json, Value};

const MINUTE_MS: i64 = 60_000;

fn panel(topic: Topic, answer: Answer) -> Panel {
    let mut panel = Panel::new(topic, 1, PathBuf::from("/home/ada"));
    panel.answered(1, &Ok(Arc::new(answer)));
    panel
}

fn rules(files: Vec<RulesFile>, untrusted_skills: Option<UntrustedSkills>) -> FolderRules {
    FolderRules {
        files,
        untrusted_skills,
    }
}

fn draw(panel: &mut Panel, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| panel.draw(frame)).unwrap();
    terminal
}

/// The rows of the panel as they are on screen, without its side borders.
fn screen(panel: &mut Panel, width: u16, height: u16) -> Vec<String> {
    let terminal = draw(panel, width, height);
    let buffer = terminal.backend().buffer();
    let area = panel.area;
    (area.top()..area.bottom())
        .map(|y| {
            let cells = (area.left() + 1..area.right() - 1).map(|x| buffer[(x, y)].symbol());
            cells.collect::<String>().trim_end().to_string()
        })
        .collect()
}

fn press(panel: &mut Panel, code: KeyCode) -> bool {
    panel.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn breakdown() -> ContextBreakdown {
    ContextBreakdown {
        measured_ms: chrono::Utc::now().timestamp_millis() - 5 * MINUTE_MS,
        model: "claude-sonnet-4-6".into(),
        context_window: 200_000,
        prompt_tokens: 99_000,
        reply_tokens: 1_000,
        counted: true,
        cache: Some(CacheTokens {
            read: 74_250,
            written: 990,
        }),
        parts: ContextParts {
            system: 4_000,
            rules: 9_600,
            tools: 11_000,
            conversation: 18_400,
            tool_use: 56_000,
            images: 0,
        },
        bytes_per_token: 3.7,
        tools_offered: 31,
        tools_total: 48,
        messages_sent: 46,
        messages_total: 52,
    }
}

#[test]
fn context_tells_exact_numbers_from_estimates() {
    let mut open = panel(Topic::Context, Answer::Context(Some(breakdown())));
    let rows = screen(&mut open, 100, 40);
    let shown = rows.join("\n");
    for row in [
        " claude-sonnet-4-6",
        " 100,000 of 200,000 tokens, 50%",
        " █ System prompt     ~4,000    2%",
        " █ Rules files       ~9,600    4%",
        " █ Tools            ~11,000    5%  31 of 48 offered",
        " █ Conversation     ~18,400    9%  46 of 52 messages",
        " █ Tool use         ~56,000   28%  calls and results",
        " █ Last answer        1,000   <1%",
        " ░ Free             100,000   50%",
        "   From cache        74,250   75%  of the prompt",
        "   New in cache         990    1%  of the prompt",
        " Counted by the provider 5m ago. It counts a prompt as a whole, so Ocean",
    ] {
        assert!(rows.iter().any(|shown| shown == row), "{row}\n{shown}");
    }
    assert!(!shown.contains("Images"), "{shown}");
    // Half of the window is in use, and so is half of the bar.
    let bar = rows.iter().find(|row| row.contains("██")).unwrap();
    assert_eq!(bar.matches('█').count(), 36, "{bar}");
    assert_eq!(bar.matches('░').count(), 36, "{bar}");
}

#[test]
fn context_marks_every_number_the_provider_has_not_counted() {
    let mut estimate = breakdown();
    estimate.counted = false;
    estimate.cache = None;
    let mut open = panel(Topic::Context, Answer::Context(Some(estimate)));
    let shown = screen(&mut open, 100, 40).join("\n");
    for text in [
        "~100,000 of 200,000 tokens",
        "Last answer       ~1,000",
        "Free            ~100,000",
        "the provider has not counted this prompt",
    ] {
        assert!(shown.contains(text), "{text}\n{shown}");
    }
    assert!(!shown.contains("cache"), "{shown}");

    let mut silent = breakdown();
    silent.cache = None;
    let mut open = panel(Topic::Context, Answer::Context(Some(silent)));
    let shown = screen(&mut open, 100, 40).join("\n");
    assert!(shown.contains("reported no use of its cache"), "{shown}");

    let mut open = panel(Topic::Context, Answer::Context(None));
    let shown = screen(&mut open, 100, 40).join("\n");
    assert!(shown.contains("Not measured yet."), "{shown}");
}

#[test]
fn context_keeps_its_numbers_in_the_smallest_window() {
    let mut open = panel(Topic::Context, Answer::Context(Some(breakdown())));
    let rows = screen(&mut open, 40, 40);
    let tools = " █ Tools            ~11,000    5%";
    assert!(rows.iter().any(|row| row == tools), "{rows:#?}");

    // A model of unknown window size still has its counts.
    let mut unknown = breakdown();
    unknown.context_window = 0;
    let mut open = panel(Topic::Context, Answer::Context(Some(unknown)));
    let rows = screen(&mut open, 100, 40);
    assert!(rows.iter().any(|row| row == " 100,000 tokens"), "{rows:#?}");
    assert!(!rows.iter().any(|row| row.contains("Free")), "{rows:#?}");
}

fn changed(path: &str, by_session: bool, (added, removed): (u64, u64), patch: String) -> DiffFile {
    DiffFile {
        path: path.into(),
        renamed_from: None,
        change: FileChange::Modified,
        by_session,
        lines: Some(LineCounts { added, removed }),
        patch,
        note: None,
    }
}

fn diff(files: Vec<DiffFile>) -> SessionDiff {
    SessionDiff {
        root: "/home/ada/repo".into(),
        base: Some(DiffBase {
            commit: "0123456789abcdef".into(),
            session_start: true,
        }),
        files,
        notes: Vec::new(),
    }
}

#[test]
fn changes_list_the_files_before_their_patches() {
    let long = format!("+{}end", "word ".repeat(40));
    let mut renamed = changed("b.rs", true, (0, 0), String::new());
    renamed.renamed_from = Some("a.rs".into());
    renamed.lines = None;
    renamed.note = Some("a binary file".into());
    let mut diff = diff(vec![
        changed(
            "src/lib.rs",
            true,
            (12, 3),
            format!("@@ -1 +1 @@\n-\told\x1b[31m\n{long}\n"),
        ),
        renamed,
        changed("Cargo.lock", false, (4, 0), "@@ -9 +9 @@\n+x\n".into()),
    ]);
    diff.notes = vec!["Left out: 2 other changed files.".into()];
    let mut open = panel(Topic::Changes, Answer::Changes(diff.into()));
    let rows = screen(&mut open, 100, 40);
    assert_eq!(
        rows[1..15],
        [
            " ~/repo, since the session started at 0123456789",
            " 3 files changed  +16  -3",
            " Left out: 2 other changed files.",
            "",
            " M +12 -3  src/lib.rs",
            " M         b.rs  was a.rs  a binary file",
            "",
            " Changed since it started, but not among its recorded edits:",
            " M +4   Cargo.lock",
            "",
            " src/lib.rs",
            "     ┆ @@ -1 +1 @@",
            // A tab cannot move the cells after it, nor a color code the cursor.
            "     -     old[31m",
            &format!("     + {}", "word ".repeat(17).trim_end()),
        ]
    );
    // The rest of a long line stands under it, without another sign.
    assert!(rows[15].starts_with("       word word"), "{rows:#?}");
    assert!(
        rows.iter().any(|row| row.ends_with("word end")),
        "{rows:#?}"
    );
    assert_eq!(
        rows[rows.len() - 4..rows.len() - 1],
        [" Cargo.lock", "     ┆ @@ -9 +9 @@", "     + x"]
    );
}

#[test]
fn changes_scroll_row_by_row_and_file_by_file() {
    let files = [("one.rs", 30), ("two.rs", 30), ("three.rs", 5)].map(|(name, lines)| {
        let patch = (0..lines).map(|n| format!("+{name} {n}\n")).collect();
        changed(name, true, (lines, 0), patch)
    });
    let mut open = panel(Topic::Changes, Answer::Changes(diff(files.to_vec()).into()));
    let rows = screen(&mut open, 80, 24);
    assert_eq!(rows[0].trim_matches('─'), " CHANGES ");
    assert_eq!(rows[19].trim_matches('─'), " 1-18 of 77");

    press(&mut open, KeyCode::Right);
    assert_eq!(screen(&mut open, 80, 24)[1], " one.rs");
    press(&mut open, KeyCode::Right);
    // The title says whose patch is at the top.
    let rows = screen(&mut open, 80, 24);
    assert_eq!(rows[0].trim_matches('─'), " CHANGES · two.rs ");
    assert_eq!(rows[1], " two.rs");
    press(&mut open, KeyCode::Down);
    let rows = screen(&mut open, 80, 24);
    assert_eq!(rows[0].trim_matches('─'), " CHANGES · two.rs ");
    assert_eq!(rows[1], "     + two.rs 0");
    press(&mut open, KeyCode::Left);
    press(&mut open, KeyCode::Left);
    assert_eq!(screen(&mut open, 80, 24)[1], " one.rs");
    press(&mut open, KeyCode::Left);
    assert_eq!(open.scroll, 0);

    press(&mut open, KeyCode::Char('j'));
    press(&mut open, KeyCode::Char('j'));
    press(&mut open, KeyCode::Char('k'));
    assert_eq!(open.scroll, 1);
    press(&mut open, KeyCode::Home);
    press(&mut open, KeyCode::PageDown);
    assert_eq!(open.scroll, 18);
    press(&mut open, KeyCode::PageUp);
    press(&mut open, KeyCode::Up);
    assert_eq!(open.scroll, 0);
    // The last file comes to the top too, short as it is.
    press(&mut open, KeyCode::End);
    let rows = screen(&mut open, 80, 24);
    assert_eq!(rows[1], " three.rs");
    assert_eq!(rows[6], "     + three.rs 4");
    assert_eq!(rows[19].trim_matches('─'), " 72-77 of 77");
    press(&mut open, KeyCode::Down);
    assert_eq!(open.scroll, 71);
    press(&mut open, KeyCode::Left);
    assert_eq!(screen(&mut open, 80, 24)[1], " two.rs");
    press(&mut open, KeyCode::Right);
    assert_eq!(open.scroll, 71);
    press(&mut open, KeyCode::Home);
    assert_eq!(open.scroll, 0);

    // A window that grows to hold every row has nothing left to scroll.
    press(&mut open, KeyCode::End);
    screen(&mut open, 80, 200);
    assert_eq!(open.scroll, 0);
}

#[test]
fn changes_say_when_there_are_none() {
    let mut open = panel(Topic::Changes, Answer::Changes(diff(Vec::new()).into()));
    let rows = screen(&mut open, 100, 40);
    assert_eq!(rows[2], " No files changed");

    let nowhere = SessionDiff {
        notes: vec!["This session has no folder.".into()],
        ..SessionDiff::default()
    };
    let mut open = panel(Topic::Changes, Answer::Changes(nowhere.into()));
    let rows = screen(&mut open, 100, 40);
    assert_eq!(rows[1..rows.len() - 1], [" This session has no folder."]);
}

#[test]
fn rules_come_in_order_with_sizes_and_problems() {
    let file = |path: &str, bytes, loaded_bytes, problem: Option<&str>| RulesFile {
        path: path.into(),
        bytes,
        loaded_bytes,
        problem: problem.map(str::to_string),
    };
    let files = vec![
        file("/home/ada/repo/crates/AGENTS.md", 2_048, 2_048, None),
        file(
            "/home/ada/repo/AGENTS.md",
            90_000,
            65_536,
            Some("only the first 64 KiB are loaded"),
        ),
        file("/srv/private", 0, 0, Some("permission denied")),
    ];
    let mut open = panel(Topic::Rules, Answer::Rules(rules(files, None)));
    let rows = screen(&mut open, 100, 40);
    assert_eq!(
        rows[1..rows.len() - 1],
        [
            " 3 files, 66.0 KiB loaded at every turn, in this order",
            "",
            "  1     2.0 KiB  ~/repo/crates/AGENTS.md",
            "  2    87.9 KiB  ~/repo/AGENTS.md",
            "                 only the first 64 KiB are loaded",
            "  3              /srv/private",
            "                 permission denied",
        ]
    );

    let mut open = panel(Topic::Rules, Answer::Rules(rules(Vec::new(), None)));
    let shown = screen(&mut open, 100, 40).join("\n");
    assert!(shown.contains("No instruction files apply"), "{shown}");
}

#[test]
fn rules_say_which_skills_wait_for_trust() {
    let skills = UntrustedSkills {
        root: "/home/ada/repo".into(),
        count: 1,
        sources: vec!["codex".into(), "opencode".into()],
    };
    let answer = Answer::Rules(rules(Vec::new(), Some(skills.clone())));
    let mut open = panel(Topic::Rules, answer);
    let rows = screen(&mut open, 100, 40);
    assert_eq!(
        rows[1..rows.len() - 1],
        [
            " No instruction files apply to this folder.",
            "",
            " Trust this project's 1 skill? y",
            " Then its instructions and commands for Codex and OpenCode count too.",
        ]
    );
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert_eq!(open.trusted_by(&key(KeyCode::Enter)), None);
    assert_eq!(open.trusted_by(&key(KeyCode::Char('y'))), Some(skills));
    assert_eq!(screen(&mut open, 100, 40)[1], " loading…");
    assert_eq!(open.trusted_by(&key(KeyCode::Char('y'))), None);
}

#[test]
fn jobs_show_what_they_run_and_how_they_ended() {
    let now = chrono::Utc::now().timestamp_millis();
    let job = |job, state: &str, background, finished_ms: Option<i64>| Job {
        job,
        command: "make all".into(),
        state: state.into(),
        exit: finished_ms.map(|_| 2),
        background,
        started_ms: now - 5 * MINUTE_MS,
        finished_ms,
        wait: None,
    };
    let day = |days| chrono::Local::now().date_naive() + chrono::Duration::days(days);
    let wait = |days| {
        let until = day(days).and_hms_opt(23, 59, 0).unwrap();
        let until = until.and_local_timezone(chrono::Local).unwrap();
        let until_ms = until.timestamp_millis();
        Job {
            command: "wait_for /work/done".into(),
            wait: Some(JobWait { until_ms }),
            ..job(4, "running", true, None)
        }
    };
    let jobs = vec![
        wait(0),
        wait(3),
        job(3, "running", false, None),
        job(2, "running", true, None),
        job(1, "ended", true, Some(now - 3 * MINUTE_MS)),
    ];
    let mut open = panel(Topic::Jobs, Answer::Jobs(jobs));
    let rows = screen(&mut open, 130, 40);
    let of_wait = " ● 4  wait_for /work/done  started 5m ago, until 23:59";
    let later = day(3).format("%b %-d");
    assert_eq!(
        rows[1..3],
        [of_wait.into(), format!("{of_wait} on {later}")]
    );
    assert_eq!(
        rows[3..rows.len() - 1],
        [
            " ● 3  make all  started 5m ago, the turn waits for it",
            " ● 2  make all  started 5m ago",
            " ○ 1  make all  ended, exit 2, 3m ago",
        ]
    );
}

#[test]
fn the_status_names_each_problem_and_what_takes_up_the_disk() {
    let status = |status: Value| {
        let status = serde_json::from_value(status).unwrap();
        let mut open = panel(Topic::Status, Answer::Status(status));
        screen(&mut open, 100, 40)
    };
    let rows = status(json!({
        "ok": true, "all_right": false, "rev": "ab12", "problems": ["disk-low"],
        "settings_problems": [], "messages": ["Less than 5 GB are free."],
        "storage": {
            "measured_at": "2026-12-25T10:00:00Z", "limit_bytes": 20_000_000_000_u64,
            "limited_bytes": 2_000_000_000_u64, "free_bytes": 4_000_000_000_u64,
            "parts": [
                {"part": "copies", "what": "copies", "deleted_by": "Ocean, after 14 days",
                 "limited": true, "bytes": 2_000_000_000_u64},
                {"part": "chats", "what": "chats", "deleted_by": "you", "limited": false,
                 "bytes": 500_000_000},
                {"part": "logs", "what": "logs", "deleted_by": "you", "limited": true, "bytes": 0},
            ],
        },
    }));
    assert_eq!(
        rows[1..rows.len() - 1],
        [
            " Less than 5 GB are free.",
            " Ocean ab12",
            "",
            " 2.5 GB on the disk  4.0 GB free",
            "    2.0 GB  copies  deleted by Ocean, after 14 days",
            "    0.5 GB  chats  deleted by you",
            "",
            " What Ocean deletes by itself takes 2.0 GB of at most 20.0 GB.",
        ]
    );
    let rows = status(json!({
        "all_right": true, "rev": "ab12", "messages": [], "storage": null,
    }));
    assert_eq!(rows[1], " Everything is all right.");
    assert_eq!(rows[4], " Ocean has not looked at the disk yet.");

    let older = |problems: Value| {
        let rows = status(json!({
            "all_right": false, "rev": "ab12", "problems": problems, "storage": null,
        }));
        rows[1..3].concat()
    };
    assert_eq!(
        older(json!(["disk-low", "copy-failed"])),
        " Something is wrong (disk-low, copy-failed). This daemon is too old to \
         say more; update and restart it."
    );
    assert!(older(json!([])).starts_with(" Something is wrong. This daemon is too old"));
}

#[test]
fn language_servers_show_whether_they_are_ready() {
    let server = |name: &str, ready| LspServer {
        name: name.into(),
        command: format!("{name}-bin"),
        extensions: vec![".rs".into(), ".ron".into()],
        ready,
    };
    let servers = vec![server("rust-analyzer", true), server("gopls", false)];
    let mut open = panel(Topic::LanguageServers, Answer::LanguageServers(servers));
    let rows = screen(&mut open, 100, 40);
    assert_eq!(
        rows[1..rows.len() - 1],
        [
            " ● rust-analyzer  ready  .rs .ron",
            " ○ gopls          install gopls-bin  .rs .ron",
        ]
    );
}

fn extension(id: &str, trusted: bool, on: bool, service: Option<(&str, &str)>) -> Value {
    let runtime = service
        .map(|(state, reason)| json!({"service_id": "main", "state": state, "reason": reason}));
    json!({
        "extension": {
            "id": format!("example.{id}"), "name": id, "version": "1.2.0",
            "digest": "sha256:ab", "installed": true, "artifact_verified": true,
            "manifest_valid": true, "compatible": true, "trusted": trusted,
            "global_enabled": on, "projects": [],
            "resources": {"services": [{"id": "main"}]},
        },
        "runtime": Vec::from_iter(runtime),
    })
}

fn extensions(rows: Vec<Value>) -> Panel {
    let list = serde_json::from_value(Value::Array(rows)).unwrap();
    panel(Topic::Extensions, Answer::Extensions(list))
}

#[test]
fn the_selected_extension_says_why_and_what_comes_next() {
    let mut open = extensions(vec![
        extension("Notes", true, true, Some(("healthy", ""))),
        extension(
            "Mail",
            true,
            true,
            Some(("circuit_open", "unexpected_exit")),
        ),
        extension("Site", false, false, None),
    ]);
    let rows = screen(&mut open, 140, 40);
    assert_eq!(
        rows[1..rows.len() - 1],
        [
            " ● Notes 1.2.0  healthy  everywhere",
            "   Service main is running.",
            "   Turn it off:",
            "   ocean extension disable example.Notes",
            " ● Mail 1.2.0  stopped after repeated failures  everywhere",
            " ○ Site 1.2.0  not trusted  nowhere",
            "",
            " Extensions are changed in a terminal on the daemon's machine. Enter copies the command.",
        ]
    );
    press(&mut open, KeyCode::Down);
    let rows = screen(&mut open, 140, 40);
    assert_eq!(
        rows[2..7],
        [
            " ● Mail 1.2.0  stopped after repeated failures  everywhere",
            "   Service main ended by itself. It failed too often, so the daemon no longer starts it.",
            "   Start it again:",
            "   ocean extension disable example.Mail && ocean extension enable example.Mail",
            " ○ Site 1.2.0  not trusted  nowhere",
        ]
    );

    press(&mut open, KeyCode::End);
    press(&mut open, KeyCode::Down);
    let trust = "ocean extension trust example.Site --digest sha256:ab";
    assert_eq!(open.command().as_deref(), Some(trust));
    let shown = screen(&mut open, 140, 40).join("\n");
    assert!(shown.contains("Nobody has trusted this version yet."));
    assert!(shown.contains(trust), "{shown}");
    // The mouse selects too.
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: open.area.x + 5,
        row: open.area.y + 2,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!open.mouse(click));
    assert!(open.command().unwrap().ends_with("enable example.Mail"));
    press(&mut open, KeyCode::Char('k'));
    press(&mut open, KeyCode::Char('k'));
    assert!(open.command().unwrap().ends_with("disable example.Notes"));
}

#[test]
fn a_long_list_follows_the_selection() {
    let rows = (0..30).map(|n| extension(&format!("E{n:02}"), true, false, None));
    let mut open = extensions(rows.collect());
    screen(&mut open, 100, 16);
    for _ in 0..12 {
        press(&mut open, KeyCode::Down);
    }
    let rows = screen(&mut open, 100, 16);
    assert_eq!(rows[10], "   ocean extension enable example.E12");
    for _ in 0..8 {
        press(&mut open, KeyCode::Up);
    }
    let rows = screen(&mut open, 100, 16);
    assert!(rows[1].starts_with(" ○ E04"), "{rows:#?}");
    press(&mut open, KeyCode::End);
    let rows = screen(&mut open, 100, 16);
    assert!(rows[10].starts_with(" Extensions are changed"), "{rows:#?}");
}

#[test]
fn no_extensions_come_with_the_command_that_installs_one() {
    let mut open = extensions(Vec::new());
    let rows = screen(&mut open, 100, 40);
    assert_eq!(rows[1], " No extensions installed");
    assert_eq!(rows[2], " ocean extension install --path DIR");
    assert_eq!(open.command(), None);
}

fn note(text: &str, project: Option<&str>) -> SavedNote {
    SavedNote {
        id: text.into(),
        revision: 1,
        kind: "fact".into(),
        text: text.into(),
        updated_at: chrono::Utc::now().timestamp() - 3 * 24 * 60 * 60,
        project: project.map(str::to_owned),
        local_only: false,
    }
}

fn note_key(panel: &mut Panel, code: KeyCode) -> Option<NoteKey> {
    panel.note_key(&KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn notes_are_searched_while_typing_and_the_chosen_one_is_shown_whole() {
    let long = format!("Deploys take an hour. {}", "word ".repeat(40));
    let notes = vec![
        note("Phones are charged\n\nat night.", Some("ocean")),
        note(&long, Some("a-project-with-a-long-name")),
        SavedNote {
            local_only: true,
            ..note("Answers are short.", None)
        },
    ];
    let mut open = panel(Topic::Memory, Answer::Memory(notes.clone()));
    let rows = screen(&mut open, 100, 40);
    assert!(rows[0].starts_with(" MEMORY search ▏ "), "{rows:#?}");
    assert_eq!(
        rows[1..4],
        [
            " Phones are charged",
            " at night.",
            " fact · only in ocean · 3d ago"
        ]
    );
    assert!(rows[4].starts_with(" a-project-with-a-lon  Deploys take an hour. word"));
    assert!(rows[4].ends_with('…'), "{rows:#?}");
    assert_eq!(rows[5], " Answers are short.");
    assert!(rows[29].starts_with(" ↑↓ choose · enter copy · esc close "));

    // Every letter is for the search until a note is chosen, `q` and `x` too.
    for letter in "qx".chars() {
        let key = note_key(&mut open, KeyCode::Char(letter));
        assert_eq!(key, Some(NoteKey::Search));
    }
    assert_eq!(
        note_key(&mut open, KeyCode::Backspace),
        Some(NoteKey::Search)
    );
    assert_eq!(open.wait_for(2), "q");
    // Enter would copy a note of the list from before.
    assert_eq!(note_key(&mut open, KeyCode::Enter), Some(NoteKey::Nothing));
    open.answered(1, &Err("an old answer".into()));
    let rows = screen(&mut open, 100, 40);
    assert!(rows[0].starts_with(" MEMORY search q▏ "), "{rows:#?}");
    assert_eq!(rows[1], " Phones are charged");
    open.answered(2, &Ok(Arc::new(Answer::Memory(notes[1..].to_vec()))));
    assert_eq!(note_key(&mut open, KeyCode::Enter), None);

    assert_eq!(note_key(&mut open, KeyCode::Down), None);
    press(&mut open, KeyCode::Down);
    let rows = screen(&mut open, 100, 40);
    let where_it_counts = "in every project, only for chats that stay on your own computers";
    assert_eq!(rows[3], format!(" fact · {where_it_counts} · 3d ago"));
    assert!(rows[29].starts_with(" x forget · enter copy · esc close "));
    let asked = note_key(&mut open, KeyCode::Char('x'));
    assert_eq!(asked, Some(NoteKey::Forget(notes[2].clone())));
    // The list is one shorter afterwards.
    open.answered(2, &Ok(Arc::new(Answer::Memory(notes[1..2].to_vec()))));
    assert_eq!(open.note(), Some(&notes[1]));
    note_key(&mut open, KeyCode::Char('z'));
    assert_eq!(open.wait_for(3), "qz");
    open.answered(3, &Ok(Arc::new(Answer::Memory(Vec::new()))));
    let rows = screen(&mut open, 40, 12);
    assert_eq!(rows[1], " No note has any of these words.");
    assert!(rows[7].starts_with(" esc close "), "{rows:#?}");
}

#[test]
fn a_failed_request_takes_the_place_of_the_loading_line() {
    let mut open = Panel::new(Topic::LanguageServers, 7, PathBuf::new());
    assert_eq!(screen(&mut open, 100, 40)[1], " loading…");
    // The answer to a panel closed before this one.
    open.answered(6, &Ok(Arc::new(Answer::LanguageServers(Vec::new()))));
    assert_eq!(screen(&mut open, 100, 40)[1], " loading…");
    open.answered(7, &Err("could not reach daemon".into()));
    assert_eq!(screen(&mut open, 100, 40)[1], " could not reach daemon");
}

#[test]
fn it_closes_on_escape_and_on_a_click_beside_it() {
    let mut open = panel(Topic::Rules, Answer::Rules(rules(Vec::new(), None)));
    draw(&mut open, 100, 40);
    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('q')] {
        assert!(press(&mut open, code), "{code:?}");
    }
    assert!(!press(&mut open, KeyCode::Char('x')));
    let mut click = |(column, row)| {
        open.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    assert!(!click((50, 19)));
    assert!(click((0, 0)));
}

mod spend {
    use super::*;
    use crate::shell::inspect::spend::Spend;
    use ocean_core::usage::Tokens;
    use ocean_core::usage_answers::{
        LimitWindow, LoginLimits, UsageBy, UsageGroup, UsageReport, UsageSums,
    };

    fn sums(requests: u64, tokens: Option<u64>, nano_usd: Option<i64>) -> UsageSums {
        UsageSums {
            requests,
            tokens: tokens.map(|fresh| Tokens {
                fresh,
                ..Tokens::default()
            }),
            nano_usd,
            ..UsageSums::default()
        }
    }

    fn report(total: UsageSums, groups: Vec<UsageGroup>) -> UsageReport {
        UsageReport {
            by: UsageBy::Login,
            since_ms: 0,
            total,
            groups,
            left_out: 0,
        }
    }

    fn group(provider: &str, login: Option<&str>, pays: &str, nano_usd: Option<i64>) -> UsageGroup {
        UsageGroup {
            provider: Some(provider.into()),
            login: login.map(str::to_owned),
            pays: Some(pays.into()),
            sums: sums(1, None, nano_usd),
            ..UsageGroup::default()
        }
    }

    fn window(name: &str, used_percent: f64, resets_in: Option<i64>) -> LimitWindow {
        let now = chrono::Utc::now().timestamp_millis();
        LimitWindow {
            name: name.into(),
            used_percent,
            resets_at_ms: resets_in.map(|minutes| now + minutes * MINUTE_MS + 30_000),
            seconds: None,
            read_at_ms: now - 5 * MINUTE_MS,
        }
    }

    fn limits(provider: &str, login: Option<&str>, windows: Vec<LimitWindow>) -> LoginLimits {
        LoginLimits {
            provider: provider.into(),
            login: login.map(str::to_owned),
            windows,
            problem: None,
        }
    }

    #[test]
    fn every_number_is_there_and_what_nobody_knows_is_not_zero() {
        let week = UsageSums {
            unknown_cost: 3,
            ..sums(2_100, Some(123_456_789), Some(310_004_000_000))
        };
        let spend = Spend {
            chat: Some(report(sums(2, None, None), vec![])),
            today: report(sums(0, None, None), vec![]),
            week: report(
                week,
                vec![
                    group("claude-code", Some("main"), "plan", Some(310_000_000_000)),
                    group("glm", Some("work"), "key", Some(4_000_000)),
                    group("ollama", None, "local", None),
                ],
            ),
            helpers: sums(12, Some(500_000), Some(1_200_000_000)),
            limits: Some(Ok(vec![
                limits(
                    "claude-code",
                    Some("main"),
                    vec![
                        window("5h", 42.4, Some(125)),
                        window("7d", 91.0, Some(0)),
                        window("7d_opus", 0.0, None),
                    ],
                ),
                LoginLimits {
                    problem: Some("`grok usage --json` failed; is it signed in?".into()),
                    ..limits("grok", None, vec![])
                },
            ])),
        };
        let mut open = panel(Topic::Spend, Answer::Spend(spend.into()));
        let rows = screen(&mut open, 100, 40);
        for row in [
            "                 cost   tokens  requests",
            " This chat   no price  unknown         2",
            " Today          $0.00        0         0",
            " Seven days   $310.00   123.5m     2,100",
            " · helpers      $1.20     500k        12",
            "    $310.00  claude-code main, plan",
            "     <$0.01  glm work, billed by token",
            "   no price  ollama, your own machines",
            " claude-code main",
            "     42% used  5h, resets in 2h, said 5m ago",
            "     91% used  7d, resets in a moment, said 5m ago",
            "      0% used  7d_opus, said 5m ago",
            " grok",
            "   `grok usage --json` failed; is it signed in?",
        ] {
            assert!(rows.iter().any(|shown| shown == row), "{row}\n{rows:#?}");
        }
        let shown = rows
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(shown.contains("3 requests left no known cost"), "{shown}");
        // The sums stay whole in the smallest window.
        let rows = screen(&mut open, 47, 40);
        let row = " Seven days   $310.00   123.5m     2,100";
        assert!(rows.iter().any(|shown| shown == row), "{rows:#?}");
    }

    #[test]
    fn no_reading_is_said_as_such() {
        let nothing = || report(UsageSums::default(), vec![]);
        for (limits, expected) in [
            (None, "asking…"),
            (Some(Ok(vec![])), "No login has said yet."),
            (Some(Err("no answer".into())), "no answer"),
        ] {
            let spend = Spend {
                chat: None,
                today: nothing(),
                week: nothing(),
                helpers: UsageSums::default(),
                limits,
            };
            let mut open = panel(Topic::Spend, Answer::Spend(spend.into()));
            let shown = screen(&mut open, 100, 40).join("\n");
            assert!(shown.contains(expected), "{expected}\n{shown}");
            assert!(!shown.contains("This chat"), "{shown}");
            assert!(!shown.contains("helpers"), "{shown}");
        }
    }
}
