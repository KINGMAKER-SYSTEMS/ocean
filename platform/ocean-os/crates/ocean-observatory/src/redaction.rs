//! Observatory payloads are allow-listed types: no runtime event or raw payload is serializable here.
//! Keep free-form values restricted to safe labels and fixed reason/error codes at adapter boundaries.
use crate::EventPayload;
#[derive(Debug, thiserror::Error)]
pub enum RedactionError {
    #[error("event has no safe observatory projection")]
    Unsupported,
}
pub fn serialize_safe(payload: &EventPayload) -> Result<String, serde_json::Error> {
    serde_json::to_string(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialize_safe_daemon_started_json_carries_tag_and_version() {
        let json = serialize_safe(&EventPayload::DaemonStarted {
            version: "1.2.3".to_string(),
        })
        .expect("serialization must succeed");
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(value["kind"], "DaemonStarted");
        assert_eq!(value["data"]["version"], "1.2.3");
    }

    #[test]
    fn serialize_safe_daemon_started_round_trips() {
        let payload = EventPayload::DaemonStarted {
            version: "0.42.0".to_string(),
        };
        let json = serialize_safe(&payload).expect("serialization must succeed");
        let back: EventPayload = serde_json::from_str(&json).expect("round-trip must deserialize");
        assert!(
            matches!(&back, EventPayload::DaemonStarted { version } if version == "0.42.0"),
            "unexpected round-tripped payload: {back:?}"
        );
    }

    #[test]
    fn serialize_safe_daemon_stopping_without_reason_serializes_present_null() {
        let json = serialize_safe(&EventPayload::DaemonStopping { reason: None })
            .expect("serialization must succeed");
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(value["kind"], "DaemonStopping");
        assert_eq!(
            value["data"].get("reason").map(|v| v.is_null()),
            Some(true),
            "reason must serialize as a present null"
        );
        let back: EventPayload = serde_json::from_str(&json).expect("round-trip must deserialize");
        assert!(matches!(
            back,
            EventPayload::DaemonStopping { reason: None }
        ));
    }

    #[test]
    fn serialize_safe_daemon_stopping_with_reason_round_trips() {
        let payload = EventPayload::DaemonStopping {
            reason: Some("idle_timeout".to_string()),
        };
        let json = serialize_safe(&payload).expect("serialization must succeed");
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(value["kind"], "DaemonStopping");
        assert_eq!(value["data"]["reason"], "idle_timeout");
        let back: EventPayload = serde_json::from_str(&json).expect("round-trip must deserialize");
        assert!(
            matches!(&back, EventPayload::DaemonStopping { reason } if reason.as_deref() == Some("idle_timeout")),
            "unexpected round-tripped payload: {back:?}"
        );
    }
}
