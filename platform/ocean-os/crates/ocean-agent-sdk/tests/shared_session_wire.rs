//! Strict wire fixtures for shared-session contracts (OMP MP01).
//!
//! Every committed fixture under `tests/fixtures/shared_session/` is decoded
//! and re-encoded byte-exact, so a change to any field name, tag or ordering
//! is a visible wire change. Malformed, unknown and out-of-bounds inputs are
//! refused without echoing the offending key or value.

use ocean_agent_sdk::shared_session::{
    AuthorityError, CommandText, Disclosure, DisclosurePolicy, DisplayName, Grant,
    GuestCommandKind, GuestFrame, HostAck, ParticipantGrant, ProtocolName, ProtocolV1, Refusal,
    Topology, MAX_COMMAND_TEXT_BYTES, MAX_DISPLAY_NAME_BYTES,
};

const POLICY: &str = include_str!("fixtures/shared_session/disclosure_policy.json");
const VIEW_LINK: &str = include_str!("fixtures/shared_session/grant_view.json");
const CONTROL_LINK: &str = include_str!("fixtures/shared_session/grant_control.json");
const GUEST_FRAMES: &str = include_str!("fixtures/shared_session/guest_frames.jsonl");
const HOST_ACKS: &str = include_str!("fixtures/shared_session/host_acks.jsonl");
const TOPOLOGY: &str = include_str!("fixtures/shared_session/topology.json");

/// The host-side decode step: any parse failure becomes the fixed
/// `malformed` refusal and nothing about the bytes is retained.
fn decode_or_refuse(raw: &str) -> HostAck {
    match serde_json::from_str::<GuestFrame>(raw) {
        Ok(_) => HostAck::Accepted {
            turn: ocean_agent_sdk::shared_session::TurnRef(uuid::Uuid::nil()),
        },
        Err(_) => HostAck::Refused {
            reason: Refusal::Malformed,
        },
    }
}

fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(raw: &str) -> T {
    let value: T = serde_json::from_str(raw).expect("fixture decodes");
    let encoded = serde_json::to_string(&value).expect("fixture encodes");
    assert_eq!(encoded.trim(), raw.trim(), "fixture is not byte-exact");
    value
}

#[test]
fn policy_grant_and_topology_fixtures_round_trip_byte_exact() {
    let policy: DisclosurePolicy = round_trip(POLICY);
    assert_eq!(policy.disclosure, Disclosure::Summary);
    assert_eq!(
        policy.allowed_commands,
        [GuestCommandKind::Prompt, GuestCommandKind::Steer]
            .into_iter()
            .collect()
    );

    let view: ParticipantGrant = round_trip(VIEW_LINK);
    assert_eq!(view.grant, Grant::View);
    let control: ParticipantGrant = round_trip(CONTROL_LINK);
    assert_eq!(control.grant, Grant::Control);
    assert!(control.grant.includes(Grant::View));
    assert!(!view.grant.includes(Grant::Control));

    let topology: Topology = round_trip(TOPOLOGY);
    assert_eq!(topology, Topology::HostAuthoritative);
}

#[test]
fn every_guest_command_and_host_ack_round_trips_byte_exact() {
    let mut commands = Vec::new();
    for line in GUEST_FRAMES.lines() {
        let frame: GuestFrame = round_trip(line);
        assert_eq!(frame.protocol, ProtocolName);
        assert_eq!(frame.version, ProtocolV1);
        commands.push(frame.command.kind());
    }
    assert_eq!(
        commands,
        [
            GuestCommandKind::Prompt,
            GuestCommandKind::Steer,
            GuestCommandKind::Cancel
        ]
    );

    let mut outcomes = Vec::new();
    for line in HOST_ACKS.lines() {
        let ack: HostAck = round_trip(line);
        outcomes.push(ack);
    }
    assert_eq!(
        outcomes,
        [
            HostAck::Accepted {
                turn: ocean_agent_sdk::shared_session::TurnRef(uuid::Uuid::nil()),
            },
            HostAck::Refused {
                reason: Refusal::NotPermitted
            },
        ]
    );
}

#[test]
fn malformed_unknown_and_out_of_bounds_frames_are_refused() {
    let valid = |command: serde_json::Value| -> serde_json::Value {
        serde_json::json!({
            "protocol": "ocean.share.session",
            "version": 1,
            "share": "00000000-0000-4000-8000-000000000100",
            "participant": "00000000-0000-4000-8000-000000000002",
            "command": command,
        })
    };
    let prompt = serde_json::json!({ "command": "prompt", "text": "list the files" });

    // Unknown fields at the frame and command level are refused.
    let mut unknown_top = valid(prompt.clone());
    unknown_top["SECRET_ATTACKER_KEY"] = serde_json::json!(true);
    assert!(serde_json::from_value::<GuestFrame>(unknown_top.clone()).is_err());
    let mut unknown_nested = valid(prompt.clone());
    unknown_nested["command"]["model_id"] = serde_json::json!("gpt-6");
    assert!(serde_json::from_value::<GuestFrame>(unknown_nested).is_err());

    // The derived parser error names the offending key (it is a developer-facing
    // message), so a host must never forward it to a guest. Every decode
    // failure maps to the one fixed `malformed` refusal, which carries no
    // input at all.
    let error = serde_json::from_value::<GuestFrame>(unknown_top.clone()).expect_err("unknown key");
    assert!(error.to_string().contains("unknown field"));
    let ack = decode_or_refuse(&serde_json::to_string(&unknown_top).expect("json"));
    assert_eq!(
        ack,
        HostAck::Refused {
            reason: Refusal::Malformed
        }
    );
    assert!(!serde_json::to_string(&ack)
        .expect("json")
        .contains("SECRET_ATTACKER_KEY"));

    // Unknown command tag, unknown grant, unknown disclosure, unknown refusal.
    for (command, label) in [
        (
            serde_json::json!({ "command": "approve", "text": "x" }),
            "unknown tag",
        ),
        (
            serde_json::json!({ "command": "steer", "text": "x" }),
            "steer without turn",
        ),
        (
            serde_json::json!({ "command": "cancel" }),
            "cancel without turn",
        ),
        (
            serde_json::json!({ "command": "prompt" }),
            "prompt without text",
        ),
        (serde_json::json!("prompt"), "command as a string"),
    ] {
        assert!(
            serde_json::from_value::<GuestFrame>(valid(command.clone())).is_err(),
            "{label} decoded"
        );
    }
    assert!(serde_json::from_value::<Grant>(serde_json::json!("approve")).is_err());
    assert!(serde_json::from_value::<Disclosure>(serde_json::json!("secret")).is_err());
    assert!(serde_json::from_value::<Refusal>(serde_json::json!("because: <text>")).is_err());

    // Duplicate keys are refused rather than last-wins.
    let duplicate = r#"{"protocol":"ocean.share.session","version":1,"share":"00000000-0000-4000-8000-000000000100","participant":"00000000-0000-4000-8000-000000000002","command":{"command":"prompt","text":"a","text":"b"}}"#;
    assert!(serde_json::from_str::<GuestFrame>(duplicate).is_err());

    // Wrong protocol name and unknown version do not decode.
    let mut wrong_name = valid(prompt.clone());
    wrong_name["protocol"] = serde_json::json!("ocean.share");
    assert!(serde_json::from_value::<GuestFrame>(wrong_name).is_err());
    let mut future = valid(prompt.clone());
    future["version"] = serde_json::json!(2);
    assert!(serde_json::from_value::<GuestFrame>(future).is_err());
    let mut legacy = valid(prompt);
    legacy["version"] = serde_json::json!(0);
    assert!(serde_json::from_value::<GuestFrame>(legacy).is_err());

    // A policy with an unknown field or an out-of-allowlist command is refused.
    assert!(serde_json::from_str::<DisclosurePolicy>(
        r#"{"disclosure":"summary","allowed_commands":["approve_tool"]}"#
    )
    .is_err());
    assert!(
        serde_json::from_str::<DisclosurePolicy>(r#"{"disclosure":"summary","cwd":"/"}"#).is_err()
    );
    // `allowed_commands` is optional and defaults to empty (read-only).
    let read_only: DisclosurePolicy =
        serde_json::from_str(r#"{"disclosure":"full"}"#).expect("defaults");
    assert!(read_only.allowed_commands.is_empty());

    // Boundaries: exactly at the limit is admitted, one past it is refused.
    assert!(DisplayName::new("x".repeat(MAX_DISPLAY_NAME_BYTES)).is_ok());
    assert_eq!(
        DisplayName::new("x".repeat(MAX_DISPLAY_NAME_BYTES + 1)),
        Err(AuthorityError::InvalidDisplayName)
    );
    assert_eq!(
        DisplayName::new("   "),
        Err(AuthorityError::InvalidDisplayName)
    );
    assert_eq!(
        DisplayName::new("bad\u{7f}name"),
        Err(AuthorityError::InvalidDisplayName)
    );
    assert!(CommandText::new("x".repeat(MAX_COMMAND_TEXT_BYTES)).is_ok());
    assert_eq!(
        CommandText::new("x".repeat(MAX_COMMAND_TEXT_BYTES + 1)),
        Err(AuthorityError::InvalidCommandText)
    );
    assert_eq!(
        CommandText::new("\n\t "),
        Err(AuthorityError::InvalidCommandText)
    );
    // The bound is UTF-8 bytes, not characters.
    assert_eq!(
        CommandText::new("é".repeat(MAX_COMMAND_TEXT_BYTES / 2 + 1)),
        Err(AuthorityError::InvalidCommandText)
    );
    assert!(CommandText::new("é".repeat(MAX_COMMAND_TEXT_BYTES / 2)).is_ok());

    // Bound violations are refused at decode as well as at construction.
    let mut too_long = valid(serde_json::json!({ "command": "prompt", "text": "x" }));
    too_long["command"]["text"] = serde_json::json!("x".repeat(MAX_COMMAND_TEXT_BYTES + 1));
    assert!(serde_json::from_value::<GuestFrame>(too_long).is_err());
    let blank = valid(serde_json::json!({ "command": "prompt", "text": "  " }));
    assert!(serde_json::from_value::<GuestFrame>(blank).is_err());
    let mut long_name = serde_json::json!({
        "participant": "00000000-0000-4000-8000-000000000002",
        "display_name": "x",
        "grant": "control"
    });
    long_name["display_name"] = serde_json::json!("x".repeat(MAX_DISPLAY_NAME_BYTES + 1));
    assert!(serde_json::from_value::<ParticipantGrant>(long_name).is_err());

    // Errors are fixed strings that carry no input.
    assert_eq!(
        AuthorityError::InvalidDisplayName.to_string(),
        "invalid display name"
    );
    assert_eq!(
        AuthorityError::InvalidCommandText.to_string(),
        "invalid command text"
    );
}
