//! `ocean mcp`, with the settings in a temporary folder and a stub daemon.
#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    thread,
};

use serde_json::{json, Value};

const KEY: &str = "fixture-owner-key";

struct Home {
    dir: tempfile::TempDir,
    url: String,
}

impl Home {
    /// A home whose daemon does not run.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("operator.key");
        fs::write(&key, KEY).unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        Self {
            dir,
            url: "http://127.0.0.1:1".into(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-rs"));
        command
            .env_clear()
            .env("HOME", self.path())
            .env("OCEAN_CONFIG_DIR", self.path())
            .current_dir(self.path())
            .stdin(Stdio::null())
            .args(["--url", &self.url, "mcp"])
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// What a command that succeeds prints.
    fn says(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Why a command fails.
    fn refuses(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stderr).unwrap()
    }

    fn settings(&self) -> String {
        fs::read_to_string(self.path().join("ocean.toml")).unwrap_or_default()
    }
}

/// Every request: its first line, the key that came with it and its body.
type Seen = Arc<Mutex<Vec<(String, Option<String>, Value)>>>;

/// A daemon that gives these answers by the first line of a request, each until
/// the next for the same line, and never ends.
fn daemon(answers: Vec<(&'static str, u16, Value)>) -> (Home, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = Home {
        url: format!("http://{}", listener.local_addr().unwrap()),
        ..Home::new()
    };
    let seen = Seen::default();
    let requests = seen.clone();
    let mut answers = answers;
    thread::spawn(move || loop {
        let mut stream = BufReader::new(listener.accept().unwrap().0);
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        let line = line.trim_end().trim_end_matches(" HTTP/1.1").to_owned();
        let (mut key, mut length) = (None, 0);
        loop {
            let mut header = String::new();
            stream.read_line(&mut header).unwrap();
            let Some((name, value)) = header.trim_end().split_once(": ") else {
                break;
            };
            match name.to_ascii_lowercase().as_str() {
                "x-ocean-operator" => key = Some(value.to_owned()),
                "content-length" => length = value.parse().unwrap(),
                _ => {}
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).unwrap();
        let body = serde_json::from_slice(&body).unwrap_or_default();
        requests.lock().unwrap().push((line.clone(), key, body));

        let fits = |(route, ..): &(&str, u16, Value)| *route == line;
        let first = answers.iter().position(fits);
        let more = answers.iter().filter(|answer| fits(answer)).count() > 1;
        let (status, answer) = match first {
            Some(first) if more => {
                let (_, status, answer) = answers.remove(first);
                (status, answer)
            }
            Some(first) => (answers[first].1, answers[first].2.clone()),
            None => (404, Value::Null),
        };
        let answer = answer.to_string();
        let _ = write!(
            stream.get_mut(),
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        );
    });
    (home, seen)
}

fn servers(servers: Value) -> Value {
    json!({"servers": servers, "settings_problems": []})
}

#[test]
fn an_added_server_is_in_the_settings_and_the_daemon_is_told() {
    let ready = json!([
        {"name": "other", "state": "ready", "tools": []},
        {"name": "tracker", "state": "ready", "tools": ["get", "list"]},
    ]);
    let (home, seen) = daemon(vec![("POST /v1/mcp/reload", 200, servers(ready))]);
    let mine = "# mine\n[roles]\nfast = \"a/b\"\n";
    fs::write(home.path().join("ocean.toml"), mine).unwrap();
    let said = home.says(&[
        "add",
        "tracker",
        "https://tools.example.com/mcp",
        "--header",
        "Authorization: Bearer ${TRACKER_TOKEN}",
        "--deny-tool",
        "delete_*",
    ]);
    assert!(said.contains("TRACKER_TOKEN  for `tracker`\n"), "{said}");
    assert!(said.contains("tools.env"), "{said}");
    assert!(said.contains("tracker  is ready with 2 tools"), "{said}");
    assert!(!said.contains("other"), "{said}");
    assert_eq!(
        home.settings(),
        format!(
            "{mine}\n[[mcp.server]]\nname = \"tracker\"\n\
             url = \"https://tools.example.com/mcp\"\ndeny_tools = [\"delete_*\"]\n\
             headers = {{ Authorization = \"Bearer ${{TRACKER_TOKEN}}\" }}\n"
        )
    );
    let told = [("POST /v1/mcp/reload".into(), Some(KEY.into()), Value::Null)];
    assert_eq!(*seen.lock().unwrap(), told);
}

#[test]
fn without_a_daemon_the_entries_still_change() {
    let home = Home::new();
    fs::write(home.path().join("tools.env"), "NOTES_KEY=x\n").unwrap();
    let said = home.says(&[
        "add",
        "notes",
        "--env",
        "NOTES_KEY",
        "--timeout-secs",
        "90",
        "--",
        "npx",
        "-y",
        "notes-server",
    ]);
    assert!(said.contains("next turn or start"), "{said}");
    assert!(!said.contains("no value"), "{said}");
    let entry = "[[mcp.server]]\nname = \"notes\"\ncommand = \"npx\"\n\
                 args = [\"-y\", \"notes-server\"]\nenv = [\"NOTES_KEY\"]\ntimeout_secs = 90\n";
    assert_eq!(home.settings(), entry);

    // A daemon that has another owner's key does not read this file.
    let refusal = json!({"ok": false, "error": "operator_credential_invalid"});
    let (elsewhere, _) = daemon(vec![("POST /v1/mcp/reload", 403, refusal)]);
    let said = elsewhere.says(&["add", "notes", "https://tools.example.com"]);
    assert!(said.contains("uses another config folder"), "{said}");

    let again = home.refuses(&["add", "notes", "https://tools.example.com"]);
    assert!(again.contains("already"), "{again}");
    assert_eq!(home.settings(), entry);

    home.says(&["remove", "notes"]);
    assert_eq!(home.settings(), "");
    home.refuses(&["remove", "notes"]);
}

#[test]
fn the_entries_of_a_daemon_on_another_machine_are_not_changed_here() {
    let mut home = Home::new();
    home.says(&["add", "notes", "--", "server"]);
    let before = home.settings();
    fs::write(
        home.path().join("theirs.json"),
        "{\"mcpServers\": {\"a\": {\"command\": \"a\"}}}",
    )
    .unwrap();
    home.url = "http://192.0.2.1:4780".into();
    for args in [
        &["add", "far", "https://tools.example.com"][..],
        &["import", "theirs.json"],
        &["remove", "notes"],
    ] {
        let why = home.refuses(args);
        assert!(why.contains("another machine"), "{why}");
    }
    assert_eq!(home.settings(), before);
}

#[test]
fn a_secret_is_refused_and_not_repeated() {
    let home = Home::new();
    let url = "https://tools.example.com";
    for args in [
        &["add", "a", url, "--header", "Authorization: Bearer hunter2"][..],
        &["add", "a", url, "--header", "hunter2"],
        &["add", "a", "--env", "KEY=hunter2", "--", "server"],
    ] {
        let why = home.refuses(args);
        assert!(!why.contains("hunter2"), "{why}");
    }
    for args in [
        &["add", "a"][..],
        &["add", "a", url, "--", "server"],
        &["add", "a", url, "--env", "KEY"],
        &["add", "a", "--header", "A: ${B}", "--", "server"],
        &["add", "a__b", url],
    ] {
        home.refuses(args);
    }
    assert_eq!(home.settings(), "");
}

#[test]
fn a_removed_server_takes_its_login_along_unless_another_uses_it() {
    let home = Home::new();
    let logins = home.path().join("mcp-logins.json");
    let (a, b) = ("https://a.example.com/", "https://b.example.com/mcp");
    fs::write(&logins, json!({a: {}, b: {}}).to_string()).unwrap();
    fs::set_permissions(&logins, fs::Permissions::from_mode(0o600)).unwrap();
    // One address in two spellings.
    for (name, url) in [("one", a), ("two", "https://A.example.com"), ("three", b)] {
        home.says(&["add", name, url]);
    }
    let left = || serde_json::from_slice::<Value>(&fs::read(&logins).unwrap()).unwrap();
    home.says(&["remove", "one"]);
    assert_eq!(left(), json!({a: {}, b: {}}));
    let said = home.says(&["remove", "two"]);
    assert!(said.contains("login is forgotten"), "{said}");
    assert_eq!(left(), json!({b: {}}));

    // Also if Ocean refuses the entry, or the other one with this address.
    let file = home.path().join("ocean.toml");
    let before = home.settings();
    for wrong in ["timeout_secs = 0", "transport = \"sse\"", "enabled = 3"] {
        fs::write(&logins, json!({a: {}, b: {}}).to_string()).unwrap();
        let entry = |name| format!("\n[[mcp.server]]\n{name}url = \"{a}\"\n{wrong}\n");
        let entries = entry("name = \"one\"\n") + &entry("name = \"two\"\n");
        fs::write(&file, before.clone() + &entries).unwrap();
        home.says(&["remove", "one"]);
        assert_eq!(left(), json!({a: {}, b: {}}), "{wrong}");
        home.says(&["remove", "two"]);
        assert_eq!(left(), json!({b: {}}), "{wrong}");
    }

    // A line that cannot be read may hold a key.
    fs::write(&file, format!("{before}\n[roles]\nfast = \"hunter2\n")).unwrap();
    let why = home.refuses(&["remove", "three"]);
    assert!(
        why.contains("not valid TOML") && !why.contains("hunter2"),
        "{why}"
    );
    fs::write(&file, &before).unwrap();

    // A sign-in may end well just before the daemon hears of the removal.
    let mut home = home;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    home.url = format!("http://{}", listener.local_addr().unwrap());
    fs::write(&logins, "{}").unwrap();
    let file = logins.clone();
    let daemon = thread::spawn(move || {
        let _asked = listener.accept().unwrap();
        fs::write(file, json!({b: {}}).to_string()).unwrap();
    });
    home.says(&["remove", "three"]);
    daemon.join().unwrap();
    let left: Value = serde_json::from_slice(&fs::read(&logins).unwrap()).unwrap();
    assert_eq!(left, json!({}));
}

#[test]
fn servers_of_claude_code_are_taken_over_without_a_secret() {
    let home = Home::new();
    home.says(&["add", "taken", "https://taken.example.com"]);
    let folder = home.path().canonicalize().unwrap();
    let theirs = json!({
        "oauthAccount": {"accessToken": "hunter2"},
        "mcpServers": {
            "my_notes": {
                "command": "npx", "args": ["-y", "notes-server"],
                "env": {"NOTES_KEY": "hunter2"},
            },
            "tracker": {
                "type": "http", "url": "https://tools.example.com/mcp",
                "headers": {"X-Api-Key": "hunter2"},
            },
            "both": {"command": "for-all-folders"},
            "chat": {
                "type": "http", "url": "https://chat.example.com/s/hunter3/mcp",
                "oauth": {"clientId": "12.34", "callbackPort": 3118},
            },
            "odd": {"command": "server", "args": null, "env": {"A": "hunter2"}},
            "taken": {"command": "other"},
            "old": {"type": "sse", "url": "https://old.example.com/sse"},
            "filled": {"command": "server", "args": ["--key", "${KEY}"]},
            "ocean": {"command": "/opt/ocean/ocean-mcp", "args": ["serve"]},
        },
        "projects": {
            folder.to_str().unwrap(): {"mcpServers": {"both": {"command": "for-this-folder"}}},
            "/elsewhere": {"mcpServers": {"elsewhere": {"command": "server"}}},
            "/odd": {"mcpServers": ["hunter2"]},
        },
    });
    let file = home.path().join("theirs.json");
    fs::write(&file, theirs.to_string()).unwrap();
    let said = home.says(&["import", "theirs.json"]);
    for line in [
        "`my_notes` is taken over as `my-notes`",
        "`tracker` is taken over",
        "NOTES_KEY  for `my-notes`",
        "TRACKER_X_API_KEY  for `tracker`, the whole value of its header `X-Api-Key`",
        "`taken` is left out: Ocean has a tool server `taken` already",
        "`old` is left out: it uses SSE",
        "`filled` is left out: its command or address holds a ${VARIABLE}",
        "`ocean` is left out: it is Ocean itself",
        "`odd` is left out: its entry cannot be read",
        "Check what it now has for `chat`, `my-notes`.",
    ] {
        assert!(said.contains(line), "{line}\n{said}");
    }
    let settings = home.settings();
    assert!(!format!("{said}{settings}").contains("hunter2"));
    assert!(!said.contains("hunter3"), "{said}");
    let entries = ocean_agent::Settings::load(home.path());
    assert_eq!(entries.problems, []);
    let entries = entries.config.mcp.server;
    let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["taken", "both", "chat", "my-notes", "tracker"]);
    assert_eq!(entries[1].command.as_deref(), Some("for-this-folder"));
    assert_eq!(entries[2].client_id.as_deref(), Some("12.34"));
    assert_eq!(entries[2].callback_port.map(|port| port.get()), Some(3118));
    assert_eq!(entries[3].env, ["NOTES_KEY"]);
    assert_eq!(entries[4].headers["X-Api-Key"], "${TRACKER_X_API_KEY}");

    // A second time there is nothing left to do.
    home.says(&["import", "theirs.json"]);
    assert_eq!(home.settings(), settings);

    fs::write(&file, "{\"mcpServers\": \"hunter2\"}").unwrap();
    let why = home.refuses(&["import", "theirs.json"]);
    assert!(why.contains("line 1") && !why.contains("hunter2"), "{why}");
}

#[test]
fn a_list_says_what_to_do() {
    let mut found = servers(json!([
        {"name": "a", "state": "needs_sign_in", "tools": []},
        {"name": "long", "state": "down", "reason": "no answer", "next_try_in_secs": 8, "tools": []},
        {"name": "off", "state": "off", "tools": []},
    ]));
    let problem = json!({
        "section": "mcp.server", "line": 4, "reason": "`name` is missing", "refuses_turns": false,
    });
    found["settings_problems"] = json!([problem]);
    let (home, seen) = daemon(vec![
        ("GET /v1/mcp/servers", 200, found),
        ("GET /v1/mcp/servers", 200, servers(json!([]))),
    ]);
    assert_eq!(
        home.says(&["list"]),
        "a     needs a sign-in: `ocean mcp login a`\n\
         long  is down: no answer (next try in 8 s)\n\
         off   is turned off\n\
         Not in effect: mcp.server, line 4: `name` is missing\n"
    );
    assert!(home.says(&["list"]).contains("ocean mcp add NAME URL"));
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(_, key, _)| key.is_none()));
}

#[test]
fn a_sign_in_shows_the_page_takes_a_pasted_address_and_tests_the_server() {
    const LOGIN: &str = "GET /v1/mcp/servers/notes/login";
    const PASTE: &str = "PUT /v1/mcp/servers/notes/login";
    let page = "https://login.example.com/agree?state=x";
    let (home, seen) = daemon(vec![
        (
            "POST /v1/mcp/servers/notes/login",
            200,
            json!({"ok": true, "authorize_url": page, "host": "login.example.com"}),
        ),
        (
            PASTE,
            400,
            json!({"ok": false, "error": "address_refused", "message": "wrong page"}),
        ),
        (PASTE, 200, json!({"ok": true})),
        (LOGIN, 200, json!({"ok": true, "state": "pending"})),
        (LOGIN, 200, json!({"ok": true, "state": "pending"})),
        (LOGIN, 200, json!({"ok": true, "state": "succeeded"})),
        (
            "POST /v1/mcp/servers/notes/test",
            200,
            json!({"ok": true, "server": {"name": "notes", "state": "ready", "tools": ["a\u{1b}[2J"]}}),
        ),
    ]);
    let mut child = home
        .command(&["login", "notes"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "http://localhost/wrong\nhttp://localhost/right").unwrap();
    let output = child.wait_with_output().unwrap();
    drop(stdin);
    assert!(output.status.success());
    let said = String::from_utf8(output.stdout).unwrap();
    for text in [
        "at login.example.com",
        page,
        "wrong page",
        "You are signed in to `notes`.",
        "`notes` is ready with 1 tool\n  a [2J\n",
    ] {
        assert!(said.contains(text), "{text}\n{said}");
    }
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(_, key, _)| key.as_deref() == Some(KEY)));
    let pasted = seen.iter().filter(|(line, ..)| line == PASTE);
    let pasted: Vec<_> = pasted.map(|(_, _, body)| body["address"].clone()).collect();
    assert_eq!(pasted, ["http://localhost/wrong", "http://localhost/right"]);
}

#[test]
fn what_the_daemon_refuses_is_said() {
    let refusal = |code: &str| json!({"ok": false, "error": code});
    let down = json!({"name": "a", "state": "down", "reason": "gone", "tools": ["x"]});
    let (mut home, seen) = daemon(vec![
        (
            "POST /v1/mcp/servers/a/test",
            200,
            json!({"ok": true, "server": down}),
        ),
        (
            "POST /v1/mcp/servers/a/logout",
            403,
            refusal("operator_credential_invalid"),
        ),
        (
            "POST /v1/mcp/servers/a/logout",
            200,
            json!({"ok": true, "removed": false}),
        ),
        ("PUT /v1/mcp/servers/a/login", 200, json!({"ok": true})),
        (
            "GET /v1/mcp/servers/a/login",
            200,
            json!({"ok": true, "state": "failed", "message": "nobody agreed"}),
        ),
    ]);
    assert!(home.refuses(&["test", "a"]).contains("`a` is down: gone"));
    assert!(home.refuses(&["logout", "a"]).contains("config folder"));
    assert!(home.says(&["logout", "a"]).contains("had no login"));
    let failed = home.refuses(&["login", "a", "http://localhost/callback"]);
    assert!(failed.contains("nobody agreed"), "{failed}");
    assert!(home.refuses(&["test", "b"]).contains("too old"));

    // The key does not leave this machine.
    let asked = seen.lock().unwrap().len();
    home.url = home.url.replace("127.0.0.1", "192.0.2.1");
    assert!(home.refuses(&["test", "a"]).contains("this machine"));
    assert_eq!(seen.lock().unwrap().len(), asked);
}
