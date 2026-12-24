use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::Command,
    thread,
    time::{Duration, Instant},
};

/// Exercise the real CLI without a daemon, credentials, or provider calls.
fn check_url(suffix: &str, via_env: bool, args: &[&str], expected: &[&str], body: &str) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}{suffix}", listener.local_addr().unwrap());
    let replies = expected.len();
    let body = body.to_owned();
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        for _ in 0..replies {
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
            // On macOS the connection takes this setting over from the listener.
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut content_length = 0;
            loop {
                let mut header = String::new();
                assert_ne!(
                    reader.read_line(&mut header).unwrap(),
                    0,
                    "incomplete headers"
                );
                if header == "\r\n" {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse::<usize>().unwrap();
                    }
                }
            }
            reader.read_exact(&mut vec![0; content_length]).unwrap();
            let (content_type, response) = if request.contains("/v1/events ") {
                ("text/event-stream", "")
            } else {
                ("application/json", body.as_str())
            };
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len()
            )
            .unwrap();
            requests.push(request.trim_end().to_owned());
        }
        requests
    });

    let mut cli = Command::new(env!("CARGO_BIN_EXE_ocean-rs"));
    // Do not inherit an operator's daemon URL or proxy for these local fixtures.
    cli.env_remove("OCEAN_DAEMON_URL").env("NO_PROXY", "*");
    if via_env {
        cli.env("OCEAN_DAEMON_URL", url);
    } else {
        cli.args(["--url", &url]);
    }
    let output = cli.args(args).output().unwrap();
    assert_eq!(server.join().unwrap(), expected);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn daemon_url_normalized_for_flags_and_environment() {
    for suffix in ["", "/", "///"] {
        for via_env in [false, true] {
            check_url(
                suffix,
                via_env,
                &["health"],
                &["GET /health HTTP/1.1"],
                r#"{"ok":true,"service":"ocean","version":"test","backend":"test"}"#,
            );
            check_url(
                suffix,
                via_env,
                &["prompt", "hello"],
                &["GET /v1/events HTTP/1.1", "POST /v1/prompt HTTP/1.1"],
                r#"{"ok":true,"wall_ms":0,"stdout":"hello","stderr":""}"#,
            );
            check_url(
                suffix,
                via_env,
                &["session", "00000000-0000-0000-0000-000000000001"],
                &["GET /v1/sessions/00000000-0000-0000-0000-000000000001 HTTP/1.1"],
                r#"{"ok":true}"#,
            );
        }
    }
}
