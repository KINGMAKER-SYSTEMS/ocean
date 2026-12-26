//! What a native CLI is sent in a long chat of a project with long rules, and what the
//! person hears of it. The real `ocean-daemon` starts a shell script as `grok`.
#![cfg(unix)]

mod fixture_daemon;

use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};

use fixture_daemon::{fixture_root, start, Daemon};
use futures::StreamExt;
use serde_json::{json, Value};

/// Keeps what it is sent, which is in the file that its last argument names.
const GROK: &str = r#"#!/bin/sh
case "$1" in
    models) echo grok-4.7; exit ;;
    --version) echo 'grok 9.1'; exit ;;
    --help) exit 1 ;;
esac
for file in "$@"; do :; done
sent="$(dirname "$0")/../sent"
cp "$file" "$sent/$(ls "$sent" | wc -l | tr -d ' ')"
echo '{"type":"text","data":"ANSWER"}'
echo '{"type":"end","stopReason":"end_turn"}'
"#;
const TURNS: usize = 40;

/// Runs one turn of the chat to its end and returns the chat.
async fn say(daemon: &Daemon, chat: &Value, cwd: &Path, prompt: &str) -> Value {
    let mut turn = json!({
        "prompt": prompt, "cwd": cwd, "client_type": "surface-web",
        "model_id": "grok/grok-4.7", "exact_model": true,
    });
    if chat.is_string() {
        turn["session_id"] = chat.clone();
    }
    let request = daemon
        .client
        .post(format!("{}/v1/agent/turns", daemon.base));
    let ack: Value = request
        .json(&turn)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ack["ok"], true, "{ack}");
    let path = format!(
        "/v1/sessions/{}?limit=100",
        ack["session_id"].as_str().unwrap()
    );
    let ends = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let session = daemon.get(&path).await.unwrap()["session"].clone();
            if session["last_turn_status"] != "running" {
                break session;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let session = ends.await.expect("the turn never ended");
    assert_eq!(session["last_turn_status"], "completed", "{session}");
    session
}

#[tokio::test]
async fn a_long_chat_with_long_rules_keeps_its_newest_half_and_says_what_is_missing() {
    let folder = tempfile::tempdir().unwrap();
    let root = fixture_root(&folder);
    let (project, bin) = (root.join("project"), root.join("bin"));
    let cwd = project.join("crate");
    for path in [&bin, &project.join(".git"), &cwd, &root.join("sent")] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(
        project.join("AGENTS.md"),
        "Rule of the project.\n".repeat(2_000),
    )
    .unwrap();
    fs::write(cwd.join("AGENTS.md"), "Rule of the crate.\n".repeat(1_000)).unwrap();
    let grok = GROK.replace("ANSWER", &"answer ".repeat(200));
    fs::write(bin.join("grok"), grok).unwrap();
    fs::set_permissions(bin.join("grok"), fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let daemon = start(&root, |command| {
        command.env("PATH", &path).env("OCEAN_YOLO", "1");
    })
    .await;

    let mut chat = Value::Null;
    for turn in 1..TURNS {
        let prompt = format!("Question {turn}. {}", "word ".repeat(300));
        chat = say(&daemon, &chat, &cwd, &prompt).await["id"].clone();
    }
    let id = chat.as_str().unwrap();
    let url = format!("{}/v1/agent/events?session_id={id}", daemon.base);
    let stream = daemon.client.get(url).send().await.unwrap();
    let mut stream = stream.error_for_status().unwrap().bytes_stream();
    let session = say(&daemon, &chat, &cwd, "The last question.").await;

    let sent = fs::read_to_string(root.join(format!("sent/{}", TURNS - 1))).unwrap();
    let document: Value = serde_json::from_str(&sent).unwrap();
    let conversation = document["conversation"].as_array().unwrap();
    let system = document["system"].as_str().unwrap();
    println!(
        "sent {} bytes: {} of instructions, {} of {} messages",
        sent.len(),
        document["system"].to_string().len(),
        conversation.len(),
        2 * TURNS - 1
    );
    assert!(sent.len() <= 98_000);
    assert!(document["system"].to_string().len() <= 49_000);
    assert!(system.contains("Rule of the crate.") && !system.contains("Rule of the project."));
    let project_rules = project.join("AGENTS.md");
    let named = format!("Read this first: {}", project_rules.display());
    assert!(system.contains(&named), "{system}");
    for tool in ["search_tools", "component", "recall", "retain"] {
        assert!(!system.contains(tool), "{tool}");
    }

    // The note in the document stands for the messages that are gone.
    let gone = 2 * TURNS - 1 - (conversation.len() - 1);
    let line =
        format!("{gone} older messages left out: this chat is longer than grok reads at once");
    let shown = session["transcript"].as_array().unwrap();
    let newest: Vec<_> = shown[shown.len() - 3..]
        .iter()
        .map(|entry| (entry["role"].as_str().unwrap(), &entry["text"]))
        .collect();
    assert_eq!(newest[0], ("user", &json!("The last question.")));
    assert_eq!(newest[1], ("notice", &json!(line)));
    assert_eq!(newest[2].0, "assistant");
    let about_rules = "grok has to read AGENTS.md itself";
    let about_rules = shown
        .iter()
        .filter(|entry| entry["text"].as_str().unwrap().starts_with(about_rules));
    assert_eq!(about_rules.count(), 1);

    let mut events = String::new();
    let read = async {
        while !events.contains(&line) {
            let piece = stream.next().await.expect("the stream goes on").unwrap();
            events += &String::from_utf8_lossy(&piece);
        }
    };
    let read = tokio::time::timeout(Duration::from_secs(25), read).await;
    assert!(read.is_ok(), "{events}");
    let told = events.lines().filter_map(|line| {
        let event: Value = serde_json::from_str(line.strip_prefix("data:")?).ok()?;
        (event["type"] == "notice").then(|| event["message"].clone())
    });
    assert_eq!(told.collect::<Vec<_>>(), [json!(line)]);
}
