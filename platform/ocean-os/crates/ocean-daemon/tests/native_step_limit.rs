//! `max_turns` holds on a route whose program runs its own rounds, and a person's chat
//! there has no limit. The real `ocean-daemon` starts a shell script as `grok`.
#![cfg(unix)]

mod fixture_daemon;

use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

use fixture_daemon::{fixture_root, start};
use serde_json::{json, Value};

/// Answers after 90 tools.
const GROK: &str = r#"#!/bin/sh
case "$1" in
    models) echo grok-4.7; exit ;;
    --version) echo 'grok 9.1'; exit ;;
    --help) exit 1 ;;
esac
i=0
while [ $i -lt 90 ]; do
    i=$((i+1))
    printf '{"type":"tool_call","toolCallId":"%s","toolName":"read_file","rawInput":{"path":"f"}}\n' $i
    printf '{"type":"tool_call_update","toolCallId":"%s","status":"completed"}\n' $i
done
echo '{"type":"text","data":"All done."}'
echo '{"type":"end","stopReason":"end_turn"}'
"#;

#[tokio::test]
async fn a_factory_turn_on_a_native_cli_stops_at_its_limit_and_a_chat_does_not() {
    let folder = tempfile::tempdir().unwrap();
    let root = fixture_root(&folder);
    let (project, bin) = (root.join("project"), root.join("bin"));
    fs::create_dir(&project).unwrap();
    fs::create_dir(&bin).unwrap();
    fs::write(bin.join("grok"), GROK).unwrap();
    fs::set_permissions(bin.join("grok"), fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let daemon = start(&root, |command| {
        command.env("PATH", &path).env("OCEAN_YOLO", "1");
    })
    .await;

    for (client, status, rounds, steps, last_words) in [
        (
            "factory",
            "max_turns",
            80,
            80,
            "I reached the step limit for this turn.",
        ),
        ("tui", "completed", 1, 90, "All done."),
    ] {
        let turn = json!({
            "prompt": "work", "cwd": project, "client_type": client, "max_turns": 80,
            "model_id": "grok/grok-4.7", "exact_model": true,
        });
        let request = daemon
            .client
            .post(format!("{}/v1/agent/turns", daemon.base));
        let ack = request.json(&turn).send().await.unwrap();
        let ack: Value = ack.json().await.unwrap();
        assert_eq!(ack["ok"], true, "{ack}");
        let path = format!("/v1/sessions/{}", ack["session_id"].as_str().unwrap());
        let session = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let session = daemon.get(&path).await.unwrap()["session"].clone();
                if session["last_turn_status"] != "running" {
                    break session;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let session = session.await.expect("the turn never ended");
        assert_eq!(session["last_turn_status"], status, "{client}: {session}");
        assert_eq!(session["last_turn_model_rounds"], rounds, "{client}");
        let answer = session["transcript"].as_array().unwrap().last().unwrap();
        let text = answer["text"].as_str().unwrap();
        assert!(text.ends_with(last_words), "{client}: {text}");
        let shown = session["tool_context"].as_array().unwrap();
        let calls = shown.iter().filter(|it| it["kind"] == "call");
        assert_eq!(calls.count(), steps, "{client}");
    }
}
