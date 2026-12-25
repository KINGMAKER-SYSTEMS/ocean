//! What `ocean-rs extension` sends for a change, and what it makes of the answer.
#![cfg(unix)]

mod fixture;

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Command, Output},
};

use fixture::{json, stdout_json, Reply, Request};
use serde_json::{json, Value};

const PROJECT: &str = "11111111-2222-4333-8444-555555555555";
const OPERATION: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
/// The contract fixes this text.
const TRUST_NOTICE: &str = "Applying confirmed trust may start newly granted services, restart changed services, or stop revoked services within already enabled package scopes. Trust does not create or widen enablement; disabled packages remain inert until separately enabled.";

/// The one extension that is installed, at revision 7.
fn listed() -> Reply {
    json(
        200,
        &json!({"ok": true, "state_revision": 7, "extensions": [
            {"extension": {"id": "example.a", "installed": true}, "runtime": []}
        ]}),
    )
}

fn saved(reconciliation: &str, reap: &str) -> Value {
    json!({"ok": true, "mutation": {
        "operation_id": OPERATION, "committed": true, "state_revision": 8,
        "id": "example.a", "digest": "sha256:0a", "effective": false,
        "reconciliation": reconciliation, "reap": reap,
    }})
}

fn failed(code: &str, committed: Value, state_revision: Value) -> Value {
    json!({
        "ok": false,
        "mutation": {
            "operation_id": OPERATION, "committed": committed, "state_revision": state_revision,
        },
        "error": {"code": code, "message": "a fixed text"},
    })
}

/// A config folder that holds an operator key.
fn config() -> tempfile::TempDir {
    let config = tempfile::tempdir().unwrap();
    let key = config.path().join("operator.key");
    fs::write(&key, "the-key\n").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    config
}

/// Runs a change with that key in the folder `cwd`.
fn change_in(cwd: &Path, args: &[&str], replies: Vec<Reply>) -> (Vec<Request>, Output) {
    let config = config();
    fixture::run(args, replies, |command: &mut Command| {
        // The key must not go through a proxy, whatever the environment says.
        command
            .env("OCEAN_CONFIG_DIR", config.path())
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env("http_proxy", "http://127.0.0.1:1")
            .current_dir(cwd);
    })
}

fn change(args: &[&str], replies: Vec<Reply>) -> (Vec<Request>, Output) {
    change_in(Path::new("/"), args, replies)
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

#[test]
fn each_command_sends_its_change_at_the_listed_revision() {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let package = json!({"kind": "local-path", "path": folder.join("package")});
    let global = json!({"kind": "global"});
    let project = json!({"kind": "project", "project_id": PROJECT});
    let trust = [
        "trust",
        "example.a",
        "--digest",
        "sha256:0a",
        "--grant-env",
        "LANG",
        "--grant-secret",
        "env:SOURCE",
        "--ack-native-process",
        "bridge",
        "--bind-secret",
        "bridge:TOKEN=env:SOURCE",
        "--confirm-grant-diff",
        "sha256:0b",
    ];
    let grant = json!({
        "digest": "sha256:0a",
        "capabilities": {
            "network": [], "filesystem": [], "env": ["LANG"], "secrets": ["env:SOURCE"]
        },
        "service_grants": [{
            "service_id": "bridge",
            "native_process_ack": true,
            "secret_bindings": [{"target_env": "TOKEN", "reference": "env:SOURCE"}],
        }],
        "confirm_grant_diff": "sha256:0b",
    });
    let cases: [(&[&str], &str, Value); 9] = [
        (
            &["install", "--path", "sub/../package"],
            "POST /v1/extensions/install",
            json!({"source": package}),
        ),
        (&trust, "POST /v1/extensions/example.a/trust", grant),
        (
            &["enable", "example.a"],
            "POST /v1/extensions/example.a/enable",
            json!({"scope": global}),
        ),
        (
            &["enable", "example.a", "--project-id", PROJECT],
            "POST /v1/extensions/example.a/enable",
            json!({"scope": project}),
        ),
        (
            &["disable", "example.a"],
            "POST /v1/extensions/example.a/disable",
            json!({"scope": global}),
        ),
        (
            &["disable", "example.a", "--project-id", PROJECT],
            "POST /v1/extensions/example.a/disable",
            json!({"scope": project}),
        ),
        (
            &["update", "example.a", "--path", "package"],
            "POST /v1/extensions/example.a/update",
            json!({"source": package}),
        ),
        (
            &["remove", "example.a"],
            "DELETE /v1/extensions/example.a",
            json!({"purge_state": false}),
        ),
        (
            &["remove", "a/b", "--purge-state"],
            "DELETE /v1/extensions/a%2Fb",
            json!({"purge_state": true}),
        ),
    ];
    for (args, line, mut body) in cases {
        let answer = saved("complete", "not_required");
        let replies = vec![listed(), json(200, &answer)];
        let (requests, output) = change_in(&folder, args, replies);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(stdout_json(&output), answer);
        let [list, sent] = &requests[..] else {
            panic!("{args:?}: {requests:?}");
        };
        assert_eq!(list.line, "GET /v1/extensions HTTP/1.1");
        assert_eq!(list.operator_key, None);
        assert_eq!(sent.line, format!("{line} HTTP/1.1"));
        assert_eq!(sent.operator_key.as_deref(), Some("the-key"));
        body["expected_state_revision"] = json!(7);
        assert_eq!(sent.body, body, "{args:?}");
    }
}

#[test]
fn a5_mutations_are_sent_exactly_once_whatever_the_answer() {
    let redirect = "HTTP/1.1 307 Fixture\r\nLocation: /v1/extensions/example.a/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let half =
        "HTTP/1.1 200 Fixture\r\nContent-Length: 500\r\nConnection: close\r\n\r\n{\"ok\":true";
    let mut busy = failed("extension_state_busy", json!(false), json!(7));
    busy["error"]["retryable"] = json!(true);
    let repair = "registry_recovery_required";
    for (reply, code) in [
        (json(200, &saved("complete", "complete")), 0),
        (json(503, &busy), 1),
        (
            json(
                409,
                &failed("state_revision_conflict", json!(false), json!(9)),
            ),
            1,
        ),
        (json(202, &saved("pending", "pending")), 3),
        (json(500, &failed(repair, json!(true), json!(8))), 4),
        (json(503, &failed(repair, Value::Null, Value::Null)), 5),
        (
            json(400, &failed("invalid_source", json!(false), Value::Null)),
            5,
        ),
        // The status and the body contradict each other.
        (json(500, &saved("complete", "complete")), 5),
        (Reply::Http(502, "<html>".to_owned()), 5),
        (Reply::Raw(redirect), 5),
        (Reply::Raw(half), 5),
        // The connection ends without an answer.
        (Reply::Raw(""), 5),
    ] {
        let (requests, output) = change(&["disable", "example.a"], vec![listed(), reply]);
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let lines: Vec<_> = requests.iter().map(|request| &*request.line).collect();
        let expected = [
            "GET /v1/extensions HTTP/1.1",
            "POST /v1/extensions/example.a/disable HTTP/1.1",
        ];
        assert_eq!(lines, expected, "{output:?}");
    }
}

#[test]
fn a_lost_answer_leaves_every_fact_unknown() {
    let replies = vec![listed(), Reply::Raw("")];
    let (_, output) = change(&["remove", "example.a"], replies);
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = stderr(&output);
    let facts = "committed=unknown operation_id=unknown state_revision=unknown reconciliation=unknown reap=unknown";
    assert!(stderr.contains(facts), "{stderr}");
    assert!(stderr.contains("`ocean extension list`"), "{stderr}");
}

#[test]
fn a_closed_pipe_does_not_change_the_exit_code() {
    let config = config();
    let replies = vec![listed(), json(202, &saved("pending", "pending"))];
    let (_, output) = fixture::run(&["disable", "example.a"], replies, |command| {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        command
            .env("OCEAN_CONFIG_DIR", config.path())
            .stdout(writer);
    });
    assert_eq!(output.status.code(), Some(3), "{output:?}");
}

#[test]
fn each_outcome_says_what_is_known_and_what_to_do() {
    let repair = "registry_recovery_required";
    for (reply, texts) in [
        (
            json(202, &saved("pending", "not_required")),
            [
                "reconciliation=pending reap=not_required",
                "Do not send it again",
            ],
        ),
        (
            json(500, &failed(repair, json!(true), json!(8))),
            ["committed=true", "restart the daemon"],
        ),
        (
            json(
                503,
                &failed("registry_outcome_unknown", Value::Null, json!(8)),
            ),
            ["committed=unknown", "state_revision=8"],
        ),
        (
            json(
                503,
                &failed("registry_outcome_unknown", json!(true), Value::Null),
            ),
            ["committed=true", "state_revision=unknown"],
        ),
        (
            json(409, &failed("extension_active", json!(false), json!(7))),
            ["committed=false", "a fixed text (extension_active)"],
        ),
    ] {
        let (_, output) = change(&["disable", "example.a"], vec![listed(), reply]);
        let stderr = stderr(&output);
        for text in texts.into_iter().chain([OPERATION]) {
            assert!(stderr.contains(text), "{text} is not in {stderr}");
        }
        // The summary never mixes with the daemon's JSON.
        stdout_json(&output);
    }
}

#[test]
fn a_busy_list_is_retried_and_then_the_change_is_sent_once() {
    let busy = json!({"ok": false, "error": "extension_state_busy", "retryable": true});
    let replies = vec![
        json(503, &busy),
        json(503, &busy),
        listed(),
        json(200, &saved("complete", "not_required")),
    ];
    let (requests, output) = change(&["enable", "example.a"], replies);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let lines: Vec<_> = requests.iter().map(|request| &*request.line).collect();
    let list = "GET /v1/extensions HTTP/1.1";
    let enable = "POST /v1/extensions/example.a/enable HTTP/1.1";
    assert_eq!(lines, [list, list, list, enable]);
}

#[test]
fn without_a_revision_nothing_is_sent() {
    let unavailable = json!({"ok": false, "error": "extension_state_unavailable"});
    let without_revision = json!({"ok": true, "extensions": []});
    for reply in [json(500, &unavailable), json(200, &without_revision)] {
        let (requests, output) = change(&["enable", "example.a"], vec![reply]);
        assert_eq!(requests.len(), 1);
        assert_eq!(output.status.code(), Some(1));
        assert!(stderr(&output).contains("nothing was sent"), "{output:?}");
    }
}

#[test]
fn trust_warns_on_stderr_and_keeps_stdout_json() {
    let preview = json!({
        "ok": true, "applied": false, "committed": false, "state_revision": 7,
        "id": "example.a", "digest": "sha256:0a", "preview": {"confirmation": "sha256:0b"},
    });
    let trust = ["trust", "example.a", "--digest", "sha256:0a"];
    let (requests, output) = change(&trust, vec![listed(), json(200, &preview)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests[1].body["confirm_grant_diff"], Value::Null);
    assert_eq!(stdout_json(&output), preview);
    let shown = stderr(&output);
    assert!(shown.starts_with(TRUST_NOTICE), "{shown}");
    assert!(shown.contains("--confirm-grant-diff sha256:0b"), "{shown}");

    // It comes before the grant is sent, so also when the answer is lost.
    let confirmed = [&trust[..], &["--confirm-grant-diff", "sha256:0b"]].concat();
    let (_, output) = change(&confirmed, vec![listed(), Reply::Raw("")]);
    assert_eq!(output.status.code(), Some(5));
    assert!(stderr(&output).starts_with(TRUST_NOTICE), "{output:?}");
}

#[test]
fn an_update_says_which_version_is_installed_and_what_comes_next() {
    let previous = "The previous version is still installed";
    let update = |id: &str, reply| {
        let (_, output) = change(&["update", id, "--path", "/package"], vec![listed(), reply]);
        stderr(&output).to_owned()
    };
    for (status, revision) in [(400, Value::Null), (409, json!(7))] {
        let refused = failed("package_invalid", json!(false), revision);
        let said = update("example.a", json(status, &refused));
        assert!(said.contains(previous), "{said}");
        assert!(
            said.contains("`ocean extension enable example.a`"),
            "{said}"
        );
        // Nobody can say that of a package that is not installed.
        let said = update("example.b", json(status, &refused));
        assert!(!said.contains(previous), "{said}");
    }
    for unproven in [
        Reply::Raw(""),
        json(
            503,
            &failed("registry_outcome_unknown", Value::Null, json!(7)),
        ),
        // Somebody else changed the registry since the list, at revision 7.
        json(
            409,
            &failed("state_revision_conflict", json!(false), json!(8)),
        ),
        json(200, &saved("complete", "not_required")),
    ] {
        let said = update("example.a", unproven);
        assert!(!said.contains(previous), "{said}");
    }

    let done = json(200, &saved("complete", "not_required"));
    let said = update("example.a", done);
    let next = "`ocean extension trust example.a --digest sha256:0a`";
    assert!(said.contains(next), "{said}");
}

#[test]
fn the_operator_key_stays_on_this_machine() {
    let config = config();
    let output = Command::new(env!("CARGO_BIN_EXE_ocean-rs"))
        .env("OCEAN_CONFIG_DIR", config.path())
        .args([
            "--url",
            "http://192.0.2.1:4780",
            "extension",
            "enable",
            "example.a",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("loopback"), "{output:?}");
}

#[test]
fn nothing_is_sent_without_the_key_or_with_a_bad_argument() {
    let empty = tempfile::tempdir().unwrap();
    let (requests, output) = fixture::run(&["enable", "example.a"], vec![], |command| {
        command.env("OCEAN_CONFIG_DIR", empty.path());
    });
    assert!(requests.is_empty(), "{requests:?}");
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("operator.key"), "{output:?}");

    let trust = [
        "trust",
        "example.a",
        "--digest",
        "sha256:0a",
        "--bind-secret",
    ];
    let (requests, output) = change(&[&trust[..], &["bridge"]].concat(), vec![]);
    assert!(requests.is_empty(), "{requests:?}");
    assert_eq!(output.status.code(), Some(1));
}
