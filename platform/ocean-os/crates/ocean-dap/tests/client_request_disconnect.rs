use std::time::Duration;

use ocean_dap::{Client, Error};
use serde_json::{json, Value};
use tokio::io::{
    duplex, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf,
    WriteHalf,
};

type Adapter = (BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>);

fn pair() -> (
    Client<ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>,
    Adapter,
) {
    let (client_end, adapter_end) = duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(client_end);
    let (adapter_reader, adapter_writer) = tokio::io::split(adapter_end);
    (
        Client::new(reader, writer, Duration::from_secs(5)),
        (BufReader::new(adapter_reader), adapter_writer),
    )
}

/// Reads one Content-Length frame, returning its length and parsed JSON body.
async fn read_frame(reader: &mut BufReader<ReadHalf<DuplexStream>>) -> (usize, Value) {
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let len: usize = line
        .strip_prefix("Content-Length: ")
        .and_then(|rest| rest.trim_end().parse().ok())
        .expect("Content-Length header");
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line, "\r\n");
    let mut body = vec![0; len];
    reader.read_exact(&mut body).await.unwrap();
    (len, serde_json::from_slice(&body).unwrap())
}

async fn reply(adapter: &mut Adapter, success: bool, body: Value) {
    let (_, request) = read_frame(&mut adapter.0).await;
    assert_eq!(request["type"], "request");
    assert_eq!(request["command"], "threads");
    let payload = serde_json::to_vec(&json!({
        "seq": 1, "type": "response", "request_seq": request["seq"],
        "command": "threads", "success": success, "body": body,
    }))
    .unwrap();
    let header = format!("Content-Length: {}\r\n\r\n", payload.len());
    adapter.1.write_all(header.as_bytes()).await.unwrap();
    adapter.1.write_all(&payload).await.unwrap();
}

#[tokio::test]
async fn request_returns_body_on_success() {
    let (mut client, mut adapter) = pair();
    let body = json!({"threads": [{"id": 1, "name": "main"}]});
    let (result, ()) = tokio::join!(
        client.request("threads", json!({})),
        reply(&mut adapter, true, body.clone())
    );
    assert_eq!(result, Ok(body));
}

#[tokio::test]
async fn request_maps_unsuccessful_response_to_rejected() {
    let (mut client, mut adapter) = pair();
    let (result, ()) = tokio::join!(
        client.request("threads", json!({})),
        reply(&mut adapter, false, json!({}))
    );
    assert_eq!(result, Err(Error::Rejected));
}

#[tokio::test]
async fn send_disconnect_writes_one_frame_without_awaiting_reply() {
    for terminate in [true, false] {
        let (mut client, mut adapter) = pair();
        client
            .send_disconnect(terminate, Duration::from_secs(1))
            .await
            .expect("send_disconnect returns without a reply");
        let (len, frame) = read_frame(&mut adapter.0).await;
        assert_eq!(frame["type"], "request");
        assert_eq!(frame["command"], "disconnect");
        assert_eq!(frame["arguments"], json!({"terminateDebuggee": terminate}));
        assert_eq!(frame["seq"], 1);
        assert_eq!(len, serde_json::to_vec(&frame).unwrap().len());
        // Dropping the client closes its write side: no second frame follows.
        drop(client);
        let mut rest = Vec::new();
        adapter.0.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
    }
}
