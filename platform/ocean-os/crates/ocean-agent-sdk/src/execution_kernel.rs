//! Ocean's private Python/JavaScript kernel protocol. The host retains the
//! originating turn's tool catalog, permission policy, and cancellation handle.

use std::{fmt, marker::PhantomData};

use serde::{
    de::{value::MapAccessDeserializer, DeserializeOwned, IntoDeserializer, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{extension_lifecycle, AgentSessionId, AgentTurnId};

pub use extension_lifecycle::{FrameError, MAX_FRAME_BYTES};

pub const MAX_CELL_OUTPUT_BYTES: usize = 32 * 1024;
pub const MAX_CALLBACKS_PER_CELL: u8 = 16;

#[derive(Serialize, Deserialize)]
enum ProtocolName {
    #[serde(rename = "ocean.execution.kernel")]
    Kernel,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "T: Deserialize<'de>"))]
struct Frame<T> {
    #[serde(deserialize_with = "enum_string")]
    protocol: ProtocolName,
    version: u8,
    #[serde(deserialize_with = "object")]
    message: T,
}

// Serde's derived structs can also decode positional sequences. Restrict
// objects and enum strings explicitly at this versioned wire boundary.
fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<T, D::Error> {
    struct Object<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }

    de.deserialize_map(Object(PhantomData))
}

fn enum_string<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<T, D::Error> {
    T::deserialize(String::deserialize(de)?.into_deserializer())
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, FrameError> {
    let frame: Frame<T> = extension_lifecycle::decode_frame(bytes)?;
    if frame.version != 1 {
        return Err(FrameError::InvalidFrame);
    }
    Ok(frame.message)
}

fn encode(message: &impl Serialize) -> Result<Vec<u8>, FrameError> {
    extension_lifecycle::encode_frame(&Frame {
        protocol: ProtocolName::Kernel,
        version: 1,
        message,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Python,
    #[serde(rename = "javascript")]
    JavaScript,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelIdentity {
    pub session_id: AgentSessionId,
    pub kernel_id: Uuid,
    #[serde(deserialize_with = "enum_string")]
    pub language: Language,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CellScope {
    #[serde(deserialize_with = "object")]
    pub kernel: KernelIdentity,
    pub turn_id: AgentTurnId,
    pub cell_id: Uuid,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostMessage {
    Initialize {
        #[serde(deserialize_with = "object")]
        kernel: KernelIdentity,
    },
    Run {
        #[serde(deserialize_with = "object")]
        scope: CellScope,
        source: String,
    },
    CallbackResult {
        #[serde(deserialize_with = "object")]
        scope: CellScope,
        sequence: u8,
        #[serde(deserialize_with = "decode_callback_outcome")]
        outcome: CallbackOutcome,
    },
    Shutdown {
        #[serde(deserialize_with = "object")]
        kernel: KernelIdentity,
    },
}

impl HostMessage {
    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        decode(bytes)
    }

    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        encode(self)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum CallbackOutcome {
    Ok { text: String },
    Denied {},
    ToolError {},
    OutputLimit {},
}

fn decode_callback_outcome<'de, D: Deserializer<'de>>(de: D) -> Result<CallbackOutcome, D::Error> {
    let fields = Map::<String, Value>::deserialize(de)?;
    if !fields.get("status").is_some_and(Value::is_string) {
        return Err(serde::de::Error::custom("callback status must be a string"));
    }
    serde_json::from_value(Value::Object(fields)).map_err(serde::de::Error::custom)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum KernelMessage {
    Ready {
        #[serde(deserialize_with = "object")]
        kernel: KernelIdentity,
    },
    Callback(CallbackRequest),
    Finished(CellOutput),
}

impl KernelMessage {
    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        decode(bytes)
    }

    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        encode(self)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallbackRequest {
    #[serde(deserialize_with = "object")]
    pub scope: CellScope,
    pub sequence: u8,
    pub tool: String,
    pub arguments: Map<String, Value>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellStatus {
    Completed,
    Error,
    OutputLimit,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CellOutput {
    #[serde(deserialize_with = "object")]
    pub scope: CellScope,
    #[serde(deserialize_with = "enum_string")]
    pub status: CellStatus,
    pub stdout: String,
    pub stderr: String,
    pub result: String,
}

/// Host-local identity of a dedicated kernel connection. Create once, at
/// launch, and source it from the reader that received the frame.
pub struct KernelChannel(Uuid);

impl Default for KernelChannel {
    fn default() -> Self {
        Self(Uuid::new_v4())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Closed,
    WrongOrigin,
    CallbackOrder,
    CallbackLimit,
    RecursiveTool,
    ToolNotAllowed,
    InvalidArguments,
    OutputLimit,
}

/// Host-side admission and accounting for one cell. This checks the private
/// channel, scope, order and callback eligibility before permission dispatch.
/// The callback's approval and execution remain the runtime's responsibility.
pub struct CellGate<'a> {
    channel: &'a KernelChannel,
    scope: CellScope,
    parent_tool: &'a str,
    reviewed_leaf_tools: &'a [&'a str],
    next_sequence: u8,
    pending: bool,
    closed: bool,
}

impl<'a> CellGate<'a> {
    /// The host supplies the scope from the current invocation and intersects
    /// its reviewed leaf tools with the originating turn's effective registry.
    pub fn new(
        channel: &'a KernelChannel,
        scope: CellScope,
        parent_tool: &'a str,
        reviewed_leaf_tools: &'a [&'a str],
    ) -> Self {
        Self {
            channel,
            scope,
            parent_tool,
            reviewed_leaf_tools,
            next_sequence: 1,
            pending: false,
            closed: false,
        }
    }

    fn check_origin(&self, channel: &KernelChannel, scope: CellScope) -> Result<(), Refusal> {
        if self.closed {
            return Err(Refusal::Closed);
        }
        if self.channel.0 != channel.0 || self.scope != scope {
            return Err(Refusal::WrongOrigin);
        }
        Ok(())
    }

    /// Apply the registered target's schema before starting any approval or
    /// running the tool. A refused frame never advances callback state.
    pub fn accept_callback(
        &mut self,
        channel: &KernelChannel,
        request: &CallbackRequest,
        arguments_valid: impl FnOnce(&str, &Map<String, Value>) -> bool,
    ) -> Result<(), Refusal> {
        self.check_origin(channel, request.scope)?;
        if self.pending || request.sequence != self.next_sequence {
            return Err(Refusal::CallbackOrder);
        }
        if request.sequence > MAX_CALLBACKS_PER_CELL {
            return Err(Refusal::CallbackLimit);
        }
        if request.tool == self.parent_tool {
            return Err(Refusal::RecursiveTool);
        }
        if !self.reviewed_leaf_tools.contains(&request.tool.as_str()) {
            return Err(Refusal::ToolNotAllowed);
        }
        if !arguments_valid(&request.tool, &request.arguments) {
            return Err(Refusal::InvalidArguments);
        }
        self.pending = true;
        Ok(())
    }

    /// Check and retire the pending callback before publishing its result
    /// (including denial). A late completion after revocation cannot reopen it.
    pub fn complete_callback(
        &mut self,
        channel: &KernelChannel,
        scope: CellScope,
        sequence: u8,
    ) -> Result<(), Refusal> {
        self.check_origin(channel, scope)?;
        if !self.pending || sequence != self.next_sequence {
            return Err(Refusal::CallbackOrder);
        }
        self.pending = false;
        self.next_sequence += 1;
        Ok(())
    }

    /// Accept the one terminal output frame for the cell.
    pub fn finish(&mut self, channel: &KernelChannel, output: &CellOutput) -> Result<(), Refusal> {
        self.check_origin(channel, output.scope)?;
        if self.pending {
            return Err(Refusal::CallbackOrder);
        }
        self.revoke();
        let decoded_bytes = output
            .stdout
            .len()
            .saturating_add(output.stderr.len())
            .saturating_add(output.result.len());
        if decoded_bytes > MAX_CELL_OUTPUT_BYTES || matches!(output.status, CellStatus::OutputLimit)
        {
            return Err(Refusal::OutputLimit);
        }
        Ok(())
    }

    /// Revoke before cancelling, dropping or replacing the kernel/cell.
    pub fn revoke(&mut self) {
        self.closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> CellScope {
        CellScope {
            kernel: KernelIdentity {
                session_id: AgentSessionId::new_v4(),
                kernel_id: Uuid::new_v4(),
                language: Language::Python,
            },
            turn_id: AgentTurnId::new_v4(),
            cell_id: Uuid::new_v4(),
        }
    }

    #[test]
    fn check_origin_accepts_only_the_bound_channel_and_scope() {
        let channel = KernelChannel::default();
        let other_channel = KernelChannel::default();
        let bound = scope();
        let mut gate = CellGate::new(&channel, bound, "kernel", &[]);

        assert_eq!(gate.check_origin(&channel, bound), Ok(()));
        assert_eq!(
            gate.check_origin(&other_channel, bound),
            Err(Refusal::WrongOrigin)
        );
        assert_eq!(
            gate.check_origin(&channel, scope()),
            Err(Refusal::WrongOrigin)
        );

        gate.revoke();
        assert_eq!(gate.check_origin(&channel, bound), Err(Refusal::Closed));
    }

    fn decode(value: Value) -> Result<CallbackOutcome, String> {
        decode_callback_outcome(value).map_err(|error| error.to_string())
    }

    #[test]
    fn decode_callback_outcome_accepts_each_variant() {
        match decode(serde_json::json!({"status": "ok", "text": "hi"})) {
            Ok(CallbackOutcome::Ok { text }) => assert_eq!(text, "hi"),
            _ => panic!("expected ok outcome with text"),
        }
        assert!(matches!(
            decode(serde_json::json!({"status": "denied"})),
            Ok(CallbackOutcome::Denied {})
        ));
        assert!(matches!(
            decode(serde_json::json!({"status": "tool_error"})),
            Ok(CallbackOutcome::ToolError {})
        ));
        assert!(matches!(
            decode(serde_json::json!({"status": "output_limit"})),
            Ok(CallbackOutcome::OutputLimit {})
        ));
    }

    #[test]
    fn decode_callback_outcome_requires_a_string_status() {
        for value in [
            serde_json::json!({}),
            serde_json::json!({"status": 1}),
            serde_json::json!({"status": null}),
        ] {
            let error = decode(value).err().expect("non-string status must fail");
            assert!(
                error.contains("callback status must be a string"),
                "unexpected error: {error}"
            );
        }
    }

    #[test]
    fn decode_callback_outcome_rejects_unknown_fields_and_statuses() {
        assert!(decode(serde_json::json!({"status": "ok", "text": "x", "extra": 1})).is_err());
        let error = decode(serde_json::json!({"status": "bogus"}))
            .err()
            .expect("unknown status must fail");
        assert!(
            !error.contains("callback status must be a string"),
            "unexpected error: {error}"
        );
    }
}
