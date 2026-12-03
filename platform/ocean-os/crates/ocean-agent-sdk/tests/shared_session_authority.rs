//! Executable authority proofs for shared-session contracts (OMP MP01).
//!
//! Each test drives the pure `Authority` evaluator a host daemon applies to
//! every guest frame. The evaluator is the single gate between a guest and a
//! session, so a refusal here is a refusal in production.

use ocean_agent_sdk::shared_session::{
    Authority, AuthorityError, CommandText, Disclosure, DisclosurePolicy, DisplayName, Grant,
    GuestCommand, GuestCommandKind, GuestFrame, HostAck, LiveTurn, ParticipantGrant, ParticipantId,
    ProtocolName, ProtocolV1, Refusal, ShareId, Topology, TurnRef, PROTOCOL_NAME, PROTOCOL_VERSION,
};

const VIEWER: ParticipantId = ParticipantId(uuid::Uuid::from_u128(1));
const CONTROLLER: ParticipantId = ParticipantId(uuid::Uuid::from_u128(2));
const STRANGER: ParticipantId = ParticipantId(uuid::Uuid::from_u128(3));
const LIVE: TurnRef = TurnRef(uuid::Uuid::from_u128(10));
const REPLACED: TurnRef = TurnRef(uuid::Uuid::from_u128(11));

fn grant(participant: ParticipantId, name: &str, grant: Grant) -> ParticipantGrant {
    ParticipantGrant {
        participant,
        display_name: DisplayName::new(name).expect("name"),
        grant,
    }
}

/// A share with one viewer and one controller; prompts, steers and cancels are
/// all allowed for controllers.
fn open_share(live: Option<LiveTurn>) -> Authority {
    Authority::new(
        ShareId::from_u128(100),
        DisclosurePolicy {
            disclosure: Disclosure::Summary,
            allowed_commands: [
                GuestCommandKind::Prompt,
                GuestCommandKind::Steer,
                GuestCommandKind::Cancel,
            ]
            .into_iter()
            .collect(),
        },
        [
            grant(VIEWER, "viewer", Grant::View),
            grant(CONTROLLER, "controller", Grant::Control),
        ],
        live,
    )
    .expect("valid table")
}

fn frame(participant: ParticipantId, command: GuestCommand) -> GuestFrame {
    GuestFrame {
        protocol: ProtocolName,
        version: ProtocolV1,
        share: ShareId::from_u128(100),
        participant,
        command,
    }
}

fn text(value: &str) -> CommandText {
    CommandText::new(value).expect("text")
}

fn accepted(turn: TurnRef) -> HostAck {
    HostAck::Accepted { turn }
}

fn refused(reason: Refusal) -> HostAck {
    HostAck::Refused { reason }
}

/// Every (participant × command) cell against a share whose turn `LIVE` is
/// running and steerable, and against an idle share for prompts.
#[test]
fn authority_matrix_refuses_every_cell_a_guest_must_not_reach() {
    let live = Some(LiveTurn {
        turn: LIVE,
        steerable: true,
    });
    let running = open_share(live);
    let idle = open_share(None);

    // A viewer sees everything and may send nothing, even commands the policy
    // allows for controllers.
    for command in [
        GuestCommand::Prompt { text: text("p") },
        GuestCommand::Steer {
            turn: LIVE,
            text: text("s"),
        },
        GuestCommand::Cancel { turn: LIVE },
    ] {
        assert_eq!(
            running.evaluate(&frame(VIEWER, command.clone())),
            refused(Refusal::NotPermitted),
            "viewer sent {command:?}"
        );
    }

    // A controller may steer and cancel the exact live turn, and may not start
    // a prompt while that turn is running.
    assert_eq!(
        running.evaluate(&frame(
            CONTROLLER,
            GuestCommand::Steer {
                turn: LIVE,
                text: text("s")
            }
        )),
        accepted(LIVE)
    );
    assert_eq!(
        running.evaluate(&frame(CONTROLLER, GuestCommand::Cancel { turn: LIVE })),
        accepted(LIVE)
    );
    assert_eq!(
        running.evaluate(&frame(CONTROLLER, GuestCommand::Prompt { text: text("p") })),
        refused(Refusal::NoActiveTurn)
    );

    // On an idle share a controller may prompt, and any steer or cancel is
    // refused because there is nothing live to reach.
    assert_eq!(
        idle.evaluate(&frame(CONTROLLER, GuestCommand::Prompt { text: text("p") })),
        accepted(TurnRef::from_u128(0))
    );
    assert_eq!(
        idle.evaluate(&frame(
            CONTROLLER,
            GuestCommand::Steer {
                turn: LIVE,
                text: text("s")
            }
        )),
        refused(Refusal::NoActiveTurn)
    );
    assert_eq!(
        idle.evaluate(&frame(CONTROLLER, GuestCommand::Cancel { turn: LIVE })),
        refused(Refusal::NoActiveTurn)
    );

    // A participant the host never admitted is refused before its command is
    // even considered.
    for command in [
        GuestCommand::Prompt { text: text("p") },
        GuestCommand::Steer {
            turn: LIVE,
            text: text("s"),
        },
        GuestCommand::Cancel { turn: LIVE },
    ] {
        assert_eq!(
            running.evaluate(&frame(STRANGER, command.clone())),
            refused(Refusal::UnknownParticipant),
            "stranger sent {command:?}"
        );
    }
}

/// A steer or cancel names a turn. Only the turn that is live right now is
/// reachable; a stale turn id from an earlier turn of the same session is
/// refused, so a replayed frame cannot land in a replacement turn's inbox.
#[test]
fn a_command_reaches_only_the_exact_live_turn() {
    let running = open_share(Some(LiveTurn {
        turn: LIVE,
        steerable: true,
    }));
    assert_eq!(
        running.evaluate(&frame(
            CONTROLLER,
            GuestCommand::Steer {
                turn: REPLACED,
                text: text("s")
            }
        )),
        refused(Refusal::NoActiveTurn)
    );
    assert_eq!(
        running.evaluate(&frame(CONTROLLER, GuestCommand::Cancel { turn: REPLACED })),
        refused(Refusal::NoActiveTurn)
    );

    // A live turn that no longer accepts steering refuses a steer; its cancel
    // is likewise refused once it is draining, because the only turn a cancel
    // may reach is one that is live and steerable right now.
    let draining = open_share(Some(LiveTurn {
        turn: LIVE,
        steerable: false,
    }));
    assert_eq!(
        draining.evaluate(&frame(
            CONTROLLER,
            GuestCommand::Steer {
                turn: LIVE,
                text: text("s")
            }
        )),
        refused(Refusal::NoActiveTurn)
    );
    assert_eq!(
        draining.evaluate(&frame(CONTROLLER, GuestCommand::Cancel { turn: LIVE })),
        refused(Refusal::NoActiveTurn)
    );
}

/// A guest frame names a share, never a session. A frame for any share other
/// than the one this authority governs is refused, so the same participant on
/// two shares cannot carry a command from one to the other, and no frame can
/// name a session the host did not attach to the share.
#[test]
fn a_frame_cannot_reach_another_share_or_session() {
    let running = open_share(Some(LiveTurn {
        turn: LIVE,
        steerable: true,
    }));
    let mut foreign = frame(CONTROLLER, GuestCommand::Cancel { turn: LIVE });
    foreign.share = ShareId::from_u128(200);
    assert_eq!(running.evaluate(&foreign), refused(Refusal::UnknownShare));

    // A participant admitted only to another share is a stranger here even if
    // it presents that share's identifier.
    let other = Authority::new(
        ShareId::from_u128(200),
        DisclosurePolicy::default(),
        [grant(ParticipantId::from_u128(42), "other", Grant::Control)],
        Some(LiveTurn {
            turn: LIVE,
            steerable: true,
        }),
    )
    .expect("valid table");
    let mut cross = frame(
        ParticipantId::from_u128(42),
        GuestCommand::Cancel { turn: LIVE },
    );
    cross.share = ShareId::from_u128(100);
    assert_eq!(
        running.evaluate(&cross),
        refused(Refusal::UnknownParticipant)
    );
    // On its own share that participant is admitted with control, and still
    // may send nothing because that share's policy allows no command.
    let mut own = frame(
        ParticipantId::from_u128(42),
        GuestCommand::Cancel { turn: LIVE },
    );
    own.share = ShareId::from_u128(200);
    assert_eq!(
        other.evaluate(&own),
        refused(Refusal::CommandNotAllowed),
        "the other share allows no commands"
    );

    // There is no wire field for a session: a frame that tries to add one is
    // refused at decode, never evaluated.
    let mut with_session =
        serde_json::to_value(frame(CONTROLLER, GuestCommand::Cancel { turn: LIVE })).expect("json");
    with_session.as_object_mut().expect("object").insert(
        "session_id".to_owned(),
        serde_json::json!(uuid::Uuid::nil().to_string()),
    );
    assert!(serde_json::from_value::<GuestFrame>(with_session).is_err());
}

/// The command allowlist is a policy the host sets, not something a grant
/// overrides. A controller on a share that allows only prompts cannot steer or
/// cancel; on a share that allows nothing it is effectively read-only; and on
/// a share that allows steering without prompts it can steer but not prompt.
#[test]
fn allowed_commands_bound_even_a_controller() {
    let live = Some(LiveTurn {
        turn: LIVE,
        steerable: true,
    });
    let steer = || GuestCommand::Steer {
        turn: LIVE,
        text: text("s"),
    };
    let cancel = || GuestCommand::Cancel { turn: LIVE };
    let prompt = || GuestCommand::Prompt { text: text("p") };

    let prompt_only = Authority::new(
        ShareId::from_u128(100),
        DisclosurePolicy {
            disclosure: Disclosure::Summary,
            allowed_commands: [GuestCommandKind::Prompt].into_iter().collect(),
        },
        [grant(CONTROLLER, "controller", Grant::Control)],
        None,
    )
    .expect("valid table");
    assert_eq!(
        prompt_only.evaluate(&frame(CONTROLLER, prompt())),
        accepted(TurnRef::from_u128(0))
    );
    assert_eq!(
        prompt_only.evaluate(&frame(CONTROLLER, steer())),
        refused(Refusal::CommandNotAllowed)
    );
    assert_eq!(
        prompt_only.evaluate(&frame(CONTROLLER, cancel())),
        refused(Refusal::CommandNotAllowed)
    );

    // The default policy allows nothing: a share starts read-only.
    let read_only = Authority::new(
        ShareId::from_u128(100),
        DisclosurePolicy::default(),
        [grant(CONTROLLER, "controller", Grant::Control)],
        live,
    )
    .expect("valid table");
    assert_eq!(
        read_only.evaluate(&frame(CONTROLLER, prompt())),
        refused(Refusal::CommandNotAllowed)
    );
    assert_eq!(
        read_only.evaluate(&frame(CONTROLLER, steer())),
        refused(Refusal::CommandNotAllowed)
    );
    assert_eq!(
        read_only.evaluate(&frame(CONTROLLER, cancel())),
        refused(Refusal::CommandNotAllowed)
    );

    let steer_only = Authority::new(
        ShareId::from_u128(100),
        DisclosurePolicy {
            disclosure: Disclosure::Full,
            allowed_commands: [GuestCommandKind::Steer].into_iter().collect(),
        },
        [grant(CONTROLLER, "controller", Grant::Control)],
        live,
    )
    .expect("valid table");
    assert_eq!(
        steer_only.evaluate(&frame(CONTROLLER, steer())),
        accepted(LIVE)
    );
    assert_eq!(
        steer_only.evaluate(&frame(CONTROLLER, prompt())),
        refused(Refusal::CommandNotAllowed)
    );
}

/// Tool approval, model changes, permission decisions and every other host-
/// only mutation are not guest commands. The allowlist type has exactly three
/// values, the guest command enum has exactly three variants, and no wire
/// spelling of a host-only action decodes.
#[test]
fn guests_cannot_approve_tools_change_models_or_leave_the_allowlist() {
    // The allowlist is closed: every wire spelling outside it is refused.
    for not_a_command in [
        "approve_tool",
        "permission_decision",
        "allow",
        "allow_session",
        "deny",
        "set_model",
        "change_model",
        "session_config",
        "compact",
        "delete_session",
        "spawn_subagent",
        "invite",
        "revoke",
    ] {
        let value = serde_json::json!({
            "protocol": PROTOCOL_NAME,
            "version": PROTOCOL_VERSION,
            "share": ShareId::from_u128(100),
            "participant": CONTROLLER,
            "command": { "command": not_a_command, "text": "x" },
        });
        assert!(
            serde_json::from_value::<GuestFrame>(value).is_err(),
            "{not_a_command} decoded as a guest command"
        );
        let policy_value =
            serde_json::json!({ "disclosure": "summary", "allowed_commands": [not_a_command] });
        assert!(
            serde_json::from_value::<DisclosurePolicy>(policy_value).is_err(),
            "{not_a_command} decoded into the allowlist"
        );
    }

    // A control grant does not carry approval or model authority: the grant
    // type has two values and nothing else decodes.
    for not_a_grant in ["approve", "admin", "host", "owner", "model", "write"] {
        assert!(
            serde_json::from_value::<Grant>(not_a_grant.into()).is_err(),
            "{not_a_grant} decoded as a grant"
        );
    }

    // A tool-approval shape is not a command even when wrapped as one, and an
    // extra approval field on a valid command is refused.
    let approval = serde_json::json!({
        "protocol": PROTOCOL_NAME,
        "version": PROTOCOL_VERSION,
        "share": ShareId::from_u128(100),
        "participant": CONTROLLER,
        "command": { "command": "prompt", "decision_token": "secret", "decision": "allow" },
    });
    assert!(serde_json::from_value::<GuestFrame>(approval).is_err());
}

/// Revocation is immediate and total: once the host drops a participant's
/// grant, every command it sends is refused as an unknown participant.
#[test]
fn a_revoked_participant_loses_every_command() {
    let mut running = open_share(Some(LiveTurn {
        turn: LIVE,
        steerable: true,
    }));
    assert!(matches!(
        running.evaluate(&frame(CONTROLLER, GuestCommand::Cancel { turn: LIVE })),
        HostAck::Accepted { .. }
    ));
    let revoked = Authority::new(
        running.share(),
        running.policy().clone(),
        [grant(VIEWER, "viewer", Grant::View)],
        Some(LiveTurn {
            turn: LIVE,
            steerable: true,
        }),
    )
    .expect("valid table");
    running = revoked;
    for command in [
        GuestCommand::Prompt { text: text("p") },
        GuestCommand::Steer {
            turn: LIVE,
            text: text("s"),
        },
        GuestCommand::Cancel { turn: LIVE },
    ] {
        assert_eq!(
            running.evaluate(&frame(CONTROLLER, command.clone())),
            refused(Refusal::UnknownParticipant)
        );
    }
}

/// The protocol is versioned and the version is enforced: a frame with the
/// wrong name or an unknown version is refused before it decodes, so an old
/// host and a new guest reject each other rather than misreading a frame. The
/// evaluator repeats the check so an in-process frame is held to the same gate.
#[test]
fn protocol_and_version_are_enforced_before_any_other_check() {
    let base =
        serde_json::to_value(frame(STRANGER, GuestCommand::Cancel { turn: LIVE })).expect("json");
    for (field, value) in [
        ("protocol", serde_json::json!("ocean.share")),
        ("protocol", serde_json::json!("omp.collab")),
        ("version", serde_json::json!(PROTOCOL_VERSION + 1)),
        ("version", serde_json::json!(0)),
    ] {
        let mut wrong = base.clone();
        wrong[field] = value;
        assert!(
            serde_json::from_value::<GuestFrame>(wrong).is_err(),
            "{field} change decoded"
        );
    }

    // Topology has one value; anything else is not a share.
    assert_eq!(
        serde_json::to_value(Topology::HostAuthoritative).expect("json"),
        serde_json::json!("host_authoritative")
    );
    assert!(serde_json::from_value::<Topology>(serde_json::json!("peer_to_peer")).is_err());
}

/// A grant table that names a participant twice is a host bug and cannot be
/// built.
#[test]
fn a_participant_may_hold_only_one_grant() {
    let duplicate = Authority::new(
        ShareId::from_u128(100),
        DisclosurePolicy::default(),
        [
            grant(CONTROLLER, "controller", Grant::Control),
            grant(CONTROLLER, "controller-again", Grant::View),
        ],
        None,
    );
    assert_eq!(duplicate, Err(AuthorityError::DuplicateParticipant));
}
