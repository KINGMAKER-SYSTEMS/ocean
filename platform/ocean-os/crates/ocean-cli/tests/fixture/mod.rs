//! `ocean-rs extension` against a stand-in for the daemon.

// Each test file compiles this and uses a part of it.
#![allow(dead_code)]

use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Output},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

use serde_json::Value;

#[derive(Debug)]
pub struct Request {
    /// The first line, such as `GET /v1/extensions HTTP/1.1`.
    pub line: String,
    pub operator_key: Option<String>,
    /// `Null` for a request without a body.
    pub body: Value,
}

/// How the stand-in answers one request.
pub enum Reply {
    Http(u16, String),
    /// These bytes and no others, and then the end of the connection.
    Raw(&'static str),
}

pub fn json(status: u16, body: &Value) -> Reply {
    Reply::Http(status, body.to_string())
}

fn read_request(stream: &TcpStream) -> Request {
    let mut reader = BufReader::new(stream);
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0, "half a request");
        if line == "\r\n" {
            break;
        }
        lines.push(line.trim_end().to_owned());
    }
    let header = |name: &str| {
        lines.iter().skip(1).find_map(|line| {
            let (key, value) = line.split_once(": ")?;
            key.eq_ignore_ascii_case(name).then(|| value.to_owned())
        })
    };
    let length = header("content-length").map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Request {
        operator_key: header("x-ocean-operator"),
        body: serde_json::from_slice(&body).unwrap_or_default(),
        line: lines.remove(0),
    }
}

/// Runs `ocean-rs extension ARGS` and answers its requests with `replies`, in that
/// order. A request beyond them gets no answer, but it is returned like the others.
/// `configure` may change the command.
pub fn run(
    args: &[&str],
    replies: Vec<Reply>,
    configure: impl FnOnce(&mut Command),
) -> (Vec<Request>, Output) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-rs"));
    command
        .env_remove("OCEAN_DAEMON_URL")
        .env("NO_PROXY", "*")
        .arg("--url")
        .arg(format!("http://{}/", listener.local_addr().unwrap()))
        .arg("extension")
        .args(args);
    configure(&mut command);

    let ended = AtomicBool::new(false);
    thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut replies = replies.into_iter();
            let mut requests = Vec::new();
            loop {
                // Read before the look for a connection, so that none is missed.
                let last_look = ended.load(Ordering::SeqCst);
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        if last_look {
                            break;
                        }
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("accept: {error}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                requests.push(read_request(&stream));
                let answer = match replies.next() {
                    Some(Reply::Http(status, body)) => format!(
                        "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    Some(Reply::Raw(bytes)) => bytes.to_owned(),
                    None => String::new(),
                };
                stream.write_all(answer.as_bytes()).unwrap();
            }
            requests
        });
        let output = command.output().unwrap();
        ended.store(true, Ordering::SeqCst);
        (server.join().unwrap(), output)
    })
}

pub fn stdout_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error}: {output:?}"))
}
