use super::*;
use crossterm::event::KeyModifiers;
use ocean_core::{CacheTokens, ContextParts, DiffBase, LineCounts};
use ratatui::{backend::TestBackend, Terminal};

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
