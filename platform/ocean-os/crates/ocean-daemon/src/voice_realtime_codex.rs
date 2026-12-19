//! Experimental Codex app-server realtime transport.
//!
//! Upstream `thread/realtime/*` methods are experimental and may change.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
};

pub(crate) const BIN_ENV: &str = "OCEAN_CODEX_APP_SERVER_BIN";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Error {
    AuthOrLimit(String),
    Other(String),
}
impl Error {
    fn classify(s: String) -> Self {
        let lower = s.to_lowercase();
        if [
            "usage_limit_reached",
            "usagelimitexceeded",
            "ratelimitexceeded",
        ]
        .iter()
        .any(|id| lower.contains(id))
        {
            return Self::AuthOrLimit(s);
        }
        if lower.contains("requires api key auth")
            || lower.contains("usage limit")
            || lower.contains("usage-limit")
            || lower.contains("rate limit")
            || lower.contains("limit reached")
        {
            Self::AuthOrLimit(s)
        } else {
            Self::Other(s)
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RealtimeStartParams {
    pub thread_id: String,
    pub output_modality: String,
    pub transport: RealtimeTransport,
    pub voice: String,
    pub model: String,
    pub prompt: String,
}
#[derive(Debug, Clone, Serialize)]
pub(crate) struct RealtimeTransport {
    #[serde(rename = "type")]
    pub kind: String,
    pub sdp: String,
}
#[derive(Debug, Clone, Serialize)]
pub(crate) struct WebRtcOffer {
    pub sdp: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Started {
    pub thread_id: Option<String>,
}
#[derive(Debug, Deserialize)]
pub(crate) struct Sdp {
    pub sdp: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OutputAudioDelta {
    pub audio: AudioPayload,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioPayload {
    pub data: String,
    pub sample_rate: u32,
    pub num_channels: u32,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranscriptDelta {
    pub delta: String,
    pub thread_id: Option<String>,
    pub role: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranscriptDone {
    pub text: String,
    pub thread_id: Option<String>,
    pub role: Option<String>,
}
#[derive(Debug, Deserialize)]
pub(crate) struct RealtimeError {
    pub message: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Closed {
    pub thread_id: Option<String>,
}

pub(crate) fn version_supported(version: &str) -> bool {
    let v = version
        .split_whitespace()
        .find(|part| part.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or("");
    let v = v.trim_start_matches('v');
    let mut nums = v.split('.').filter_map(|n| n.parse::<u64>().ok());
    match (nums.next(), nums.next()) {
        (Some(major), Some(minor)) => (major, minor) >= (0, 169),
        _ => false,
    }
}

pub(crate) async fn check_version(bin: &str) -> Result<(), Error> {
    let mut command = Command::new(bin);
    command.arg("--version").kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .map_err(|_| Error::Other("codex version probe timed out".into()))?
        .map_err(|e| Error::Other(format!("codex binary unavailable: {e}")))?;
    let text = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || !version_supported(&text) {
        return Err(Error::Other("codex version must be at least 0.169".into()));
    }
    Ok(())
}

pub(crate) struct Client {
    child: Child,
    input: ChildStdin,
    next_id: u64,
    events: tokio::sync::mpsc::UnboundedSender<Value>,
    receiver: tokio::sync::mpsc::UnboundedReceiver<Value>,
    response_rx: tokio::sync::mpsc::UnboundedReceiver<Value>,
}
impl Client {
    pub(crate) async fn spawn() -> Result<Self, Error> {
        let bin = std::env::var(BIN_ENV).unwrap_or_else(|_| "codex".into());
        check_version(&bin).await?;
        let mut child = Command::new(bin)
            .args(["app-server"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Error::Other(format!("codex app-server unavailable: {e}")))?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| Error::Other("missing app-server stdin".into()))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| Error::Other("missing app-server stdout".into()))?;
        let channels = tokio::sync::mpsc::unbounded_channel();
        let (responses, mut response_rx) = tokio::sync::mpsc::unbounded_channel();
        let events = channels.0.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(output);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let Ok(message) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        if message.get("id").is_some() {
                            let _ = responses.send(message);
                        } else if message.get("method").is_some() {
                            let _ = events.send(message);
                        }
                    }
                }
            }
        });
        let mut client = Self {
            child,
            input,
            response_rx,
            next_id: 1,
            events: channels.0,
            receiver: channels.1,
        };
        client.request("initialize", json!({"clientInfo":{"name":"ocean","version":"0.1"},"capabilities":{"experimentalApi":true}})).await?;
        client.notify("initialized", json!({})).await?;
        Ok(client)
    }
    async fn notify(&mut self, method: &str, params: Value) -> Result<(), Error> {
        let mut bytes =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","method":method,"params":params}))
                .map_err(|e| Error::Other(e.to_string()))?;
        bytes.push(b"\n"[0]);
        self.input
            .write_all(&bytes)
            .await
            .map_err(|e| Error::Other(e.to_string()))?;
        self.input
            .flush()
            .await
            .map_err(|e| Error::Other(e.to_string()))
    }
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let mut bytes = serde_json::to_vec(&msg).map_err(|e| Error::Other(e.to_string()))?;
        bytes.push(b'\n');
        let deadline = tokio::time::timeout(Duration::from_secs(20), async {
            self.input
                .write_all(&bytes)
                .await
                .map_err(|e| Error::Other(e.to_string()))?;
            self.input
                .flush()
                .await
                .map_err(|e| Error::Other(e.to_string()))?;
            loop {
                let msg = self
                    .response_rx
                    .recv()
                    .await
                    .ok_or_else(|| Error::Other("app-server closed stdout".into()))?;
                if msg.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(error) = msg.get("error") {
                    return Err(Error::classify(error.to_string()));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        })
        .await
        .map_err(|_| Error::Other("app-server request timed out".into()))?;
        deadline
    }
    pub(crate) async fn start(&mut self, params: RealtimeStartParams) -> Result<Sdp, Error> {
        let thread_id = params.thread_id.clone();
        self.request(
            "thread/realtime/start",
            serde_json::to_value(params).map_err(|e| Error::Other(e.to_string()))?,
        )
        .await?;
        let mut unrelated = Vec::new();
        let answer = loop {
            let event = tokio::time::timeout(Duration::from_secs(20), self.receiver.recv())
                .await
                .map_err(|_| Error::Other("realtime SDP timed out".into()))?
                .ok_or_else(|| Error::Other("app-server event stream closed".into()))?;
            let event_thread = event["params"]["threadId"].as_str();
            if event_thread.is_some_and(|id| id != thread_id) {
                unrelated.push(event);
                continue;
            }
            if event["method"] == "thread/realtime/error" {
                break Err(Error::classify(event["params"].to_string()));
            }
            if event["method"] == "thread/realtime/sdp" {
                break serde_json::from_value(event["params"].clone())
                    .map_err(|e| Error::Other(e.to_string()));
            }
        };
        for event in unrelated {
            let _ = self.events.send(event);
        }
        answer
    }
    pub(crate) async fn start_thread(&mut self) -> Result<String, Error> {
        let r = self.request("thread/start", json!({})).await?;
        r["thread"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::Other("thread/start missing id".into()))
    }
    pub(crate) async fn next_event(&mut self) -> Option<Value> {
        self.receiver.recv().await
    }
    pub(crate) async fn stop(&mut self, thread_id: &str) -> Result<(), Error> {
        self.request("thread/realtime/stop", json!({"threadId":thread_id}))
            .await?;
        Ok(())
    }
    pub(crate) async fn shutdown(&mut self) -> io::Result<()> {
        self.child.kill().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_gate() {
        assert!(!version_supported("codex 0.168.9"));
        assert!(version_supported("codex 0.169.0"));
    }
    #[test]
    fn failure_classification() {
        assert!(matches!(
            Error::classify("realtime conversation requires API key auth".into()),
            Error::AuthOrLimit(_)
        ));
        assert!(matches!(
            Error::classify("usage limit exceeded".into()),
            Error::AuthOrLimit(_)
        ));
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn sdp_offer_round_trip() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("ocean-codex-mock-{}", std::process::id()));
        std::fs::write(&path, "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'codex 0.169.0'; exit; fi\nwhile IFS= read -r line; do echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"sdp\":\"answer-sdp\"}}'; done\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bin = path.to_string_lossy().to_string();
        check_version(&bin).await.unwrap();
        let mut child = Command::new(&bin)
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (_response_tx, response_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client {
            input: child.stdin.take().unwrap(),
            response_rx,
            child,
            next_id: 1,
            events: tx,
            receiver: rx,
        };
        let params = RealtimeStartParams {
            thread_id: "t".into(),
            output_modality: "audio".into(),
            transport: RealtimeTransport {
                kind: "webrtc".into(),
                sdp: "offer-sdp".into(),
            },
            voice: "alloy".into(),
            model: "gpt-realtime".into(),
            prompt: "hello".into(),
        };
        let serialized = serde_json::to_value(&params).unwrap();
        assert_eq!(serialized["transport"]["sdp"], "offer-sdp");
        assert_eq!(client.start(params).await.unwrap().sdp, "answer-sdp");
        let _ = client.shutdown().await;
        let _ = std::fs::remove_file(path);
    }
}
