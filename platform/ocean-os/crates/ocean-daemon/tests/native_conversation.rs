//! With `[native_cli] resume = true`, a person's chat on a native CLI goes on with one
//! conversation of that program. The real `ocean-daemon` starts a shell script as `grok`.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use fixture_daemon::{fixture_root, start, Daemon};
use serde_json::{json, Value};

const HELP: &str = include_str!("../../ocean-providers/tests/fixtures/grok_1.0.116_help.txt");

/// Keeps what it is sent and the conversation that it is asked for. While there is a file
/// `hang`, it gives half an answer.
const GROK: &str = r#"#!/bin/sh
home="$(dirname "$0")"
case "$1" in
    models) echo grok-4.7; exit ;;
    --version) echo 'grok 9.1'; exit ;;
    --help) cat "$home/help"; exit ;;
esac
n=$(ls "$home/../sent" | grep -c text)
asked=
while [ $# -gt 0 ]; do
    case "$1" in
        --prompt-file) cp "$2" "$home/../sent/text.$n" ;;
        --resume) asked=$2 ;;
    esac
    shift
done
echo "$asked" >"$home/../sent/asked.$n"
echo '{"type":"tool_call","toolCallId":"1","toolName":"run_terminal_command","rawInput":{"command":"make"}}'
echo '{"type":"tool_call_update","toolCallId":"1","status":"completed"}'
echo '{"type":"text","data":"Done."}'
if [ -f "$home/hang" ]; then sleep 300; fi
printf '{"type":"end","stopReason":"end_turn","sessionId":"%s"}\n' "${asked:-talk-$n}"
"#;

struct Fixture {
    daemon: Daemon,
    root: PathBuf,
    _folder: tempfile::TempDir,
}

impl Fixture {
    async fn new(settings: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = fixture_root(&folder);
        for path in ["project", "bin", "sent"] {
            fs::create_dir(root.join(path)).unwrap();
        }
        fs::write(root.join("config/ocean.toml"), settings).unwrap();
        fs::write(root.join("bin/help"), HELP).unwrap();
        fs::write(root.join("bin/grok"), GROK).unwrap();
        fs::set_permissions(root.join("bin/grok"), fs::Permissions::from_mode(0o700)).unwrap();
        let fixture = Self {
            daemon: serve(&root).await,
            root,
            _folder: folder,
        };
        fixture.reads_the_help().await;
        fixture
    }

    async fn restart(&mut self) {
        self.daemon.stop().await;
        self.daemon = serve(&self.root).await;
        self.reads_the_help().await;
    }

    /// Until the help is read, no run is asked to go on.
    async fn reads_the_help(&self) {
        let reads = async {
            while !self.knows_the_help().await {
                // A busy computer can need too long for the first answer. Ocean asks again
                // at once only if the file is a new one.
                let program = fs::File::open(self.root.join("bin/grok")).unwrap();
                program.set_modified(SystemTime::now()).unwrap();
            }
        };
        let reads = tokio::time::timeout(Duration::from_secs(120), reads).await;
        reads.expect("the help is read");
    }

    async fn knows_the_help(&self) -> bool {
        for _ in 0..70 {
            if !self.get("/v1/models").await["native_cli_abilities"]["grok"].is_null() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    async fn get(&self, path: &str) -> Value {
        self.daemon.get(path).await.unwrap()
    }

    async fn post(&self, path: &str, body: &Value) -> Value {
        let request = self
            .daemon
            .client
            .post(format!("{}{path}", self.daemon.base));
        let answer = request.json(body).send().await.unwrap();
        answer.json().await.unwrap()
    }

    /// Starts a turn, in `chat` if that is one, and returns what the daemon says to it.
    async fn begin(&self, client: &str, chat: &Value, prompt: &str) -> Value {
        let mut turn = json!({
            "prompt": prompt, "cwd": self.root.join("project"), "client_type": client,
            "model_id": "grok/grok-4.7", "exact_model": true,
        });
        if chat.is_string() {
            turn["session_id"] = chat.clone();
        }
        let ack = self.post("/v1/agent/turns", &turn).await;
        assert_eq!(ack["ok"], true, "{ack}");
        ack
    }

    /// Waits for the end of the turn in `chat` and returns its status.
    async fn ends(&self, chat: &Value) -> Value {
        let path = format!("/v1/sessions/{}", chat.as_str().unwrap());
        let ends = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let status = self.get(&path).await["session"]["last_turn_status"].clone();
                if status != "running" {
                    break status;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        ends.await.expect("the turn never ended")
    }

    /// Runs one turn to its end and returns the chat.
    async fn say(&self, client: &str, chat: &Value, prompt: &str) -> Value {
        let ack = self.begin(client, chat, prompt).await;
        let chat = ack["session_id"].clone();
        assert_eq!(self.ends(&chat).await, "completed");
        chat
    }

    /// Each start of the program: the conversation that it was asked for, and how many
    /// messages it got.
    fn starts(&self) -> Vec<(String, usize)> {
        let sent = self.root.join("sent");
        (0..)
            .map_while(|n| {
                let asked = read(&sent, &format!("asked.{n}"))?;
                let document: Value =
                    serde_json::from_str(&read(&sent, &format!("text.{n}"))?).unwrap();
                let messages = document["conversation"].as_array().unwrap().len();
                Some((asked.trim().to_owned(), messages))
            })
            .collect()
    }
}

async fn serve(root: &Path) -> Daemon {
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    start(root, |command| {
        command.env("PATH", &path).env("OCEAN_YOLO", "1");
    })
    .await
}

fn read(folder: &Path, name: &str) -> Option<String> {
    fs::read_to_string(folder.join(name)).ok()
}

fn start_of(asked: &str, messages: usize) -> (String, usize) {
    (asked.to_owned(), messages)
}

#[tokio::test]
async fn a_persons_chat_goes_on_in_one_conversation_and_a_stopped_turn_ends_it() {
    let fixture = Fixture::new("[native_cli]\nresume = true\n").await;
    let chat = fixture.say("tui", &Value::Null, "One").await;
    for prompt in ["Two", "Three"] {
        fixture.say("tui", &chat, prompt).await;
    }
    let mut starts = vec![
        start_of("", 1),
        start_of("talk-0", 1),
        start_of("talk-0", 1),
    ];
    assert_eq!(fixture.starts(), starts);

    let hang = fixture.root.join("bin/hang");
    fs::write(&hang, "").unwrap();
    let turn = fixture.begin("tui", &chat, "Four").await;
    let begins = async {
        while fixture.starts().len() < 4 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let begins = tokio::time::timeout(Duration::from_secs(30), begins).await;
    begins.expect("the program starts");
    let request = turn["turn_id"].as_str().unwrap();
    let cancel = format!("/v1/requests/{request}/cancel");
    fixture.post(&cancel, &json!({})).await;
    assert_eq!(fixture.ends(&chat).await, "failed");
    fs::remove_file(hang).unwrap();

    // How much of the half answer was saved depends on when the turn was stopped.
    fixture.say("tui", &chat, "Five").await;
    fixture.say("tui", &chat, "Six").await;
    starts.push(start_of("talk-0", 1));
    let (before, after) = (&fixture.starts()[..4], &fixture.starts()[4..]);
    assert_eq!(before, starts);
    assert!(after[0].0.is_empty() && after[0].1 >= 8, "{after:?}");
    assert_eq!(after[1..], [start_of("talk-4", 1)]);
}

/// `ocean restore` needs a stopped daemon. The program may know more than the chat that
/// was put back.
#[tokio::test]
async fn a_new_daemon_begins_a_new_conversation() {
    let mut fixture = Fixture::new("[native_cli]\nresume = true\n").await;
    let chat = fixture.say("tui", &Value::Null, "One").await;
    fixture.restart().await;
    for prompt in ["Two", "Three"] {
        fixture.say("tui", &chat, prompt).await;
    }
    let starts = [start_of("", 1), start_of("", 3), start_of("talk-1", 1)];
    assert_eq!(fixture.starts(), starts);
}

#[tokio::test]
async fn a_job_and_a_chat_without_the_setting_always_start_afresh() {
    for (settings, client) in [("[native_cli]\nresume = true\n", "factory"), ("", "tui")] {
        let fixture = Fixture::new(settings).await;
        let chat = fixture.say(client, &Value::Null, "One").await;
        fixture.say(client, &chat, "Two").await;
        assert_eq!(fixture.starts(), [start_of("", 1), start_of("", 3)]);
    }
}
