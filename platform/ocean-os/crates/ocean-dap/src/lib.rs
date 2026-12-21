//! Bounded stdio Debug Adapter Protocol client. The caller owns the transport
//! and authorization. A canceled or failed exchange ends the connection.

use std::{collections::BTreeMap, time::Duration};

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    time::{timeout_at, Instant},
};

const MAX_HEADER: usize = 1024;
const MAX_BODY: usize = 256 * 1024;
const MAX_PENDING: usize = 2;
pub const OUTPUT_LIMIT: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Ended,
    Canceled,
    Transport,
    Malformed,
    Oversize,
    Timeout,
    Rejected,
    PendingLimit,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Message {
    Response {
        #[serde(rename = "seq")]
        _seq: i32,
        request_seq: i32,
        command: String,
        success: bool,
        #[serde(default)]
        body: Value,
    },
    Event {
        #[serde(rename = "seq")]
        _seq: i32,
        event: String,
        #[serde(default)]
        body: Value,
    },
    Request {
        seq: i32,
        command: String,
    },
}

async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> Result<Message, Error> {
    let mut header = Vec::new();
    loop {
        let byte = reader.read_u8().await.map_err(|err| match err.kind() {
            std::io::ErrorKind::UnexpectedEof if header.is_empty() => Error::Ended,
            std::io::ErrorKind::UnexpectedEof => Error::Malformed,
            _ => Error::Transport,
        })?;
        header.push(byte);
        if header.ends_with(b"\r\n\r\n") {
            break;
        }
        if header.len() == MAX_HEADER {
            return Err(Error::Oversize);
        }
    }
    let header = std::str::from_utf8(&header[..header.len() - 4]).map_err(|_| Error::Malformed)?;
    let length = header
        .strip_prefix("Content-Length: ")
        .filter(|length| !length.is_empty() && length.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(Error::Malformed)?
        .parse::<usize>()
        .map_err(|_| Error::Oversize)?;
    if length > MAX_BODY {
        return Err(Error::Oversize);
    }
    let mut body = vec![0; length];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::UnexpectedEof => Error::Malformed,
            _ => Error::Transport,
        })?;
    serde_json::from_slice(&body).map_err(|_| Error::Malformed)
}

#[derive(Default)]
pub struct Output {
    bytes: Vec<u8>,
    pub truncated: bool,
}

impl Output {
    pub fn push(&mut self, bytes: &[u8]) {
        let count = (OUTPUT_LIMIT - self.bytes.len()).min(bytes.len());
        self.bytes.extend_from_slice(&bytes[..count]);
        self.truncated |= count < bytes.len();
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

#[derive(Default)]
pub struct DebugOutput {
    pub stdout: Output,
    pub stderr: Output,
}

struct Pending {
    command: &'static str,
    deadline: Instant,
    result: Option<Result<Value, Error>>,
}

pub struct Client<R, W> {
    reader: BufReader<R>,
    writer: W,
    timeout: Duration,
    seq: i32,
    pending: BTreeMap<i32, Pending>,
    terminal: Option<Error>,
    initialized: bool,
    stop: Option<Value>,
    terminated: bool,
    output: DebugOutput,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Client<R, W> {
    pub fn new(reader: R, writer: W, timeout: Duration) -> Self {
        Self {
            reader: BufReader::new(reader),
            writer,
            timeout,
            seq: 0,
            pending: BTreeMap::new(),
            terminal: None,
            initialized: false,
            stop: None,
            terminated: false,
            output: DebugOutput::default(),
        }
    }

    async fn send(&mut self, mut message: Value, deadline: Instant) -> Result<i32, Error> {
        self.seq = self.seq.checked_add(1).ok_or(Error::PendingLimit)?;
        message["seq"] = self.seq.into();
        let body = serde_json::to_vec(&message).map_err(|_| Error::Malformed)?;
        if body.len() > MAX_BODY {
            return Err(Error::Oversize);
        }
        timeout_at(deadline, async {
            let header = format!("Content-Length: {}\r\n\r\n", body.len());
            self.writer.write_all(header.as_bytes()).await?;
            self.writer.write_all(&body).await?;
            self.writer.flush().await
        })
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Transport)?;
        Ok(self.seq)
    }

    pub async fn begin(&mut self, command: &'static str, arguments: Value) -> Result<i32, Error> {
        self.ensure_open()?;
        if self.pending.len() == MAX_PENDING {
            return Err(Error::PendingLimit);
        }
        let deadline = Instant::now() + self.timeout;
        let id = self
            .send(
                json!({"type":"request","command":command,"arguments":arguments}),
                deadline,
            )
            .await
            .map_err(|error| self.close(error))?;
        self.pending.insert(
            id,
            Pending {
                command,
                deadline,
                result: None,
            },
        );
        Ok(id)
    }

    pub async fn request(
        &mut self,
        command: &'static str,
        arguments: Value,
    ) -> Result<Value, Error> {
        let id = self.begin(command, arguments).await?;
        self.response(id).await
    }

    pub async fn response(&mut self, id: i32) -> Result<Value, Error> {
        self.ensure_open()?;
        loop {
            let pending = self.pending.get_mut(&id).ok_or(Error::Malformed)?;
            if let Some(result) = pending.result.take() {
                self.pending.remove(&id);
                return result;
            }
            let deadline = pending.deadline;
            self.receive(deadline).await?;
        }
    }

    pub async fn wait_initialized(&mut self, startup: i32) -> Result<(), Error> {
        self.ensure_open()?;
        let deadline = Instant::now() + self.timeout;
        loop {
            if matches!(
                self.pending.get(&startup).and_then(|p| p.result.as_ref()),
                Some(Err(_))
            ) {
                return Err(Error::Rejected);
            }
            if self.terminated {
                return Err(Error::Ended);
            }
            if self.initialized {
                return Ok(());
            }
            self.receive(deadline).await?;
        }
    }

    pub async fn stopped(&mut self) -> Result<Value, Error> {
        self.ensure_open()?;
        let deadline = Instant::now() + self.timeout;
        loop {
            if self.terminated {
                return Err(Error::Ended);
            }
            if let Some(stop) = self.stop.take() {
                return Ok(stop);
            }
            self.receive(deadline).await?;
        }
    }

    pub fn output(&self) -> &DebugOutput {
        &self.output
    }

    /// Best-effort teardown after cancellation or a broken incoming stream.
    /// No response is awaited and this client must be dropped after calling.
    pub async fn send_disconnect(
        &mut self,
        terminate_debuggee: bool,
        grace: Duration,
    ) -> Result<(), Error> {
        self.send(
            json!({
                "type":"request","command":"disconnect",
                "arguments":{"terminateDebuggee":terminate_debuggee}
            }),
            Instant::now() + grace,
        )
        .await
        .map(|_| ())
    }

    pub fn close(&mut self, reason: Error) -> Error {
        self.pending.clear();
        *self.terminal.get_or_insert(reason)
    }

    fn ensure_open(&self) -> Result<(), Error> {
        self.terminal.map_or(Ok(()), Err)
    }

    async fn receive(&mut self, deadline: Instant) -> Result<(), Error> {
        self.dispatch(deadline)
            .await
            .map_err(|error| self.close(error))
    }

    async fn dispatch(&mut self, deadline: Instant) -> Result<(), Error> {
        let deadline = self
            .pending
            .values()
            .filter(|pending| pending.result.is_none())
            .fold(deadline, |deadline, pending| deadline.min(pending.deadline));
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        match timeout_at(deadline, read_frame(&mut self.reader))
            .await
            .map_err(|_| Error::Timeout)??
        {
            Message::Response {
                request_seq,
                command,
                success,
                body,
                ..
            } => {
                let pending = self.pending.get_mut(&request_seq).ok_or(Error::Malformed)?;
                if pending.command != command || pending.result.is_some() {
                    return Err(Error::Malformed);
                }
                pending.result = Some(if success {
                    Ok(body)
                } else {
                    Err(Error::Rejected)
                });
            }
            Message::Event { event, body, .. } => match event.as_str() {
                "initialized" => self.initialized = true,
                "stopped" => self.stop = Some(body),
                "continued" => self.stop = None,
                "terminated" | "exited" => self.terminated = true,
                "output" => {
                    if let Some(text) = body["output"].as_str() {
                        match body["category"].as_str() {
                            None | Some("stdout") => self.output.stdout.push(text.as_bytes()),
                            Some("stderr") => self.output.stderr.push(text.as_bytes()),
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
            Message::Request { seq, command } => {
                self.send(
                    json!({
                        "type":"response","request_seq":seq,"command":command,
                        "success":false,"message":"Reverse requests are disabled"
                    }),
                    deadline,
                )
                .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, split, DuplexStream, WriteHalf};

    type FixtureClient = Client<tokio::io::ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>;

    fn fake_adapter() -> (FixtureClient, DuplexStream) {
        let (client, adapter) = duplex(4096);
        let (read, write) = split(client);
        (
            Client::new(read, write, Duration::from_millis(200)),
            adapter,
        )
    }

    async fn frame(adapter: &mut DuplexStream, message: Value) {
        let body = message.to_string();
        let wire = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        for chunk in wire.as_bytes().chunks(3) {
            adapter.write_all(chunk).await.unwrap();
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn fragmented_frames_correlate_out_of_order_responses_and_keep_events() {
        let (mut client, mut adapter) = fake_adapter();
        let fixture = tokio::spawn(async move {
            let Message::Request {
                seq: first,
                command,
            } = read_frame(&mut adapter).await.unwrap()
            else {
                panic!("expected launch");
            };
            assert_eq!(command, "launch");
            frame(
                &mut adapter,
                json!({"type":"event","seq":1,"event":"initialized"}),
            )
            .await;
            let Message::Request {
                seq: second,
                command,
            } = read_frame(&mut adapter).await.unwrap()
            else {
                panic!("expected configurationDone");
            };
            assert_eq!(command, "configurationDone");
            assert_eq!(second, first + 1);
            frame(&mut adapter, json!({"type":"response","seq":2,"request_seq":first,"command":"launch","success":true})).await;
            frame(
                &mut adapter,
                json!({"type":"event","seq":3,"event":"stopped","body":{"threadId":7}}),
            )
            .await;
            frame(&mut adapter, json!({"type":"response","seq":4,"request_seq":second,"command":"configurationDone","success":true})).await;
        });
        let launch = client.begin("launch", json!({})).await.unwrap();
        client.wait_initialized(launch).await.unwrap();
        let configuration = client.begin("configurationDone", json!({})).await.unwrap();
        assert_eq!(
            client.begin("threads", json!({})).await,
            Err(Error::PendingLimit)
        );
        client.response(configuration).await.unwrap();
        client.response(launch).await.unwrap();
        assert_eq!(client.stopped().await.unwrap()["threadId"], 7);
        fixture.await.unwrap();
    }

    #[tokio::test]
    async fn oversized_or_malformed_frames_close_all_pending_requests() {
        let cases = [
            (
                format!("Content-Length: {}\r\n\r\n", MAX_BODY + 1),
                Error::Oversize,
            ),
            ("x".repeat(MAX_HEADER), Error::Oversize),
            ("Content-Length: -1\r\n\r\n".into(), Error::Malformed),
            (
                "Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}".into(),
                Error::Malformed,
            ),
            ("Content-Length: 2\r\n\r\n{!".into(), Error::Malformed),
            ("Content-Length: 8\r\n\r\n{}".into(), Error::Malformed),
            ("Content-Length: 2\r\n".into(), Error::Malformed),
        ];
        for (wire, error) in cases {
            let (mut client, mut adapter) = fake_adapter();
            let id = client.begin("launch", json!({})).await.unwrap();
            let other = client.begin("configurationDone", json!({})).await.unwrap();
            adapter.write_all(wire.as_bytes()).await.unwrap();
            adapter.shutdown().await.unwrap();
            assert_eq!(client.response(id).await, Err(error), "{wire:?}");
            assert_eq!(client.response(other).await, Err(error));
        }
    }

    #[tokio::test]
    async fn exit_cancellation_and_deadline_settle_every_pending_request() {
        for terminal in [Error::Ended, Error::Canceled, Error::Timeout] {
            let (mut client, adapter) = fake_adapter();
            client.timeout = Duration::from_millis(15);
            let launch = client.begin("launch", json!({})).await.unwrap();
            let config = client.begin("configurationDone", json!({})).await.unwrap();
            let mut adapter = Some(adapter);
            match terminal {
                Error::Ended => drop(adapter.take()),
                Error::Canceled => {
                    client.close(Error::Canceled);
                }
                _ => {}
            }
            assert_eq!(client.response(config).await, Err(terminal));
            assert_eq!(client.response(launch).await, Err(terminal));
        }
    }

    #[tokio::test]
    async fn mismatched_response_cannot_settle_request_as_success() {
        let (mut client, mut adapter) = fake_adapter();
        let id = client.begin("launch", json!({})).await.unwrap();
        frame(
            &mut adapter,
            json!({"type":"response","seq":1,"request_seq":id,"command":"attach","success":true}),
        )
        .await;
        assert_eq!(client.response(id).await, Err(Error::Malformed));
    }

    #[tokio::test]
    async fn output_events_route_by_category_into_client_output() {
        let (mut client, mut adapter) = fake_adapter();
        let fixture = tokio::spawn(async move {
            let Message::Request { seq, command } = read_frame(&mut adapter).await.unwrap() else {
                panic!("expected threads");
            };
            assert_eq!(command, "threads");
            for (n, body) in [
                json!({"output":"plain;"}),
                json!({"category":"stdout","output":"out;"}),
                json!({"category":"stderr","output":"err;"}),
                json!({"category":"console","output":"console;"}),
                json!({"category":"stderr","output":42}),
                json!({"category":"stdout"}),
                json!({"output":"more;"}),
                json!({"category":"stderr","output":"err2;"}),
            ]
            .into_iter()
            .enumerate()
            {
                frame(
                    &mut adapter,
                    json!({"type":"event","seq":n + 1,"event":"output","body":body}),
                )
                .await;
            }
            frame(&mut adapter, json!({"type":"response","seq":9,"request_seq":seq,"command":"threads","success":true})).await;
        });
        assert_eq!(client.output().stdout.text(), "");
        assert_eq!(client.output().stderr.text(), "");
        let threads = client.begin("threads", json!({})).await.unwrap();
        client.response(threads).await.unwrap();
        fixture.await.unwrap();
        assert_eq!(client.output().stdout.text(), "plain;out;more;");
        assert_eq!(client.output().stderr.text(), "err;err2;");
        assert!(!client.output().stdout.truncated);
        assert!(!client.output().stderr.truncated);
    }

    #[test]
    fn output_accumulates_and_truncates_at_the_exact_limit() {
        let mut output = Output::default();
        assert!(!output.truncated);
        output.push(b"hello ");
        output.push(b"debuggee");
        assert_eq!(output.text(), "hello debuggee");
        assert!(!output.truncated);
        assert_eq!(output.bytes.len(), 14);

        // Exactly OUTPUT_LIMIT bytes in pieces is not truncated.
        output.push(&vec![b'a'; OUTPUT_LIMIT - 14]);
        assert_eq!(output.bytes.len(), OUTPUT_LIMIT);
        assert!(!output.truncated);
        output.push(b"");
        assert!(!output.truncated);

        // One more byte sets the flag and the length stays OUTPUT_LIMIT.
        output.push(b"x");
        assert!(output.truncated);
        assert_eq!(output.bytes.len(), OUTPUT_LIMIT);
        assert_eq!(output.bytes[OUTPUT_LIMIT - 1], b'a');
        assert_eq!(output.text().len(), OUTPUT_LIMIT);

        // A single oversized push keeps the first OUTPUT_LIMIT bytes.
        let mut oversized = Output::default();
        let flood: Vec<u8> = (b'a'..=b'z').cycle().take(3 * OUTPUT_LIMIT + 5).collect();
        oversized.push(&flood);
        assert!(oversized.truncated);
        assert_eq!(oversized.bytes, flood[..OUTPUT_LIMIT]);
        assert_eq!(oversized.text().as_bytes(), &flood[..OUTPUT_LIMIT]);
        // Later pushes after the cap add nothing and keep the flag set.
        oversized.push(b"tail");
        assert!(oversized.truncated);
        assert_eq!(oversized.bytes, flood[..OUTPUT_LIMIT]);
    }

    #[test]
    fn output_split_multibyte_char_at_the_limit_decodes_lossy() {
        let mut output = Output::default();
        // A 3-byte char straddling the cap boundary: E2 82 fit, AC is cut.
        output.push(&vec![b'a'; OUTPUT_LIMIT - 2]);
        output.push("€".as_bytes());
        assert!(output.truncated);
        assert_eq!(output.bytes.len(), OUTPUT_LIMIT);
        assert_eq!(output.bytes[OUTPUT_LIMIT - 2], 0xe2);
        assert_eq!(output.bytes[OUTPUT_LIMIT - 1], 0x82);

        // Lossy decode replaces the cut char without panicking; U+FFFD is
        // 3 bytes, so the decoded string grows by one byte past the cap.
        let text = output.text();
        assert_eq!(text.len(), OUTPUT_LIMIT + 1);
        assert!(text.ends_with('\u{fffd}'));
        assert_eq!(&text[..OUTPUT_LIMIT - 2], "a".repeat(OUTPUT_LIMIT - 2));

        // Same when only the single lead byte fits before the cap.
        let mut lead_only = Output::default();
        lead_only.push(&vec![b'b'; OUTPUT_LIMIT - 1]);
        lead_only.push("€".as_bytes());
        assert!(lead_only.truncated);
        assert_eq!(lead_only.bytes.len(), OUTPUT_LIMIT);
        assert_eq!(lead_only.bytes[OUTPUT_LIMIT - 1], 0xe2);
        let lead_text = lead_only.text();
        assert_eq!(lead_text.len(), OUTPUT_LIMIT + 2);
        assert!(lead_text.ends_with('\u{fffd}'));
        assert_eq!(&lead_text[..OUTPUT_LIMIT - 1], "b".repeat(OUTPUT_LIMIT - 1));
    }

    #[test]
    fn debug_output_caps_stdout_and_stderr_independently() {
        let mut output = DebugOutput::default();
        output.stdout.push(&vec![b'o'; OUTPUT_LIMIT + 1]);
        assert!(output.stdout.truncated);
        assert_eq!(output.stdout.text().len(), OUTPUT_LIMIT);
        assert!(!output.stderr.truncated);
        assert_eq!(output.stderr.text(), "");

        output.stderr.push(b"warnings");
        assert_eq!(output.stderr.text(), "warnings");
        assert!(!output.stderr.truncated);
        output.stderr.push(&vec![b'e'; OUTPUT_LIMIT - 8]);
        assert_eq!(output.stderr.text().len(), OUTPUT_LIMIT);
        assert!(!output.stderr.truncated);

        output.stderr.push(b"!");
        assert!(output.stderr.truncated);
        assert_eq!(output.stderr.text().len(), OUTPUT_LIMIT);
        assert_eq!(output.stdout.text(), "o".repeat(OUTPUT_LIMIT));
    }
}
