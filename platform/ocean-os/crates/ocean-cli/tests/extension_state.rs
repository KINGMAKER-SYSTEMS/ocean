use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

const BUSY: &str = r#"{"ok":false,"error":"extension_state_busy","retryable":true}"#;

/// Run `ocean-rs extension ARGS` against a local fixture that gives one reply
/// per request and then stops listening. Returns the request lines.
fn run(args: &[&str], replies: &[(u16, &str)]) -> (Vec<String>, Output) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let replies: Vec<(u16, String)> = replies
        .iter()
        .map(|(status, body)| (*status, (*body).to_owned()))
        .collect();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut requests = Vec::new();
        for (status, body) in replies {
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "CLI did not send request");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("accept: {err}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            let mut lines = BufReader::new(&stream).lines();
            requests.push(lines.next().unwrap().unwrap());
            while !lines.next().unwrap().unwrap().is_empty() {}
            write!(
                &stream,
                "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        requests
    });
    let output = Command::new(env!("CARGO_BIN_EXE_ocean-rs"))
        .env_remove("OCEAN_DAEMON_URL")
        .env("NO_PROXY", "*")
        .args(["--url", &url, "extension"])
        .args(args)
        .output()
        .unwrap();
    (server.join().unwrap(), output)
}

fn stdout_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!("{err}: {}", String::from_utf8_lossy(&output.stderr));
    })
}

#[test]
fn list_and_status_print_the_daemon_json_unchanged() {
    let list = json!({
        "ok": true,
        "state_revision": 7,
        "extensions": [{
            "extension": {"id": "example.a", "digest": "sha256:00", "project_id": null},
            "runtime": [{"service_id": "bridge", "state": "healthy", "pid": 42}]
        }]
    });
    let (requests, output) = run(&["list"], &[(200, &list.to_string())]);
    assert_eq!(requests, ["GET /v1/extensions HTTP/1.1"]);
    assert_eq!(stdout_json(&output), list);
    assert!(output.status.success());

    let project = "11111111-2222-4333-8444-555555555555";
    let (requests, output) = run(
        &["list", "--project-id", project],
        &[(200, &list.to_string())],
    );
    assert_eq!(
        requests,
        [format!("GET /v1/extensions?project_id={project} HTTP/1.1")]
    );
    assert!(output.status.success());

    let status = json!({"ok": true, "id": "example.a", "probe_run": false, "services": []});
    let (requests, output) = run(&["status", "example.a"], &[(200, &status.to_string())]);
    assert_eq!(requests, ["GET /v1/extensions/example.a/status HTTP/1.1"]);
    assert_eq!(stdout_json(&output), status);
    assert!(output.status.success());
}

#[test]
fn a_busy_list_is_retried_and_then_reported() {
    let ready = json!({"ok": true, "state_revision": 8, "extensions": []});
    let (requests, output) = run(
        &["list"],
        &[(503, BUSY), (503, BUSY), (200, &ready.to_string())],
    );
    assert_eq!(requests.len(), 3);
    assert_eq!(stdout_json(&output), ready);
    assert!(output.status.success());

    // The fixture stops after five replies, so a sixth request would fail to
    // connect and print no JSON.
    let (_, output) = run(&["list"], &[(503, BUSY); 5]);
    assert_eq!(stdout_json(&output)["error"], "extension_state_busy");
    assert!(!output.status.success());
}

#[test]
fn other_failures_are_not_retried() {
    let body = r#"{"ok":false,"error":"extension_state_unavailable"}"#;
    let (_, output) = run(&["list"], &[(500, body)]);
    assert_eq!(stdout_json(&output)["error"], "extension_state_unavailable");
    assert!(!output.status.success());
}
