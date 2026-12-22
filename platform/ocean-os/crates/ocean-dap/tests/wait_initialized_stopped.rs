use std::time::Duration;

use ocean_dap::{Client, Error};
use serde_json::{json, Value};
use tokio::io::{
    duplex, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf,
    WriteHalf,
};

type Adapter = (BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>);
type TestClient = Client<ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>;

fn pair() -> (TestClient, Adapter) {
    let (client_end, adapter_end) = duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(client_end);
    let (adapter_reader, adapter_writer) = tokio::io::split(adapter_end);
    (
        Client::new(reader, writer, Duration::from_secs(5)),
        (BufReader::new(adapter_reader), adapter_writer),
    )
}

async fn write_frame(adapter: &mut Adapter, message: Value) {
    let payload = serde_json::to_vec(&message).unwrap();
    let header = format!("Content-Length: {}\r\n\r\n", payload.len());
    adapter.1.write_all(header.as_bytes()).await.unwrap();
    adapter.1.write_all(&payload).await.unwrap();
}

async fn event(adapter: &mut Adapter, name: &str, body: Value) {
    write_frame(
        adapter,
        json!({"seq": 1, "type": "event", "event": name, "body": body}),
    )
    .await;
}

/// Reads the client's request frame and answers it with the given outcome.
async fn respond(adapter: &mut Adapter, success: bool) {
    let mut line = String::new();
    adapter.0.read_line(&mut line).await.unwrap();
    let len: usize = line
        .strip_prefix("Content-Length: ")
        .and_then(|rest| rest.trim_end().parse().ok())
        .expect("Content-Length header");
    line.clear();
    adapter.0.read_line(&mut line).await.unwrap();
    let mut body = vec![0; len];
    adapter.0.read_exact(&mut body).await.unwrap();
    let request: Value = serde_json::from_slice(&body).unwrap();
    write_frame(
        adapter,
        json!({
            "seq": 2, "type": "response", "request_seq": request["seq"],
            "command": request["command"], "success": success, "body": {},
        }),
    )
    .await;
}

#[tokio::test]
async fn wait_initialized_ok_after_initialized_event() {
    let (mut client, mut adapter) = pair();
    let startup = client.begin("launch", json!({})).await.unwrap();
    respond(&mut adapter, true).await;
    event(&mut adapter, "initialized", json!({})).await;
    assert_eq!(client.wait_initialized(startup).await, Ok(()));
}

#[tokio::test]
async fn wait_initialized_rejected_when_startup_fails() {
    let (mut client, mut adapter) = pair();
    let startup = client.begin("launch", json!({})).await.unwrap();
    respond(&mut adapter, false).await;
    assert_eq!(client.wait_initialized(startup).await, Err(Error::Rejected));
}

#[tokio::test]
async fn wait_initialized_ended_after_terminated_event() {
    let (mut client, mut adapter) = pair();
    let startup = client.begin("launch", json!({})).await.unwrap();
    respond(&mut adapter, true).await;
    event(&mut adapter, "terminated", json!({})).await;
    assert_eq!(client.wait_initialized(startup).await, Err(Error::Ended));
}

#[tokio::test]
async fn stopped_returns_stopped_event_body() {
    let (mut client, mut adapter) = pair();
    let body = json!({"reason": "breakpoint", "threadId": 1, "allThreadsStopped": true});
    event(&mut adapter, "stopped", body.clone()).await;
    assert_eq!(client.stopped().await, Ok(body));
}

#[tokio::test]
async fn continued_clears_pending_stop() {
    let (client_end, adapter_end) = duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(client_end);
    let (adapter_reader, adapter_writer) = tokio::io::split(adapter_end);
    let mut client = Client::new(reader, writer, Duration::from_millis(200));
    let mut adapter = (BufReader::new(adapter_reader), adapter_writer);
    event(&mut adapter, "stopped", json!({"reason": "step"})).await;
    event(&mut adapter, "continued", json!({"threadId": 1})).await;
    event(&mut adapter, "initialized", json!({})).await;
    // wait_initialized consumes all three events, leaving no pending stop.
    assert_eq!(client.wait_initialized(0).await, Ok(()));
    assert_eq!(client.stopped().await, Err(Error::Timeout));
}

#[tokio::test]
async fn stopped_ended_after_exited_event() {
    let (mut client, mut adapter) = pair();
    event(&mut adapter, "exited", json!({"exitCode": 0})).await;
    assert_eq!(client.stopped().await, Err(Error::Ended));
}
