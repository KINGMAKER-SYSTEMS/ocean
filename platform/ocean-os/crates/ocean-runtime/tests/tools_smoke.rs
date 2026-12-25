//! Smoke tests for builtin tools. No LLM is required — these exercise the
//! tool implementations directly against a tempfile-backed scratch dir.

use std::path::PathBuf;

use ocean_runtime::tools::{bash, edit, glob_tool, grep, ls, read, write};
use ocean_runtime::types::AgentTool;
use serde_json::{json, Value};

fn scratch_dir() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let c = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tid = format!("{:?}", std::thread::current().id());
    let tid_filtered: String = tid.chars().filter(|c| c.is_alphanumeric()).collect();
    let dir = std::env::temp_dir().join(format!("pi-rs-test-{n:x}-{c}-{tid_filtered}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(unix)]
struct AbortTaskOnDrop<T> {
    handle: Option<tokio::task::JoinHandle<T>>,
}

#[cfg(unix)]
impl<T> AbortTaskOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    fn abort(&self) {
        if let Some(handle) = &self.handle {
            handle.abort();
        }
    }

    async fn join(&mut self) -> Result<T, tokio::task::JoinError> {
        self.handle
            .take()
            .expect("test task handle can only be joined once")
            .await
    }
}

#[cfg(unix)]
impl<T> Drop for AbortTaskOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = &self.handle {
            handle.abort();
        }
    }
}

#[cfg(unix)]
struct PidCleanup {
    process_group: i32,
    pids: Vec<i32>,
    armed: bool,
}

#[cfg(unix)]
impl PidCleanup {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(unix)]
impl Drop for PidCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // SAFETY: kill only receives positive PIDs read from this test's own
        // marker files and their negated process-group id. ESRCH is harmless.
        unsafe {
            libc::kill(-self.process_group, libc::SIGKILL);
            for pid in &self.pids {
                libc::kill(*pid, libc::SIGKILL);
            }
        }
    }
}

#[cfg(unix)]
async fn wait_for_pid(path: &std::path::Path) -> i32 {
    // A saturated hosted runner can take more than two seconds to schedule the
    // just-spawned shell. Keep the probe finite, but separate startup slack
    // from the stricter post-Halt termination deadline below.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(pid) = text.trim().parse::<i32>() {
                    return pid;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("PID marker was not written: {}", path.display()))
}

#[cfg(unix)]
fn process_is_running(pid: i32) -> bool {
    // SAFETY: signal 0 performs existence/permission probing only.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output();
    match output {
        Ok(output) if output.status.success() => !String::from_utf8_lossy(&output.stdout)
            .trim_start()
            .starts_with('Z'),
        _ => false,
    }
}

#[cfg(unix)]
async fn wait_until_not_running(pid: i32) -> bool {
    for _ in 0..100 {
        if !process_is_running(pid) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn write_then_read_roundtrips() {
    let dir = scratch_dir();
    let path = dir.join("hello.txt");
    let path_s = path.to_string_lossy().to_string();

    let res = write::WriteTool::new()
        .execute("1", json!({"path": path_s, "content": "hello\nworld\n"}))
        .await
        .unwrap();
    assert!(matches!(
        res.content[0],
        ocean_protocol::Content::Text { .. }
    ));

    let res = read::ReadTool::new()
        .execute("2", json!({"path": path_s}))
        .await
        .unwrap();
    let text = res.content[0].as_text().unwrap().to_string();
    assert!(text.contains("hello"));
    assert!(text.contains("world"));
}

#[tokio::test]
async fn edit_replaces_single_occurrence() {
    let dir = scratch_dir();
    let path = dir.join("a.txt");
    let path_s = path.to_string_lossy().to_string();
    std::fs::write(&path, "foo bar baz").unwrap();

    let res = edit::EditTool::new()
        .execute(
            "1",
            json!({"path": path_s, "old_string": "bar", "new_string": "BAR"}),
        )
        .await
        .unwrap();
    assert!(res.content[0].as_text().unwrap().contains("edited"));
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(after, "foo BAR baz");
}

/// The no-op guard: identical old/new strings are rejected with an actionable
/// diagnostic before the file is ever touched, even when the model tries to
/// bypass it with replace_all=true.
#[tokio::test]
async fn edit_rejects_identical_replacement() {
    let dir = scratch_dir();
    let path = dir.join("a.txt");
    let path_s = path.to_string_lossy().to_string();
    let original = "fn a() { return 0; }\n";
    std::fs::write(&path, original).unwrap();

    let err = edit::EditTool::new()
        .execute(
            "1",
            json!({
                "path": path_s,
                "old_string": "return 0;",
                "new_string": "return 0;",
            }),
        )
        .await
        .expect_err("identical old_string and new_string must be rejected");
    assert!(
        err.contains("identical"),
        "expected identical-strings diagnostic, got: {err}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    // The same no-op guard must hold with replace_all=true.
    let err = edit::EditTool::new()
        .execute(
            "2",
            json!({
                "path": path_s,
                "old_string": "return 0;",
                "new_string": "return 0;",
                "replace_all": true,
            }),
        )
        .await
        .expect_err("replace_all must not bypass the identical-strings no-op guard");
    assert!(
        err.contains("identical"),
        "expected identical-strings diagnostic, got: {err}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

/// The absent-match guard: a missing old_string is rejected without writing.
#[tokio::test]
async fn edit_rejects_absent_match_without_write() {
    let dir = scratch_dir();
    let path = dir.join("a.txt");
    let path_s = path.to_string_lossy().to_string();
    let original = "fn a() { return 0; }\n";
    std::fs::write(&path, original).unwrap();

    let err = edit::EditTool::new()
        .execute(
            "1",
            json!({
                "path": path_s,
                "old_string": "return 42;",
                "new_string": "return 1;",
            }),
        )
        .await
        .expect_err("a missing old_string must be rejected");
    assert!(
        err.contains("not found"),
        "expected not-found diagnostic, got: {err}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

/// The ambiguity guard: a repeated old_string is rejected without replace_all,
/// so repeated code can never be silently edited at an arbitrary occurrence.
#[tokio::test]
async fn edit_rejects_ambiguous_match_without_replace_all() {
    let dir = scratch_dir();
    let path = dir.join("a.txt");
    let path_s = path.to_string_lossy().to_string();
    let original = "fn a() { return 0; }\nfn b() { return 0; }\n";
    std::fs::write(&path, original).unwrap();

    let err = edit::EditTool::new()
        .execute(
            "1",
            json!({
                "path": path_s,
                "old_string": "return 0;",
                "new_string": "return 1;",
            }),
        )
        .await
        .expect_err("a repeated old_string must be rejected without replace_all");
    assert!(
        err.contains("occurs 2 times"),
        "expected occurrence-count diagnostic, got: {err}"
    );
    assert!(
        err.contains("replace_all"),
        "expected replace_all guidance, got: {err}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

/// Refuse one edit of `original` and return the error. The file is unchanged,
/// and the same call gives the same text again.
async fn refused_edit(original: &str, old: &str, new: &str) -> String {
    let dir = scratch_dir();
    std::fs::write(dir.join("a.txt"), original).unwrap();
    let tool = edit::EditTool::for_cwd(dir.clone());
    let args = json!({"path": "a.txt", "old_string": old, "new_string": new});
    let error = tool.execute("1", args.clone()).await.expect_err("refused");
    assert_eq!(tool.execute("2", args).await.expect_err("refused"), error);
    assert_eq!(
        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
        original
    );
    error
}

/// A failed edit shows the current lines it should have matched, so the model
/// can correct `old_string` without reading the file again.
#[tokio::test]
async fn edit_not_found_shows_the_closest_lines() {
    let original = "one\ntwo\nthree\nfn total() {\n    let a = first();\n    let b = second();\n    a + b\n}\nnine\nten\neleven\n";
    let wrong_line = "fn total() {\n    let a = first();\n    let b = third();\n    a + b\n";
    assert_eq!(
        refused_edit(original, wrong_line, "").await,
        "old_string not found in a.txt\n\
         Closest place, lines 4-7 (3 of 4 lines match):\n    \
         2\ttwo\n    \
         3\tthree\n    \
         4\tfn total() {\n    \
         5\t    let a = first();\n    \
         6\t    let b = second();\n    \
         7\t    a + b\n    \
         8\t}\n    \
         9\tnine\n\
         Copy old_string exactly from these lines."
    );

    // Indentation is not compared, and a line added to the file since then
    // shifts the rest of the match without losing it.
    let stale = "fn total() {\nlet a = first();\na + b\n}";
    let error = refused_edit(original, stale, "").await;
    assert!(
        error.contains("Closest place, lines 4-8 (4 of 4 lines match):"),
        "{error}"
    );

    let error = refused_edit(original, "nothing\nlike it", "").await;
    assert_eq!(
        error,
        "old_string not found in a.txt\n\
         No line of old_string is in the file. Read it again before editing."
    );
}

#[tokio::test]
async fn edit_not_found_says_when_new_string_is_already_there() {
    let error = refused_edit("a\nb\nlet x = 2;\n", "let x = 1;", "let x = 2;").await;
    assert!(
        error.starts_with(
            "old_string not found in a.txt\nnew_string is already in the file at line 3; \
             this edit may already be applied.\n"
        ),
        "{error}"
    );
    // Removing text leaves nothing to look for.
    let error = refused_edit("a\n\nb\n", "gone", "").await;
    assert!(!error.contains("new_string"), "{error}");
}

/// The shown lines do not tell how they end, so the message does. Following it
/// makes the edit succeed.
#[tokio::test]
async fn edit_not_found_names_the_line_ends_that_differ() {
    let windows =
        "use a;\r\nfn total() {\r\n    let a = first();\r\n    let b = second();\r\n}\r\n";
    let old = "    let a = first();\n    let b = second();";
    let write_windows = "The file has Windows line ends: write \\r\\n, not \\n, between the lines \
                         of old_string and new_string.";
    assert_eq!(
        refused_edit(windows, old, "").await,
        format!(
            "old_string not found in a.txt\n\
             old_string is at line 3, but its line ends differ. {write_windows}"
        )
    );
    // The same when a line is wrong too.
    let error = refused_edit(windows, "    let a = first();\n    let b = 2;", "").await;
    assert!(
        error.contains("Closest place, lines 3-4 (1 of 2 lines match):")
            && error.ends_with(&format!(
                "Copy old_string exactly from these lines. {write_windows}"
            )),
        "{error}"
    );
    // The end of a single line plays no part when old_string leaves it out.
    let error = refused_edit(windows, "    let a = second();", "").await;
    assert!(!error.contains("line ends"), "{error}");

    let error = refused_edit("one line\ntwo line\n", "one line\r\ntwo line", "").await;
    assert!(error.contains("The file has Unix line ends"), "{error}");

    let mixed = "one line\r\ntwo line\nthree line\n";
    let error = refused_edit(mixed, "one line\ntwo line\nthree line", "").await;
    assert!(
        error.ends_with(
            "The line ends here are a mix of \\r\\n and \\n: edit one line at a time, without \
             its line end."
        ),
        "{error}"
    );

    for old in ["alpha line\nbeta line\n", "alpha line\nbeta lime\n"] {
        let error = refused_edit("alpha line\nbeta line", old, "").await;
        assert!(
            error.ends_with(
                " old_string ends with a newline that the file does not have there; leave it out."
            ),
            "{error}"
        );
    }

    // An edit that is already there is found with the file's own line ends.
    let error = refused_edit(
        windows,
        "    let a = third();\n}",
        "    let a = first();\n    let b = second();",
    )
    .await;
    assert!(
        error.contains("new_string is already in the file at line 3;"),
        "{error}"
    );

    for (file, old) in [
        (windows, "    let a = first();\r\n    let b = second();"),
        (mixed, "two line"),
        ("alpha line\nbeta line", "alpha line\nbeta line"),
    ] {
        let dir = scratch_dir();
        std::fs::write(dir.join("a.txt"), file).unwrap();
        edit::EditTool::for_cwd(dir)
            .execute(
                "1",
                json!({"path": "a.txt", "old_string": old, "new_string": "x"}),
            )
            .await
            .expect("the advice works");
    }
}

#[tokio::test]
async fn edit_ambiguous_match_lists_the_lines() {
    let error = refused_edit("x\nsame()\ny\nz\nsame()\n", "same()", "other()").await;
    assert_eq!(
        error,
        "old_string occurs 2 times in a.txt; pass replace_all=true or expand the match\n\
         Matches start at line(s) 2, 5."
    );
    let error = refused_edit(&"same()\n".repeat(12), "same()", "other()").await;
    assert!(
        error.ends_with("The first 10 matches start at line(s) 1, 2, 3, 4, 5, 6, 7, 8, 9, 10."),
        "{error}"
    );
}

#[tokio::test]
async fn edit_missing_file_names_the_path_it_looked_for() {
    let dir = scratch_dir();
    let error = edit::EditTool::for_cwd(dir.clone())
        .execute(
            "1",
            json!({"path": "src/gone.rs", "old_string": "a", "new_string": "b"}),
        )
        .await
        .expect_err("the file does not exist");
    assert!(error.starts_with("read src/gone.rs: "), "{error}");
    let looked_for = format!("(looked for {})", dir.join("src/gone.rs").display());
    assert!(error.ends_with(&looked_for), "{error}");
}

/// The message stays small whatever the size of the file or of its lines, and
/// says where it was cut. A character is never cut in half.
#[tokio::test]
async fn edit_not_found_message_is_bounded() {
    let line =
        |n: usize| format!("    let value_{n} = compute(input, {n}, \"some padding text\");\n");
    let file: String = (1..=5_000).map(line).collect();
    let old: String = (2_001..=2_100).map(line).collect::<String>() + "not there\n";
    let error = refused_edit(&file, &old, "").await;
    assert!(error.len() < 4_500, "{} bytes", error.len());
    assert!(
        error.contains("Closest place, lines 2001-2101 (100 of 101 lines match):"),
        "{error}"
    );
    assert!(error.contains(" 1999\t"), "{error}");
    assert!(
        error.contains(" 2038\t") && !error.contains(" 2039\t"),
        "{error}"
    );
    assert!(
        error.contains("[cut here; read the file from line 2039]\nCopy old_string"),
        "{error}"
    );

    // Each offset moves the byte limit to another place inside a character.
    for offset in 0..4 {
        let file = format!("first line\n{}{}\n", "a".repeat(offset), "😀".repeat(2_000));
        let error = refused_edit(&file, "first line\nsecond line", "").await;
        assert!(error.len() < 4_500, "{} bytes", error.len());
        assert!(
            error.contains("😀\n[cut here; read the file from line 2]"),
            "{error}"
        );
    }

    // A long line beside the match leaves room for the match itself.
    let long = "😀".repeat(50_000);
    let file = format!("{long}\nneedle one two\nneedle three\n{long}\n");
    let error = refused_edit(&file, "needle one two\nneedle tree\n", "").await;
    assert!(error.len() < 4_500, "{} bytes", error.len());
    assert!(
        error.contains("😀 [line cut]\n    2\tneedle one two\n    3\tneedle three\n    4\t😀"),
        "{error}"
    );
    assert!(
        error.ends_with("Copy old_string exactly from these lines."),
        "{error}"
    );
    // Nothing to copy when no matching line fits.
    let error = refused_edit(&file[..file.len() - 200_001], "gone\nneedle one two", "").await;
    assert!(error.len() < 4_500, "{} bytes", error.len());
    assert!(
        error.contains("(1 of 2 lines match)") && !error.contains("needle one two"),
        "{error}"
    );
    assert!(
        error.ends_with("[cut here; read the file from line 1]"),
        "{error}"
    );

    // Lines that are everywhere point to no place.
    let error = refused_edit(&"return None;\n".repeat(300), "return None;\n}", "").await;
    assert!(
        error.contains("too short or too common to place"),
        "{error}"
    );
}

/// The replace_all branch: every repeated occurrence is replaced and the
/// result reports the correct replacement count.
#[tokio::test]
async fn edit_replace_all_replaces_every_occurrence_and_reports_count() {
    let dir = scratch_dir();
    let path = dir.join("a.txt");
    let path_s = path.to_string_lossy().to_string();
    let original = "fn a() { return 0; }\nfn b() { return 0; }\nfn c() { return 0; }\n";
    std::fs::write(&path, original).unwrap();

    let res = edit::EditTool::new()
        .execute(
            "1",
            json!({
                "path": path_s,
                "old_string": "return 0;",
                "new_string": "return 1;",
                "replace_all": true,
            }),
        )
        .await
        .unwrap();
    let text = res.content[0].as_text().unwrap();
    assert!(
        text.contains("3 replacement(s)"),
        "expected the correct replacement count, got: {text}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "fn a() { return 1; }\nfn b() { return 1; }\nfn c() { return 1; }\n"
    );
}

#[tokio::test]
async fn ls_lists_dir() {
    let dir = scratch_dir();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    std::fs::create_dir(dir.join("sub")).unwrap();

    let res = ls::LsTool::new()
        .execute("1", json!({"path": dir.to_string_lossy()}))
        .await
        .unwrap();
    let text = res.content[0].as_text().unwrap();
    assert!(text.contains("a.txt"));
    assert!(text.contains("sub"));
}

const SEARCH_ENGINES: [grep::SearchEngine; 2] =
    [grep::SearchEngine::Classic, grep::SearchEngine::Native];

#[tokio::test]
async fn grep_finds_pattern() {
    let dir = scratch_dir();
    std::fs::write(dir.join("a.txt"), "needle\nhaystack\n").unwrap();
    std::fs::write(dir.join("b.txt"), "nothing here\n").unwrap();

    for engine in SEARCH_ENGINES {
        let res = grep::GrepTool::new()
            .with_engine(engine)
            .execute(
                "1",
                json!({"pattern": "needle", "path": dir.to_string_lossy()}),
            )
            .await
            .unwrap();
        let text = res.content[0].as_text().unwrap();
        assert!(text.contains("a.txt"));
        assert!(text.contains("needle"));
    }
}

#[tokio::test]
async fn glob_finds_files() {
    let dir = scratch_dir();
    std::fs::write(dir.join("a.rs"), "").unwrap();
    std::fs::write(dir.join("b.rs"), "").unwrap();
    std::fs::write(dir.join("c.txt"), "").unwrap();

    let pattern = format!("{}/*.rs", dir.to_string_lossy());
    let res = glob_tool::GlobTool::new()
        .execute("1", json!({"pattern": pattern}))
        .await
        .unwrap();
    let text = res.content[0].as_text().unwrap();
    assert!(text.contains("a.rs"));
    assert!(text.contains("b.rs"));
    assert!(!text.contains("c.txt"));
}

#[tokio::test]
async fn bash_runs_simple_command() {
    let res = bash::BashTool::new()
        .execute("1", json!({"command": "echo hi-from-bash"}))
        .await
        .unwrap();
    let text = res.content[0].as_text().unwrap();
    assert!(text.contains("hi-from-bash"));
    assert!(text.contains("[exit 0]"));
}

/// `argv` takes any program on the search path, and a path from the turn's folder.
#[cfg(unix)]
#[tokio::test]
async fn bash_starts_any_program_without_a_shell() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch_dir();
    let own = dir.join("own.sh");
    std::fs::write(&own, "#!/bin/sh\nprintf '%s|' \"$@\"\n").unwrap();
    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
    let tool = bash::BashTool::for_cwd(dir.clone()).with_argv_mode();
    let run = async |argv: Value| tool.execute("1", json!({ "argv": argv })).await;
    for argv in [
        json!(["sh", "own.sh", "$HOME *", ";"]),
        json!(["./own.sh", "$HOME *", ";"]),
        json!([own, "$HOME *", ";"]),
    ] {
        let text = run(argv).await.unwrap();
        assert_eq!(text.content[0].as_text(), Some("$HOME *|;|\n[exit 0]"));
    }
    let error = run(json!(["no-such-program"])).await.unwrap_err();
    assert!(
        error.contains("not found in the login-shell PATH"),
        "{error}"
    );
    let error = run(json!(["./no-such-program"])).await.unwrap_err();
    assert!(error.starts_with("spawn: "), "{error}");
}

/// A timed-out bash command must not survive as an orphan process. The child
/// writes a marker file AFTER a sleep longer than the tool timeout; if the
/// process were leaked (the old `timeout(fut)`-drops-the-future bug), the
/// marker would appear shortly after the timeout returned. With kill_on_drop
/// the child dies with the future and the marker never lands.
#[tokio::test]
async fn bash_timeout_kills_the_child_no_orphan() {
    let dir = scratch_dir();
    let marker = dir.join("orphan-marker");
    let marker_s = marker.to_string_lossy().to_string();

    let start = std::time::Instant::now();
    let err = bash::BashTool::for_cwd(dir.clone())
        .execute(
            "1",
            json!({
                "command": format!("sleep 2 && touch '{marker_s}'"),
                "timeout_ms": 300
            }),
        )
        .await
        .expect_err("the command must time out");
    assert!(err.contains("timed out"), "timeout error, got: {err}");
    assert!(
        start.elapsed() < std::time::Duration::from_millis(1500),
        "timeout must return promptly"
    );

    // Give a leaked child ample time to reach the `touch`. If the kill worked,
    // the marker never appears.
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    assert!(
        !marker.exists(),
        "the timed-out child kept running and touched the marker — orphan process leak"
    );
}

/// Run a command that does not end by itself until it times out, with longer
/// limits until `ready` accepts the error: login files can take seconds on a
/// hosted runner. Every error must start with the timeout sentence, and with
/// output also end with it, because some clients show only the end; `ready` gets
/// the rest.
#[cfg(unix)]
async fn time_out(dir: &std::path::Path, command: &str, ready: impl Fn(&str) -> bool) -> String {
    let mut rest = String::new();
    for limit in [300_u64, 1_000, 4_000, 15_000] {
        let start = std::time::Instant::now();
        let error = bash::BashTool::for_cwd(dir.to_path_buf())
            .execute("1", json!({ "command": command, "timeout_ms": limit }))
            .await
            .expect_err("the command must time out");
        assert!(
            start.elapsed() < std::time::Duration::from_millis(limit + 10_000),
            "timeout must return promptly"
        );
        rest = error
            .strip_prefix(&format!("command timed out after {limit}ms"))
            .and_then(|rest| match rest {
                "" => Some(rest),
                _ => rest.strip_suffix(&format!("\n[timed out after {limit}ms]")),
            })
            .unwrap_or_else(|| panic!("unexpected error: {error}"))
            .to_owned();
        if ready(&rest) {
            return rest;
        }
    }
    panic!("`{command}` never got that far; the last error ended with {rest:?}");
}

/// What a command printed before its limit is in the error.
#[cfg(unix)]
#[tokio::test]
async fn bash_timeout_returns_the_output_so_far() {
    let command = "echo one; echo two; echo oops >&2; sleep 60";
    time_out(&scratch_dir(), command, |rest| {
        rest == "\none\ntwo\n[stderr]\noops\n"
    })
    .await;
}

/// The same when a process in a session of its own goes on and has the output
/// open: nothing that was read is missing.
#[cfg(unix)]
#[tokio::test]
async fn bash_timeout_returns_the_output_while_a_server_holds_it_open() {
    let dir = scratch_dir();
    let command = "perl -MPOSIX -e 'setsid; exec @ARGV' sh -c 'echo $$ >> pids; exec sleep 60' & \
        until [ -s pids ]; do sleep 0.1; done; seq 1 20000; echo THE REASON; sleep 60";
    let rest = time_out(&dir, command, |rest| rest.contains("THE REASON")).await;
    let pids = std::fs::read_to_string(dir.join("pids")).unwrap();
    for pid in pids.lines() {
        // SAFETY: this call only takes numbers.
        let killed = unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
        assert_eq!(killed, 0, "the server {pid} was stopped");
    }
    assert!(!rest.contains("capture_failed"), "{rest}");
}

/// `cmd | tail` prints only at the end, so the filter must outlive the command,
/// also when they are not in the process group of the shell.
#[cfg(unix)]
#[tokio::test]
async fn bash_timeout_lets_a_pipe_filter_print() {
    for job_control in ["", "set -m; "] {
        let command = format!(
            "{job_control}i=0; \
             while :; do i=$((i+1)); echo \"line $i\"; sleep 0.05; done | tail -n 3"
        );
        let rest = time_out(&scratch_dir(), &command, |rest| rest.lines().count() == 4).await;
        let numbers: Vec<u32> = rest
            .lines()
            .skip(1)
            .map(|line| line.strip_prefix("line ").expect(line).parse().unwrap())
            .collect();
        assert_eq!(numbers, [numbers[0], numbers[0] + 1, numbers[0] + 2]);
    }
}

/// A filter can need a moment after the end of its input.
#[cfg(unix)]
#[tokio::test]
async fn bash_timeout_lets_a_pipe_filter_finish() {
    let command = "while :; do echo a; sleep 0.05; done \
        | awk 'END { while (n < 1500000) n++; print n }'";
    time_out(&scratch_dir(), command, |rest| rest == "\n1500000\n").await;
}

/// `tail -f` never ends by itself. Waiting for it like for a filter would lose
/// what the real one has to print.
#[cfg(unix)]
#[tokio::test]
async fn bash_timeout_does_not_wait_for_the_start_of_a_pipeline() {
    let command = "printf 'error 1\\nfine\\nerror 2\\n' > log; tail -f log | grep error";
    time_out(&scratch_dir(), command, |rest| {
        rest == "\nerror 1\nerror 2\n"
    })
    .await;
}

/// A filter can start a process after the command is stopped. That process must
/// not keep the next filter waiting.
#[cfg(unix)]
#[tokio::test]
async fn bash_timeout_stops_processes_that_start_late() {
    let command = "while :; do echo a; sleep 0.05; done \
        | awk 'END { print \"sum\"; system(\"sleep 60\") }' | tail -n 1";
    time_out(&scratch_dir(), command, |rest| rest == "\nsum\n").await;
}

/// Stopping a command must not make its shell go on with the next one, also when
/// the shell would survive a signal, and must not make `awk` do so either.
#[cfg(unix)]
#[tokio::test]
async fn bash_timeout_does_not_run_the_rest_of_the_command() {
    for command in [
        "(: > started; sleep 60; echo x; : > next); echo x; : > next",
        "trap : EXIT INT TERM; : > started; sleep 60; echo x; : > next",
        "(trap : TERM; : > started; sleep 60; echo x; : > next) | tail -n 3",
        "(trap : TERM; sleep 60 & : > started; wait; echo x; : > next) | tail -n 3",
        "while :; do echo a; sleep 0.05; done | awk 'END { \
            system(\": > started; sleep 60\"); system(\"echo x; : > next\") }' | tail -n 1",
    ] {
        let dir = scratch_dir();
        let started = dir.join("started");
        let rest = time_out(&dir, command, |_| started.exists()).await;
        assert_eq!(rest, "", "{command}");
        // What went on by mistake might need a moment.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!dir.join("next").exists(), "{command}");
    }
}

/// Nothing survives, also when it ignores signals, does not hold the command's
/// output open, has a process group of its own, has lost its parent or looks like
/// a pipe filter.
#[cfg(unix)]
#[tokio::test]
async fn bash_timeout_leaves_nothing_behind() {
    for command in [
        "trap '' HUP TERM; sleep 60 & echo $! > child; echo $$ > parent; wait",
        "(trap '' HUP TERM; exec sleep 60) > /dev/null 2>&1 & echo $! > child; echo $$ > parent; wait",
        "tail -f /dev/null > /dev/null 2>&1 & echo $! > child; echo $$ > parent; wait",
        "sleep 60 | tail -f /dev/null > /dev/null 2>&1 & echo $! > child; echo $$ > parent; wait",
        "set -m; sleep 60 > /dev/null 2>&1 & echo $! > child; echo $$ > parent; wait",
        "set -m; (sleep 60 > /dev/null 2>&1 & echo $! > child); echo $$ > parent; sleep 60",
    ] {
        timeout_kills_parent_and_child(command).await;
    }
}

/// macOS says less about a set-user-id program, such as `top`, than about others.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn bash_timeout_stops_a_set_user_id_program() {
    let command = "set -m; top -l 0 -s 5 > /dev/null 2>&1 & \
        echo $! > child; echo $$ > parent; wait";
    timeout_kills_parent_and_child(command).await;

    let command = "top -l 0 -s 1 -n 2 | tail -n 3";
    time_out(&scratch_dir(), command, |rest| rest.lines().count() == 4).await;
}

/// `command` writes the ids of its shell and of the process that it starts to the
/// files `parent` and `child`.
#[cfg(unix)]
async fn timeout_kills_parent_and_child(command: &str) {
    let dir = scratch_dir();
    let parent_file = dir.join("parent");
    time_out(&dir, command, |_| parent_file.exists()).await;
    let parent = wait_for_pid(&parent_file).await;
    let child = wait_for_pid(&dir.join("child")).await;
    let mut cleanup = PidCleanup {
        process_group: parent,
        pids: vec![parent, child],
        armed: true,
    };
    for pid in [parent, child] {
        assert!(
            wait_until_not_running(pid).await,
            "{pid} survived the timeout of `{command}`"
        );
    }
    cleanup.disarm();
}

/// Dropping the BashTool future is the runtime's Halt boundary. The direct
/// command process must die promptly rather than outliving its cancelled turn.
#[cfg(unix)]
#[tokio::test]
async fn bash_halt_kills_direct_child_by_pid() {
    let dir = scratch_dir();
    let pid_file = dir.join("direct.pid");
    let command = format!("echo $$ > '{}'; exec sleep 30", pid_file.display());
    let mut task = AbortTaskOnDrop::new(tokio::spawn(async move {
        bash::BashTool::for_cwd(dir)
            .execute("halt-direct", json!({"command": command}))
            .await
    }));
    let pid = wait_for_pid(&pid_file).await;
    let mut cleanup = PidCleanup {
        process_group: pid,
        pids: vec![pid],
        armed: true,
    };

    task.abort();
    let join = task
        .join()
        .await
        .expect_err("aborted tool future must not complete");
    assert!(join.is_cancelled());
    assert!(
        wait_until_not_running(pid).await,
        "direct bash child {pid} survived Halt cancellation"
    );
    cleanup.disarm();
}

/// A shell may launch grandchildren that survive a PID-only kill. Halt must
/// terminate the complete command process group on supported Unix platforms.
#[cfg(unix)]
#[tokio::test]
async fn bash_halt_kills_descendant_process_tree_by_pid() {
    let dir = scratch_dir();
    let parent_file = dir.join("parent.pid");
    let child_file = dir.join("child.pid");
    let command = format!(
        "echo $$ > '{}'; (trap '' HUP TERM; sleep 30) & child=$!; echo $child > '{}'; wait $child",
        parent_file.display(),
        child_file.display()
    );
    let mut task = AbortTaskOnDrop::new(tokio::spawn(async move {
        bash::BashTool::for_cwd(dir)
            .execute("halt-tree", json!({"command": command}))
            .await
    }));
    let parent_pid = wait_for_pid(&parent_file).await;
    let child_pid = wait_for_pid(&child_file).await;
    let mut cleanup = PidCleanup {
        process_group: parent_pid,
        pids: vec![parent_pid, child_pid],
        armed: true,
    };

    task.abort();
    let join = task
        .join()
        .await
        .expect_err("aborted tool future must not complete");
    assert!(join.is_cancelled());
    assert!(
        wait_until_not_running(parent_pid).await,
        "bash parent {parent_pid} survived Halt cancellation"
    );
    assert!(
        wait_until_not_running(child_pid).await,
        "bash descendant {child_pid} survived Halt cancellation"
    );
    cleanup.disarm();
}

/// Halt also reaches a process group that the command made, as `timeout` does,
/// and processes that it was starting at that moment.
#[cfg(unix)]
#[tokio::test]
async fn bash_halt_leaves_nothing_behind() {
    let own_group = "set -m; sleep 60 & echo $! > group; wait";
    let busy = "echo $$ > group; for i in 1 2 3 4 5 6 7 8; do \
        while :; do sleep 60 & kill -9 $!; wait $!; done > /dev/null 2>&1 & done; wait";
    for command in [own_group, busy, busy, busy, busy, busy] {
        let dir = scratch_dir();
        let group_file = dir.join("group");
        let mut task = AbortTaskOnDrop::new(tokio::spawn(async move {
            bash::BashTool::for_cwd(dir)
                .execute("halt-all", json!({ "command": command }))
                .await
        }));
        let process_group = wait_for_pid(&group_file).await;
        let mut cleanup = PidCleanup {
            process_group,
            pids: Vec::new(),
            armed: true,
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        task.abort();
        let join = task
            .join()
            .await
            .expect_err("aborted tool future must not complete");
        assert!(join.is_cancelled());
        // SAFETY: signal 0 only asks whether the group has a process.
        let is_empty = || unsafe { libc::kill(-process_group, 0) } != 0;
        for _ in 0..100 {
            if is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(is_empty(), "`{command}` survived Halt cancellation");
        cleanup.disarm();
    }
}

/// What a command left running, as its result describes it. Stopped at the end
/// of the test.
#[cfg(unix)]
struct Background {
    stop: Option<String>,
    log: PathBuf,
}

#[cfg(unix)]
impl Background {
    /// Run a command that ends with `exit` but leaves something running. Returns
    /// what the result shows of its output.
    async fn start(
        dir: &std::path::Path,
        command: &str,
        exit: impl std::fmt::Display,
    ) -> (String, Self) {
        let start = std::time::Instant::now();
        let result = bash::BashTool::for_cwd(dir.to_path_buf())
            .execute("1", json!({ "command": command, "timeout_ms": 30_000 }))
            .await
            .unwrap_or_else(|error| panic!("`{command}`: {error}"));
        // Login files can take seconds on a hosted runner.
        let budget = std::time::Duration::from_secs(20);
        assert!(start.elapsed() < budget, "`{command}` waited for its limit");
        let text = result.content[0].as_text().unwrap();
        let note = format!("\n[exit {exit}; a background process is still running");
        let (output, note) = text
            .rsplit_once(&note)
            .unwrap_or_else(|| panic!("`{command}` left nothing running: {text}"));
        let (stop, log) = note
            .strip_suffix(']')
            .and_then(|note| note.split_once("; any further output goes to "))
            .unwrap_or_else(|| panic!("unexpected note: {note}"));
        let stop = stop.strip_prefix("; stop it with: ").map(str::to_owned);
        let log = PathBuf::from(log);
        (output.to_owned(), Self { stop, log })
    }

    /// Run the command that the result names. Returns whether there was
    /// something to stop.
    fn stop(&self) -> bool {
        self.stop.as_ref().is_some_and(|stop| {
            let mut bash = std::process::Command::new("bash");
            bash.args(["-c", stop]).output().unwrap().status.success()
        })
    }

    /// The log, once nothing can print to it any more.
    async fn finished_log(&self) -> String {
        for _ in 0..500 {
            let log = std::fs::read_to_string(&self.log).unwrap();
            let end = "\n[background process ended, or closed its output]\n";
            if let Some(log) = log.strip_suffix(end) {
                return log.to_owned();
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the background process did not end");
    }
}

#[cfg(unix)]
impl Drop for Background {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_file(&self.log);
    }
}

/// Waits for a file, but not for ever, so that nothing is left when a test fails.
#[cfg(unix)]
const WAIT_FOR_GO: &str = "for i in $(seq 600); do [ -e go ] && break; sleep 0.1; done";

/// A server in the background keeps the output of its command open. A subshell
/// around it does so too, even when the server prints elsewhere.
#[cfg(unix)]
#[tokio::test]
async fn bash_does_not_wait_for_a_background_process() {
    for (command, code) in [
        ("cd / && nohup sleep 60 > /dev/null 2>&1 & echo started", 0),
        ("sleep 60 & echo started; exit 3", 3),
    ] {
        let (output, background) = Background::start(&scratch_dir(), command, code).await;
        assert_eq!(output, "started\n", "{command}");
        assert!(background.stop(), "`{command}` was killed");
        assert_eq!(background.finished_log().await, "started\n", "{command}");
    }
}

/// The log has what the result shows, and then what is printed later.
#[cfg(unix)]
#[tokio::test]
async fn bash_logs_what_a_background_process_prints() {
    let dir = scratch_dir();
    let command = format!("echo now; ({WAIT_FOR_GO}; echo later; echo oops >&2) &");
    let (output, background) = Background::start(&dir, &command, 0).await;
    assert_eq!(output, "now\n");
    std::fs::write(dir.join("go"), "").unwrap();
    let log = background.finished_log().await;
    // The two streams have no order.
    assert!(
        ["now\nlater\noops\n", "now\noops\nlater\n"].contains(&log.as_str()),
        "{log}"
    );
}

/// The result names the process groups that are still there, which need not be
/// that of the shell.
#[cfg(unix)]
#[tokio::test]
async fn bash_says_how_to_stop_a_background_process() {
    let command = "set -m; sleep 60 & echo $!";
    let (output, background) = Background::start(&scratch_dir(), command, 0).await;
    let stop = format!("kill -- -{}", output.trim_end());
    assert_eq!(background.stop, Some(stop));

    // Nothing is known about what has a session of its own.
    let dir = scratch_dir();
    let command = format!(
        "perl -MPOSIX -e 'setsid; exec @ARGV' sh -c 'echo $$ > pid; {WAIT_FOR_GO}; echo bye' & \
         until [ -s pid ]; do sleep 0.1; done"
    );
    let (_, background) = Background::start(&dir, &command, 0).await;
    let pid = wait_for_pid(&dir.join("pid")).await;
    let mut cleanup = PidCleanup {
        process_group: pid,
        pids: vec![pid],
        armed: true,
    };
    assert_eq!(background.stop, None);
    std::fs::write(dir.join("go"), "").unwrap();
    assert_eq!(background.finished_log().await, "bye\n");
    cleanup.disarm();
}

/// Without a log, nobody can read what the process prints, so it is stopped. What
/// the command did is still reported.
#[cfg(unix)]
#[tokio::test]
async fn bash_keeps_the_result_when_a_background_process_gets_no_log() {
    const NAME: &str = "bash_keeps_the_result_when_a_background_process_gets_no_log";
    if std::env::temp_dir().exists() {
        run_again(NAME, &std::env::temp_dir().join("ocean-test-missing"));
        return;
    }
    let text = run_bash("echo built; echo warned >&2; sleep 60 & echo $!; exit 3").await;
    let (output, note) = text
        .split_once("\n[exit 3; a background process ")
        .expect(&text);
    let pid = output
        .strip_prefix("built\n")
        .and_then(|output| output.strip_suffix("\n[stderr]\nwarned\n"))
        .expect(&text);
    let reason = note.strip_prefix("was stopped: no log for its output: ");
    assert!(reason.is_some_and(|reason| reason.len() > 1), "{text}");
    assert!(wait_until_not_running(pid.parse().unwrap()).await);
}

/// Run a test of this file in a process of its own, because the temporary folder
/// is one for a whole process.
#[cfg(unix)]
fn run_again(test: &str, temp: &std::path::Path) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env("TMPDIR", temp)
        .output()
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    let text = String::from_utf8_lossy(&text);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}"
    );
}

/// What ends with the shell, or a moment later, was not left running.
#[cfg(unix)]
#[tokio::test]
async fn bash_waits_for_what_ends_with_the_shell() {
    for (command, expected) in [
        ("sleep 1 & wait", "\n[exit 0]"),
        ("echo late > >(sleep 0.2; cat)", "late\n\n[exit 0]"),
    ] {
        let result = bash::BashTool::new()
            .execute("1", json!({ "command": command }))
            .await
            .unwrap();
        assert_eq!(result.content[0].as_text(), Some(expected), "{command}");
    }
}

/// A command that somebody pauses, for example to free the computer, has not
/// ended. The background loop lets this one go on.
#[cfg(unix)]
#[tokio::test]
async fn bash_waits_for_a_paused_command() {
    let command = "while sleep 0.3 && kill -CONT $$; do :; done > /dev/null 2>&1 & \
        kill -STOP $$; sleep 2; echo finished";
    assert_eq!(run_bash(command).await, "finished\n\n[exit 0]");

    let command = "echo paused; kill -STOP $$; echo x";
    time_out(&scratch_dir(), command, |rest| rest == "\npaused\n").await;
}

/// Output without a pause hides neither the time limit nor the end of the shell,
/// and does not fill the disk.
#[cfg(unix)]
#[tokio::test]
async fn bash_keeps_time_while_a_command_prints_without_a_pause() {
    let dir = scratch_dir();
    time_out(&dir, "yes", |rest| rest.starts_with("\n[stdout]\ny\ny\n")).await;

    let (output, background) = Background::start(&dir, "yes & sleep 0.1", 0).await;
    assert!(output.starts_with("[stdout]\ny\ny\n"));
    assert!(output.len() < 24_000, "{} bytes", output.len());
    assert!(background.stop());
    let log = background.finished_log().await;
    assert!(log.ends_with("\ny\ny\n"));
    assert!(log.len() < 9 * 1024 * 1024, "{} bytes", log.len());
}

/// Halt stops everything until the call has returned, also when the shell has
/// ended already.
#[cfg(unix)]
#[tokio::test]
async fn bash_halt_kills_what_an_ended_shell_left_running() {
    let dir = scratch_dir();
    let (shell_file, child_file) = (dir.join("shell"), dir.join("child"));
    let command = "sleep 60 & echo $! > child; echo $$ > shell";
    let mut task = AbortTaskOnDrop::new(tokio::spawn(async move {
        bash::BashTool::for_cwd(dir)
            .execute("halt-background", json!({ "command": command }))
            .await
    }));
    let shell = wait_for_pid(&shell_file).await;
    let child = wait_for_pid(&child_file).await;
    let mut cleanup = PidCleanup {
        process_group: shell,
        pids: vec![child],
        armed: true,
    };
    assert!(wait_until_not_running(shell).await);
    assert!(process_is_running(child));

    task.abort();
    let join = task
        .join()
        .await
        .expect_err("aborted tool future must not complete");
    assert!(join.is_cancelled());
    assert!(
        wait_until_not_running(child).await,
        "background process {child} survived Halt cancellation"
    );
    cleanup.disarm();
}

/// Run a command that ends by itself.
#[cfg(unix)]
async fn run_bash(command: &str) -> String {
    let result = bash::BashTool::new()
        .execute("1", json!({ "command": command }))
        .await
        .unwrap_or_else(|error| panic!("`{command}`: {error}"));
    result.content[0].as_text().unwrap().to_owned()
}

/// What a result says after the exit code when a pipeline hid a failure. Bash
/// before 5.2 does not tell Ocean about it.
#[cfg(unix)]
fn stages(codes: &str) -> String {
    let is_new = r#"[ "${BASH_VERSINFO[0]}${BASH_VERSINFO[1]}" -ge 52 ]"#;
    let mut bash = std::process::Command::new("bash");
    match bash.args(["-c", is_new]).status().unwrap().success() {
        true => format!("; pipeline stages exited {codes}"),
        false => String::new(),
    }
}

/// `cargo test | tail` returns the exit code of `tail`.
#[cfg(unix)]
#[tokio::test]
async fn bash_reports_every_stage_when_a_pipeline_hides_a_failure() {
    for (command, output, exit, codes) in [
        ("(echo boom; exit 101) | tail -n 5", "boom\n", 0, "101 0"),
        ("false | false", "", 1, "1 1"),
        ("cd / && echo a | grep b | cat", "", 0, "0 1 0"),
        // `exit` runs `~/.bash_logout` first, which would hide the stages.
        (
            "HOME=/nosuch; nosuch 2>/dev/null | cat; exit 3",
            "",
            3,
            "127 0",
        ),
        ("set -o pipefail; false | true", "", 1, "1 0"),
        // No redirection may replace a file here, and a failure ends the shell.
        ("set -eC; false | true", "", 0, "1 0"),
        ("echo() { :; }; false | true", "", 0, "1 0"),
    ] {
        let expected = format!("{output}\n[exit {exit}{}]", stages(codes));
        assert_eq!(run_bash(command).await, expected, "{command}");
    }

    let dir = scratch_dir();
    let exit = format!("0{}", stages("1 0"));
    Background::start(&dir, "sleep 60 & false | true", exit).await;
    time_out(&dir, "(echo boom; exit 3) | cat; sleep 60", |rest| {
        rest == "\nboom\n"
    })
    .await;
}

/// Only the last stage can fail here, or `head` has read enough and that stops
/// the program before it.
#[cfg(unix)]
#[tokio::test]
async fn bash_adds_nothing_when_no_stage_hides_a_failure() {
    for (command, expected) in [
        ("yes | head -n 1", "y\n\n[exit 0]"),
        ("echo a | cat", "a\n\n[exit 0]"),
        ("echo a | grep b", "\n[exit 1]"),
        ("true || false", "\n[exit 0]"),
        ("echo 'a|b'", "a|b\n\n[exit 0]"),
    ] {
        assert_eq!(run_bash(command).await, expected, "{command}");
    }
}

/// A command must not notice what Ocean does to learn about its stages.
#[cfg(unix)]
#[tokio::test]
async fn bash_runs_a_pipeline_like_any_shell() {
    for command in [
        "trap 'echo own trap' EXIT; false | true",
        "true | true; nosuch\nnosuch; echo $LINENO",
        "env | grep OCEAN_EXIT",
        "trap 'echo debug' DEBUG; true | true",
        "true || true; set -x; true",
        "false | true; exec echo last",
        "kill -9 $$ | true",
        // Here the shell itself fails, which old versions forget in a trap.
        "set -eu; true | true; echo \"$nope\"; echo on",
        "set -e; true | true; . ./missing.env; echo on",
        "true | true; : \"${nope:?}\"; echo on",
        "true | true; exec nosuch",
    ] {
        let direct = std::process::Command::new("bash")
            .args(["-lc", command])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let mut expected = String::from_utf8(direct.stdout).unwrap();
        if !direct.stderr.is_empty() {
            expected.push_str("[stderr]\n");
            expected.push_str(&String::from_utf8(direct.stderr).unwrap());
        }
        let code = direct.status.code().unwrap_or(-1);
        expected.push_str(&format!("\n[exit {code}]"));
        assert_eq!(run_bash(command).await, expected, "{command}");
    }

    let strict = "set -euo pipefail; echo \"$nope\" | cat; echo on";
    let text = run_bash(strict).await;
    let stopped = text.starts_with("[stderr]\n") && !text.contains("\n[exit 0");
    assert!(stopped, "{text}");

    // Only a syntax error shows it, because it quotes the whole first line. That
    // must stay short.
    let error = run_bash("echo (a | b").await;
    let quoted = "`eval \"$OCEAN_EXIT_TRAP\"; echo (a | b'\n";
    assert!(error.contains(quoted), "{error}");
}

/// Ocean gets the stages in a temporary file. The test runs itself again to have
/// a temporary folder for itself, with a name that needs quotes.
#[cfg(unix)]
#[tokio::test]
async fn bash_leaves_no_file_behind_after_a_pipeline() {
    const NAME: &str = "bash_leaves_no_file_behind_after_a_pipeline";
    const FOLDER: &str = "it's \"$HOME\" & more";
    let temp = std::env::temp_dir();
    if !temp.ends_with(FOLDER) {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join(FOLDER);
        std::fs::create_dir(&folder).unwrap();
        run_again(NAME, &folder);
        return;
    }
    let is_empty = || std::fs::read_dir(&temp).unwrap().next().is_none();
    let outside = temp.parent().unwrap();
    let command = "echo \"$TMPDIR\"/*";

    let text = run_bash(&format!("{command} | cat; false | true")).await;
    let expected = format!("{}/ocean-stages-", temp.display());
    assert!(text.starts_with(&expected), "{text}");
    let end = format!("\n[exit 0{}]", stages("1 0"));
    assert!(text.ends_with(&end), "{text}");
    assert!(is_empty(), "after its end");

    let expected = format!("\n{expected}");
    let endless = format!("{command} | cat; sleep 60");
    time_out(outside, &endless, |rest| rest.starts_with(&expected)).await;
    assert!(is_empty(), "after its time limit");

    let dir = outside.to_owned();
    let mut task = AbortTaskOnDrop::new(tokio::spawn(async move {
        bash::BashTool::for_cwd(dir)
            .execute(
                "halt",
                json!({ "command": "echo $$ | cat > shell; sleep 60" }),
            )
            .await
    }));
    wait_for_pid(&outside.join("shell")).await;
    assert!(!is_empty());
    task.abort();
    assert!(task.join().await.unwrap_err().is_cancelled());
    assert!(is_empty(), "after a halt");

    let (_, background) = Background::start(outside, "sleep 60 & true | true", 0).await;
    std::fs::remove_file(&background.log).unwrap();
    assert!(is_empty(), "with a background process");

    // Without the folder there is no report, and no other change.
    let text = run_bash("rm -r \"$TMPDIR\"; set -e; false | true").await;
    assert_eq!(text, "\n[exit 0]");
    assert!(!temp.exists());
}

/// stdin is closed, not inherited: a command that reads stdin terminates
/// (EOF) instead of hanging until the timeout.
///
/// The elapsed budget proves "did not hang until timeout_ms", NOT "was fast":
/// `bash -l` sources the host's profile scripts, which cost multiple seconds
/// on GitHub's ubuntu runners (nvm/sdkman et al). A hang pins elapsed at
/// timeout_ms, so any comfortable margin under it is decisive.
#[tokio::test]
async fn bash_stdin_is_closed_so_reads_terminate() {
    const TIMEOUT_MS: u64 = 15_000;
    const NO_HANG_BUDGET_MS: u64 = 8_000;
    let start = std::time::Instant::now();
    let res = bash::BashTool::new()
        .execute(
            "1",
            json!({ "command": "cat; echo done-after-cat", "timeout_ms": TIMEOUT_MS }),
        )
        .await
        .expect("cat on closed stdin returns immediately");
    let text = res.content[0].as_text().unwrap();
    assert!(text.contains("done-after-cat"));
    assert!(
        start.elapsed() < std::time::Duration::from_millis(NO_HANG_BUDGET_MS),
        "must not hang waiting for stdin (elapsed {:?} of the {TIMEOUT_MS}ms timeout)",
        start.elapsed()
    );
}

/// Output capture is bounded: a command that floods stdout is capped at the
/// capture limit with an explicit notice, while still running to completion
/// (exit code preserved).
#[tokio::test]
async fn bash_output_capture_is_capped() {
    // ~8MiB of zeros, well over the 2MiB cap.
    let res = bash::BashTool::new()
        .execute(
            "1",
            json!({ "command": "head -c 8388608 /dev/zero | tr '\\0' 'x'; echo; echo tail-marker >&2", "timeout_ms": 30000 }),
        )
        .await
        .expect("flooding command still completes");
    let text = res.content[0].as_text().unwrap();
    assert!(
        text.contains("[stdout: bytes 0..10000 of 8388609; full stream unavailable"),
        "cap notice must be present"
    );
    assert!(
        text.len() < 3 * 1024 * 1024,
        "captured output must be bounded, got {} bytes",
        text.len()
    );
    assert!(
        text.contains("tail-marker"),
        "stderr still captured; command ran to completion"
    );
    assert!(text.contains("[exit 0]"));
}

/// grep is regex-first: a pattern with regex syntax matches structurally.
#[tokio::test]
async fn grep_matches_regex_patterns() {
    let dir = scratch_dir();
    std::fs::write(
        dir.join("code.rs"),
        "fn run_agent() {}\nfn   run_helper() {}\nlet x = 1;\n",
    )
    .unwrap();

    for engine in SEARCH_ENGINES {
        let res = grep::GrepTool::for_cwd(dir.clone())
            .with_engine(engine)
            .execute("1", json!({ "pattern": r"fn\s+run_\w+" }))
            .await
            .unwrap();
        let text = res.content[0].as_text().unwrap();
        assert!(text.contains("run_agent"), "regex must match, got: {text}");
        assert!(
            text.contains("run_helper"),
            "multi-space regex must match, got: {text}"
        );
        assert!(!text.contains("let x"), "non-matches excluded");
    }
}

/// An invalid regex falls back to literal substring search with an explicit
/// note — a model that meant `foo(` literally still gets its matches.
#[tokio::test]
async fn grep_invalid_regex_falls_back_to_literal() {
    let dir = scratch_dir();
    std::fs::write(dir.join("code.rs"), "call foo( now\nother line\n").unwrap();

    for engine in SEARCH_ENGINES {
        let res = grep::GrepTool::for_cwd(dir.clone())
            .with_engine(engine)
            .execute("1", json!({ "pattern": "foo(" }))
            .await
            .unwrap();
        let text = res.content[0].as_text().unwrap();
        assert!(
            text.contains("not valid regex"),
            "fallback note present, got: {text}"
        );
        assert!(text.contains("call foo( now"), "literal match found");
    }
}

/// A matched line is clipped, never dumped whole: one giant minified line must
/// not balloon the output.
#[tokio::test]
async fn grep_clips_enormous_matched_lines() {
    let dir = scratch_dir();
    let giant = format!("needle {}", "x".repeat(100_000));
    std::fs::write(dir.join("min.js"), &giant).unwrap();

    for engine in SEARCH_ENGINES {
        let res = grep::GrepTool::for_cwd(dir.clone())
            .with_engine(engine)
            .execute("1", json!({ "pattern": "needle" }))
            .await
            .unwrap();
        let text = res.content[0].as_text().unwrap();
        assert!(text.contains("[line clipped]"), "clip marker present");
        assert!(
            text.len() < 2_000,
            "output stays small, got {} bytes",
            text.len()
        );
    }
}
