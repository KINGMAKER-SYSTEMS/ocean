//! `ocean hooks list`, `test` and `log`, with the settings in a temporary folder.
#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
};

use serde_json::json;

struct Home {
    dir: tempfile::TempDir,
    url: String,
}

impl Home {
    fn new(settings: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("ocean.toml"), settings).unwrap();
        Self {
            dir,
            url: "http://127.0.0.1:1".into(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ocean-rs"))
            .env_clear()
            .env("HOME", self.path())
            .env("OCEAN_CONFIG_DIR", self.path())
            .env("PATH", "/usr/bin:/bin")
            .env("TOKEN", "canary")
            .current_dir(self.path())
            .stdin(Stdio::null())
            .args(["--url", &self.url, "hooks"])
            .args(args)
            .output()
            .unwrap()
    }

    fn says(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// What a command that fails prints, and why it does.
    fn refuses(&self, args: &[&str]) -> (String, String) {
        let output = self.run(args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (text(output.stdout), text(output.stderr))
    }
}

const GUARD: &str = r#"
[[hooks.PreToolUse]]
name = "guard"
command = "sh"
args = ["-c", 'grep -q "rm -rf" && echo "not that" >&2 && exit 2; env >&2; exit 0']
match = ["Bash"]
on_failure = "block"
"#;

#[test]
fn the_list_has_every_hook_and_every_mistake() {
    let settings = format!(
        "{GUARD}\n[[hooks.Stop]]\ncommand = 'true'\n\n\
         [[hooks.Stop]]\ncommand = 'false'\nenabled = false\n\n\
         [[hooks.TurnEnd]]\ncommand = './tell'\n"
    );
    let list = Home::new(&settings).says(&["list"]);
    let lines: Vec<_> = list.lines().collect();
    assert_eq!(
        lines[0],
        "guard   PreToolUse, only Bash, a failure stops the action"
    );
    assert!(lines[1].starts_with("        sh -c 'grep"), "{list}");
    assert_eq!(
        lines[2..6],
        [
            "Stop#1  Stop",
            "        true",
            "Stop#2  Stop, turned off",
            "        false"
        ]
    );
    assert!(
        lines[6].starts_with("Not in effect: hooks.TurnEnd, line "),
        "{list}"
    );
    assert_eq!(lines.len(), 7, "{list}");

    let empty = Home::new("").says(&["list"]);
    assert!(empty.contains("ocean hooks add tell-me"), "{empty}");
}

#[test]
fn a_test_shows_what_a_hook_gets_says_and_leads_to() {
    let home = Home::new(GUARD);
    let harmless = home.says(&["test", "guard"]);
    assert!(harmless.contains(r#""command": "ls""#), "{harmless}");
    assert!(harmless.contains("exit status: 0"), "{harmless}");
    assert!(harmless.ends_with("Ocean would go on.\n"), "{harmless}");
    // It runs as it would for the daemon.
    assert!(harmless.contains("  PATH="), "{harmless}");
    assert!(!harmless.contains("canary"), "{harmless}");

    let with = r#"{"tool_input": {"command": "rm -rf build"}}"#;
    let stopped = home.says(&["test", "guard", "--with", with]);
    let end = "Ocean would stop this: hook `guard`: not that\n";
    assert!(stopped.ends_with(end), "{stopped}");
    assert!(!stopped.contains("In a chat it would not run"));

    let with = r#"{"tool_name": "Write"}"#;
    let elsewhere = home.says(&["test", "guard", "--with", with]);
    assert!(
        elsewhere.contains("In a chat it would not run for this"),
        "{elsewhere}"
    );

    for (with, why) in [
        (r#"{"tool_inptu": {}}"#, "no field `tool_inptu`"),
        (r#"{"tool_name": 5}"#, "does not fit PreToolUse"),
        (r#"{"hook_event_name": "Stop"}"#, "not a hook of that event"),
        (r#"{"hook_event_name": "Stopp"}"#, "unknown event"),
        ("rm -rf", "takes a JSON object"),
    ] {
        let (shown, error) = home.refuses(&["test", "guard", "--with", with]);
        assert!(error.contains(why), "{error}");
        assert_eq!(shown, "", "nothing runs");
    }
    let (_, error) = home.refuses(&["test", "other"]);
    assert!(error.contains("no hook `other`"), "{error}");
}

#[test]
fn a_test_that_fails_says_why() {
    let broken = "[[hooks.PreToolUse]]\ncommand = 'sh'\n\
                  args = ['-c', 'echo typo >&2; exit 3']\non_failure = 'block'\n";
    let (shown, error) = Home::new(broken).refuses(&["test", "PreToolUse#1"]);
    let end = "hook `PreToolUse#1` failed: it exited with status 3: typo\n\
               Ocean would stop this: hook `PreToolUse#1` failed: it exited with status 3\n";
    assert!(shown.ends_with(end), "{shown}");
    assert!(error.contains("the hook failed"), "{error}");
}

/// `match` takes Ocean's names of the tools as well.
#[test]
fn a_test_knows_both_names_of_a_tool() {
    let elsewhere = "In a chat it would not run";
    let with = |name: &str| format!(r#"{{"tool_name": "{name}"}}"#);
    for (own, shared) in [
        ("bash", "Bash"),
        ("read", "Read"),
        ("write", "Write"),
        ("edit", "Edit"),
        ("hashline_edit", "Edit"),
        ("ast_edit_apply", "Edit"),
        ("glob", "Glob"),
        ("grep", "Grep"),
        ("web_fetch", "WebFetch"),
        ("web_search", "WebSearch"),
    ] {
        let home = Home::new(&format!(
            "[[hooks.PreToolUse]]\nname = 'own'\ncommand = 'true'\nmatch = ['{own}']\n"
        ));
        for args in [
            &["test", "own"][..],
            &["test", "own", "--with", &with(shared)],
        ] {
            let shown = home.says(args);
            let tool = format!(r#""tool_name": "{shared}""#);
            assert!(shown.contains(&tool), "{own}: {shown}");
            assert!(!shown.contains(elsewhere), "{own}: {shown}");
        }
        let other = home.says(&["test", "own", "--with", &with("mcp__notes__write")]);
        assert!(other.contains(elsewhere), "{own}: {other}");
    }
    let served = "[[hooks.PreToolUse]]\nname = 'own'\ncommand = 'true'\nmatch = ['mcp__.*']\n";
    let served = Home::new(served).says(&["test", "own", "--with", &with("mcp__notes__write")]);
    assert!(!served.contains(elsewhere), "{served}");
}

/// Every event has something made up that its hooks can read.
#[test]
fn a_hook_of_every_event_can_be_tested() {
    let mut settings = String::new();
    for event in ocean_hooks::HookEvent::ALL {
        settings += &format!(
            "[[hooks.{}]]\nname = 'all'\ncommand = 'sh'\nargs = ['-c', 'cat >> got']\n",
            event.as_str()
        );
    }
    // The first sample would not do for these.
    settings += "[[hooks.TurnEnd]]\nname = 'some'\ncommand = 'sh'\n\
                 args = ['-c', 'cat > some']\nmatch = ['repeat']\n\
                 kinds = ['factory']\nmin_secs = 500\n";
    let home = Home::new(&settings);
    let shown = home.says(&["test", "all"]);
    assert_eq!(shown.matches("Ocean would go on.").count(), 10, "{shown}");
    let got = fs::read_to_string(home.path().join("got")).unwrap();
    let got = serde_json::Deserializer::from_str(&got).into_iter::<serde_json::Value>();
    let got: Vec<_> = got
        .map(|it| it.unwrap()["hook_event_name"].clone())
        .collect();
    assert_eq!(got, ocean_hooks::HookEvent::ALL.map(|event| event.as_str()));

    let shown = home.says(&["test", "some"]);
    assert!(!shown.contains("In a chat it would not run"), "{shown}");
    let some = fs::read(home.path().join("some")).unwrap();
    let some: serde_json::Value = serde_json::from_slice(&some).unwrap();
    assert_eq!(some["outcome"], "repeat");

    // A field of one event is refused before anything runs.
    let (shown, error) = home.refuses(&["test", "all", "--with", r#"{"prompt": "hi"}"#]);
    assert!(
        shown.is_empty() && error.contains("hook_event_name"),
        "{error}"
    );
    let with = r#"{"hook_event_name": "UserPromptSubmit", "prompt": "hi"}"#;
    let shown = home.says(&["test", "all", "--with", with]);
    assert_eq!(shown.matches("Ocean would go on.").count(), 1, "{shown}");
}

/// A daemon that gives this one answer.
fn daemon(answer: serde_json::Value) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = BufReader::new(stream.try_clone().unwrap()).lines();
        let request: Vec<_> = request
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .collect();
        assert_eq!(request[0], "GET /v1/hooks HTTP/1.1");
        let body = answer.to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    url
}

#[test]
fn the_log_has_one_line_for_a_run() {
    let mut home = Home::new("");
    let (_, error) = home.refuses(&["log"]);
    assert!(error.contains("does it run?"), "{error}");

    let run = |more: serde_json::Value| {
        let mut run = json!({
            "at_ms": 1_800_000_000_000_i64, "hook": "guard", "event": "PreToolUse",
            "subject": "Bash", "result": "passed", "took_ms": 12,
            "session_id": "session", "turn_id": "turn"
        });
        let fields = run.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        run
    };
    home.url = daemon(json!({ "hooks": [], "settings_problems": [], "runs": [
        run(json!({})),
        run(json!({"result": "blocked", "failure": "it timed out after 60s"})),
        run(json!({"event": "Stop", "subject": null, "result": "blocked"})),
        run(json!({"subject": "a\u{1b}[2Jb", "ignored": ["`updatedInput`"]})),
    ] }));
    let log = home.says(&["log"]);
    let ends = [
        "  guard  PreToolUse Bash  passed  12 ms  session",
        "  guard  PreToolUse Bash  stopped it: it timed out after 60s  12 ms  session",
        "  guard  Stop  asked the model to go on  12 ms  session",
        "  guard  PreToolUse a [2Jb  passed; no effect: `updatedInput`  12 ms  session",
    ];
    assert_eq!(log.lines().count(), ends.len(), "{log}");
    for (line, end) in log.lines().zip(ends) {
        assert!(line.ends_with(end), "{line}");
    }
}
