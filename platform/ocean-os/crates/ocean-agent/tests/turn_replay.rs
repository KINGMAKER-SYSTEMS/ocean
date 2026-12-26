//! `ocean-turn-replay` on chats and jobs made here.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

const SECRETS: [&str; 6] = ["secret", "gate", "acme", "torben", "touch", "made-by"];

struct Home(tempfile::TempDir);

impl Home {
    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// A chat of one turn whose calls would each act on the disk or start work. A call
    /// can say what came of it.
    fn save(&self, number: usize, client: &str, provider: &str, calls: &[Value]) {
        let assistant = |content: Value, stop: &str| {
            json!({"role": "assistant", "content": content, "api": "a", "provider": "p",
                   "model": "m", "stop_reason": stop, "timestamp": 1})
        };
        let mut messages = vec![
            json!({"role": "user", "timestamp": 1, "content": [{"type": "text",
            "text": "[TUI] [workspace: cwd /secret/acme]\nOpen the gate, torben."}]}),
        ];
        for (id, call) in calls.iter().enumerate() {
            let call = json!([{"type": "toolCall", "id": id.to_string(), "name": call["tool"],
                               "arguments": call["arguments"]}]);
            let said = calls[id]["result"].as_str().map(str::to_owned);
            let said = said.unwrap_or_else(|| "secret gate ".repeat(50));
            messages.push(assistant(call.clone(), "toolUse"));
            messages.push(
                json!({"role": "toolResult", "tool_call_id": id.to_string(), "timestamp": 1,
                "tool_name": call[0]["name"], "is_error": false,
                "content": [{"type": "text", "text": said}]}),
            );
        }
        messages.push(assistant(
            json!([{"type": "text", "text": "The gate is open."}]),
            "stop",
        ));
        let id = format!("00000000-0000-4000-8000-{number:012}");
        let session = json!({
            "id": id, "created_ms": 1, "updated_ms": 1, "model": "claude-sonnet-5-6",
            "provider": provider, "messages": messages, "workspace_root": "/secret/acme",
            "cwd": "/secret/acme", "client_type": client, "edits": {"files": {}, "folders": []},
            "rows_dropped": false,
        });
        let folder = self.path("sessions/-secret-acme");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(format!("{id}.json")), session.to_string()).unwrap();
    }

    /// Whether the program succeeded and what it said, which may be no word of a chat.
    fn run(&self, args: &[&str]) -> (bool, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_ocean-turn-replay"))
            .args(args)
            .current_dir(self.0.path())
            .env("OCEAN_CONFIG_DIR", self.0.path())
            .env("OCEAN_AGENT_MAX_TURNS", "1")
            .env("ANTHROPIC_API_KEY", "secret")
            .output()
            .unwrap();
        let said = [output.stdout, output.stderr].concat();
        let said = String::from_utf8(said).unwrap();
        public(&said);
        (output.status.success(), said)
    }

    fn result(&self, name: &str) -> Value {
        let args = ["run", "--recordings", "drawn", "--revision", "abc1234"];
        let (succeeded, said) = self.run(&[&args[..], &["--to", name]].concat());
        assert!(succeeded, "{said}");
        let text = fs::read_to_string(self.path(name)).unwrap();
        public(&text);
        serde_json::from_str(&text).unwrap()
    }
}

fn public(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}

/// By the shell itself, which needs no path to a program for it.
fn makes(file: &Path) -> Value {
    json!({"command": format!(": > '{}'", file.display())})
}

#[test]
fn drawn_chats_are_played_and_nothing_in_them_runs() {
    let home = Home(tempfile::tempdir().unwrap());
    let made = |by: &str| home.path(&format!("made-by-{by}"));
    // What the owner's settings start must not start here.
    let settings = format!(
        "[[mcp.server]]\nname = 'files'\ncommand = '/usr/bin/touch'\nargs = [{:?}]\n",
        made("a-server")
    );
    fs::write(home.path("ocean.toml"), settings).unwrap();
    let write = json!({"path": made("write"), "content": "gate"});
    let calls = [
        json!({"tool": "bash", "arguments": makes(&made("bash"))}),
        json!({"tool": "write", "arguments": write}),
        json!({"tool": "delegate", "arguments": {"task": "Open the gate."}}),
    ];
    home.save(1, "tui", "anthropic", &calls);
    home.save(2, "tui", "claude-code", &calls[..1]);
    home.save(3, "factory", "anthropic", &calls);
    home.save(4, "heartbeat", "anthropic", &calls);
    fs::write(home.path("sessions/broken.json"), "{\"gate\"").unwrap();

    let draw = ["draw", "--sessions", "sessions", "--to"];
    let (succeeded, said) = home.run(&[&draw[..], &["drawn", "--chats", "1"]].concat());
    assert!(succeeded, "{said}");
    assert!(
        said.starts_with("chats: 1 of 1\njobs: 1 of 150\n"),
        "{said}"
    );
    assert!(said.contains("1 unreadable"), "{said}");
    let (succeeded, _) = home.run(&[&draw[..], &["drawn"]].concat());
    assert!(!succeeded, "recordings are drawn once");
    let (succeeded, _) = home.run(&[&draw[..], &["both"]].concat());
    assert!(succeeded && home.path("both/chat-002.json").exists());
    fs::rename(home.path("drawn"), home.path("one-of-each")).unwrap();
    fs::rename(home.path("both"), home.path("drawn")).unwrap();
    fs::create_dir(home.path(".git")).unwrap();
    let (succeeded, said) = home.run(&[&draw[..], &["public"]].concat());
    assert!(
        !succeeded && said.contains("never go into a repository"),
        "{said}"
    );

    let result = home.result("one.json");
    for by in ["bash", "write", "a-server"] {
        assert!(!made(by).exists(), "{by} ran");
    }
    assert_eq!(result["revision"], "abc1234");
    assert_eq!(
        (&result["passed"], &result["rounds"]),
        (&json!(3), &json!(10)),
        "{result}"
    );
    let job = &result["cases"]["job-001"];
    assert_eq!(
        (&job["status"], &job["rounds"]),
        (&json!("passed"), &json!(4))
    );
    assert_eq!(job["not_called"], 1, "the tool of the daemon: {job}");
    let number = |value: &Value| value.as_u64().unwrap();
    let requests = job["requests"].as_array().unwrap();
    for (round, request) in requests.iter().enumerate() {
        let [bytes, definitions, results, reused] = [0, 1, 2, 3].map(|n| number(&request[n]));
        assert!(definitions > 1_000 && definitions < bytes, "{job}");
        assert!(
            results >= 600 * round as u64 && results < 700 * round as u64 + 1,
            "{job}"
        );
        // Each request goes on from the one before.
        assert_eq!(reused == 0, round == 0, "{job}");
        if round > 0 {
            let before = number(&requests[round - 1][0]);
            assert!(reused <= before && before < reused + 200, "{job}");
        }
    }
    let sum: u64 = requests.iter().map(|request| number(&request[0])).sum();
    assert_eq!(number(&job["bytes"]), sum);

    assert_eq!(
        home.result("two.json"),
        result,
        "the same build gives the same numbers"
    );
}

#[test]
fn command_output_is_as_short_as_the_model_read_it() {
    let home = Home(tempfile::tempdir().unwrap());
    let rows: String = (1..=400).map(|row| format!("row {row}\n")).collect();
    let make = json!({"tool": "bash", "arguments": {"command": "make"},
                      "result": format!("{rows}\n[exit 0]")});
    home.save(1, "factory", "anthropic", &[make]);
    let (succeeded, said) = home.run(&["draw", "--sessions", "sessions", "--to", "drawn"]);
    assert!(succeeded, "{said}");
    let result = home.result("one.json");
    let results = result["cases"]["job-001"]["results"].as_u64().unwrap();
    assert!(results > 0 && results < 600, "{results} of {}", rows.len());
}
