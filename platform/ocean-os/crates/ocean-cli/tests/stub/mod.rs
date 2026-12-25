//! A daemon that gives the answers of the test.

// Each test file compiles this and uses a part of it.
#![allow(dead_code)]

use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::Command,
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

pub struct Stub {
    listener: TcpListener,
    /// Connections without a request so far.
    silent: Mutex<Vec<TcpStream>>,
    pub address: SocketAddr,
}

/// One request. Dropped without a reply, its connection ends as if the daemon
/// had died.
pub struct Request {
    stream: TcpStream,
    /// Such as `GET /health`.
    pub line: String,
    pub body: Value,
}

impl Stub {
    pub fn start() -> Self {
        Self::at("127.0.0.1:0".parse().unwrap())
    }

    pub fn at(address: SocketAddr) -> Self {
        let listener = TcpListener::bind(address).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        Self {
            listener,
            silent: Mutex::default(),
            address,
        }
    }

    /// The program with this daemon, and nothing of the operator's own.
    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-rs"));
        command
            .env_remove("OCEAN_CLI_PERMISSION")
            .env_remove("OCEAN_DAEMON_URL")
            .env("NO_PROXY", "*")
            .args(["--url", &format!("http://{}", self.address)]);
        command
    }

    /// The next request, on whichever connection it comes.
    pub fn next(&self) -> Request {
        let mut silent = self.silent.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let stream = loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(true).unwrap();
                    silent.push(stream);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => panic!("accept: {error}"),
            }
            let speaks = |stream: &TcpStream| stream.peek(&mut [0]).is_ok_and(|read| read > 0);
            if let Some(place) = silent.iter().position(speaks) {
                break silent.remove(place);
            }
            assert!(Instant::now() < deadline, "no further request came");
            thread::sleep(Duration::from_millis(5));
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut length = 0;
        loop {
            let mut header = String::new();
            assert_ne!(reader.read_line(&mut header).unwrap(), 0);
            let header = header.trim_end().to_ascii_lowercase();
            if header.is_empty() {
                break;
            }
            if let Some(value) = header.strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        Request {
            stream: reader.into_inner(),
            line: line.trim_end_matches(" HTTP/1.1\r\n").to_owned(),
            body: serde_json::from_slice(&body).unwrap_or_default(),
        }
    }

    /// The next request, which has to begin like this.
    pub fn expect(&self, line: &str) -> Request {
        let request = self.next();
        assert!(request.line.starts_with(line), "{}", request.line);
        request
    }

    /// Say what the daemon knows, and take a turn. The answer is up to the test.
    pub fn turn(&self) -> Request {
        self.expect("GET /health")
            .reply(json!({"ok": true, "session_messages": 4}));
        self.expect("POST /v1/agent/turns")
    }
}

impl Request {
    pub fn reply(mut self, body: Value) {
        let body = body.to_string();
        write!(
            self.stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }
}

/// The answer to an accepted turn.
pub fn accepted(turn: &Value) -> Value {
    json!({
        "ok": true,
        "turn_id": turn["message_id"],
        "session_id": turn["session_id"],
        "status": "running",
        "event_id_prefix": "",
        "message_id": turn["message_id"],
    })
}

/// What `GET /v1/messages/{id}` says about a turn, with these fields as well.
pub fn message(turn: &Value, rev: &str, fields: Value) -> Value {
    let mut message = json!({
        "ok": true,
        "id": turn["message_id"],
        "rev": rev,
        "state": "running",
        "reason": null,
        "session_id": turn["session_id"],
        "turn_id": turn["message_id"],
        "attempt": 1,
        "started_ms": 100,
        "finished_ms": null,
        "permissions": [],
        "result": null,
    });
    message
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    message
}

/// The fields of a turn that ended well with this text.
pub fn done(text: &str, truncated: bool) -> Value {
    json!({
        "state": "done",
        "finished_ms": 200,
        "result": {
            "text": text,
            "error": null,
            "truncated": truncated,
            "stop_reason": "completed",
            "model_rounds": 1,
            "usage": {"input": 7},
            "wall_ms": 12,
        },
    })
}

/// A session with this transcript and these steps.
pub fn session(turn: &Value, transcript: Value, tool_context: Value) -> Value {
    json!({"ok": true, "session": {
        "id": turn["session_id"],
        "created_ms": 0,
        "updated_ms": 0,
        "model": "m",
        "provider": "p",
        "turns": 1,
        "title": "",
        "state": "completed",
        "resumable": true,
        "transcript": transcript,
        "tool_context": tool_context,
    }})
}
