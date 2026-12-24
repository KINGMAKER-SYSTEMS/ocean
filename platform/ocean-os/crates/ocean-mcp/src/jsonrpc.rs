//! JSON-RPC 2.0 message types, as used by MCP over any transport.
//!
//! Only the subset MCP needs: client→server requests and notifications, and
//! whatever a server sends back (answers, notifications and its own requests).

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub const JSONRPC_VERSION: &str = "2.0";

/// A JSON-RPC request carrying a numeric id. MCP ids may be string or number;
/// we always send numbers and match responses by the number we sent.
#[derive(Debug, Clone, Serialize)]
pub struct Request {
    pub jsonrpc: &'static str,
    pub id: u64,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Request {
    pub fn new(id: u64, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            method: method.into(),
            params,
        }
    }
}

/// A JSON-RPC notification — a request with no id, expecting no response.
#[derive(Debug, Clone, Serialize)]
pub struct Notification {
    pub jsonrpc: &'static str,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Notification {
    pub fn new(method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            method: method.into(),
            params,
        }
    }
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JSON-RPC error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

/// A message read from the server: an answer to one of our requests (`id` with
/// `result` or `error`), a request of its own (`id` with `method`) or a
/// notification (`method` alone).
#[derive(Debug, Clone, Deserialize)]
pub struct Incoming {
    #[allow(dead_code)]
    pub jsonrpc: Option<String>,
    /// JSON-RPC id, kept as a raw `Value` so we match both numeric ids (what we
    /// send) and string ids (which some real servers echo back). Modeling this
    /// as `Option<u64>` would deserialize a string id to `None`, misclassify the
    /// response as a notification, and hang the request until timeout.
    #[serde(default)]
    pub id: Option<Value>,
    #[serde(default)]
    pub method: Option<String>,
    /// `Some(Null)` for an explicit `"result": null`, which is still an answer.
    #[serde(default, deserialize_with = "present")]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<RpcError>,
}

fn present<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(value).map(Some)
}

/// The messages in one received frame. Protocol version 2025-03-26 lets a
/// server send several at once as an array.
pub(crate) fn parse_frame(raw: &str) -> serde_json::Result<Vec<Incoming>> {
    if raw.trim_start().starts_with('[') {
        serde_json::from_str(raw)
    } else {
        serde_json::from_str(raw).map(|message| vec![message])
    }
}

impl Incoming {
    /// True for an answer: an id with a `result` or an `error`. The id alone
    /// does not decide it, because a server numbers its own requests as it
    /// likes and may use a number that we are waiting on. `method` does not
    /// decide it either: some servers repeat it in their answers.
    pub fn is_response(&self) -> bool {
        self.id.is_some() && (self.result.is_some() || self.error.is_some())
    }

    /// Whether this message's id matches the numeric id we sent (accepting a
    /// string-encoded id too).
    pub fn matches_id(&self, sent: u64) -> bool {
        match &self.id {
            Some(Value::Number(n)) => n.as_u64() == Some(sent),
            Some(Value::String(s)) => s.parse::<u64>().ok() == Some(sent),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Incoming {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn numeric_id_response_matches() {
        let msg = parse(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#);
        assert!(msg.is_response());
        assert!(msg.matches_id(7));
        assert!(!msg.matches_id(8));
    }

    #[test]
    fn string_id_response_still_matches_and_is_a_response() {
        // Some real servers echo the id as a string. Must not be misclassified
        // as a notification (which would hang the request until timeout).
        let msg = parse(r#"{"jsonrpc":"2.0","id":"7","result":{}}"#);
        assert!(msg.is_response(), "string-id message is a response");
        assert!(
            msg.matches_id(7),
            "string id matches the numeric id we sent"
        );
    }

    #[test]
    fn notification_is_not_a_response() {
        let msg = parse(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#);
        assert!(!msg.is_response());
    }

    #[test]
    fn a_server_request_with_our_id_is_not_a_response() {
        let msg = parse(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#);
        assert!(!msg.is_response());
    }

    #[test]
    fn a_null_result_is_an_answer() {
        assert!(parse(r#"{"jsonrpc":"2.0","id":7,"result":null}"#).is_response());
        assert!(!parse(r#"{"jsonrpc":"2.0","id":7}"#).is_response());
    }

    #[test]
    fn a_frame_holds_one_message_or_an_array_of_them() {
        assert_eq!(parse_frame(r#"{"id":1,"result":{}}"#).unwrap().len(), 1);
        let batch = parse_frame(r#" [{"id":1,"result":{}},{"method":"ping","id":"a"}]"#).unwrap();
        assert!(batch[0].is_response());
        assert_eq!(batch[1].method.as_deref(), Some("ping"));
    }

    #[test]
    fn response_with_method_present_is_still_a_response() {
        // Some servers repeat `method` in their answers.
        let msg = parse(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","result":{}}"#);
        assert!(msg.is_response());
        assert!(msg.matches_id(3));
    }
}
