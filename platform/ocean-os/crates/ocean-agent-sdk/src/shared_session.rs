//! Strict, metadata-only authority and wire contracts for shared sessions
//! (OMP work package MP01).
//!
//! A shared session is one host daemon that owns an [`AgentSessionId`] and
//! admits remote viewers or controllers. Ocean's hub topology is the same as
//! OMP's collab: the host is authoritative and guests never peer with each
//! other. The daemon keeps every runtime, session, model, tool and permission
//! decision; a guest only renders state and gathers intent.
//!
//! This module owns wire vocabulary and a pure authority evaluator. It owns no
//! transport, encryption, relay, admission or execution. Nothing here mints a
//! grant: the host operator confers grants, and the host daemon evaluates them
//! before any frame reaches a session.
//!
//! # Provenance
//!
//! The grant vocabulary (view versus control links, host-only session
//! mutation, guest command scoping) is adapted from the MIT-licensed Oh My Pi
//! collab protocol (`packages/wire/src/index.ts`, audited revision
//! `03c48d073bd4849726cc14750b5aecfa310bdf26`, Copyright (c) 2025 Mario
//! Zechner, Copyright (c) 2025-2026 Can Bölük). No source is copied; see
//! `NOTICE.md`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Protocol name carried by every share frame and grant document.
pub const PROTOCOL_NAME: &str = "ocean.share.session";
/// Only protocol version accepted by this module.
pub const PROTOCOL_VERSION: u16 = 1;
/// Longest guest display name, in UTF-8 bytes.
pub const MAX_DISPLAY_NAME_BYTES: usize = 64;
/// Longest guest command text (a prompt or steer), in UTF-8 bytes. The daemon
/// caps steering text at 32 KiB; a guest may not exceed the host's own ceiling.
pub const MAX_COMMAND_TEXT_BYTES: usize = 32 * 1024;

/// Validation failure for a bounded guest-supplied value.
///
/// The variants carry no input and the messages are fixed, so a transport may
/// surface one to a guest or a log without reflecting untrusted text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorityError {
    /// Display name empty, too long, or containing control characters.
    InvalidDisplayName,
    /// Command text empty or too long.
    InvalidCommandText,
    /// The grant table names a participant more than once.
    DuplicateParticipant,
}

impl std::fmt::Display for AuthorityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidDisplayName => f.write_str("invalid display name"),
            Self::InvalidCommandText => f.write_str("invalid command text"),
            Self::DuplicateParticipant => f.write_str("duplicate participant"),
        }
    }
}

impl std::error::Error for AuthorityError {}

// ---------------------------------------------------------------------------
// Bounded guest values
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Identifiers
// ---------------------------------------------------------------------------

/// Strict protocol name marker: serializes to [`PROTOCOL_NAME`] and refuses
/// any other string on decode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProtocolName;

impl Serialize for ProtocolName {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(PROTOCOL_NAME)
    }
}

impl<'de> Deserialize<'de> for ProtocolName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        if value != PROTOCOL_NAME {
            return Err(serde::de::Error::custom("unsupported protocol"));
        }
        Ok(Self)
    }
}

/// Strict protocol version marker: serializes to [`PROTOCOL_VERSION`] and
/// refuses any other number on decode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProtocolV1;

impl Serialize for ProtocolV1 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u16(PROTOCOL_VERSION)
    }
}

impl<'de> Deserialize<'de> for ProtocolV1 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = u16::deserialize(deserializer)?;
        if value != PROTOCOL_VERSION {
            return Err(serde::de::Error::custom("unsupported protocol version"));
        }
        Ok(Self)
    }
}

/// Host-assigned identifier of a shared session. It is a label for one share,
/// never a credential and never an `AgentSessionId`; the host daemon alone maps
/// it to the session it owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ShareId(pub Uuid);

impl ShareId {
    /// Mint a fresh identifier. Only a host calls this.
    #[must_use]
    pub fn new_v4() -> Self {
        Self(Uuid::new_v4())
    }

    /// Build from a fixed value, for deterministic fixtures.
    #[must_use]
    pub fn from_u128(value: u128) -> Self {
        Self(Uuid::from_u128(value))
    }

    /// Borrow the inner UUID.
    #[must_use]
    pub fn inner(&self) -> Uuid {
        self.0
    }
}

/// Host-assigned identifier of one admitted participant. It scopes every
/// command a participant sends, so a grant can never name another peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ParticipantId(pub Uuid);

impl ParticipantId {
    /// Build from a fixed value, for deterministic fixtures.
    #[must_use]
    pub fn from_u128(value: u128) -> Self {
        Self(Uuid::from_u128(value))
    }

    /// Borrow the inner UUID.
    #[must_use]
    pub fn inner(&self) -> Uuid {
        self.0
    }
}

/// Identifier of the turn a command targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TurnRef(pub Uuid);

impl TurnRef {
    /// Build from a fixed value, for deterministic fixtures.
    #[must_use]
    pub fn from_u128(value: u128) -> Self {
        Self(Uuid::from_u128(value))
    }
}

// ---------------------------------------------------------------------------
// Grants
// ---------------------------------------------------------------------------

/// What a participant may do with the shared session.
///
/// Grants are additive and ordered: `Control` implies `View`. There is
/// deliberately no grant for tool approval, model changes, session deletion,
/// or reaching another session; those are host-only by construction and no
/// wire value can express them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    /// Render the disclosed session state and stream. Send nothing.
    View,
    /// Everything in [`Grant::View`], plus submit prompts, steer a live turn
    /// and cancel a turn, subject to [`Disclosure::allowed_commands`].
    Control,
}

impl Grant {
    /// Whether this grant includes `other`.
    #[must_use]
    pub fn includes(self, other: Grant) -> bool {
        self >= other
    }

    /// The single wire tag for this grant.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Grant::View => "view",
            Grant::Control => "control",
        }
    }
}

/// A bounded display name a participant chose for itself.
///
/// On the wire it is a JSON string. Decode is strict: an invalid value fails
/// with the fixed [`AuthorityError`] message and never carries the input.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DisplayName(String);

impl DisplayName {
    /// Validate and construct a nonempty, control-free name of at most
    /// [`MAX_DISPLAY_NAME_BYTES`] UTF-8 bytes.
    pub fn new(value: impl Into<String>) -> Result<Self, AuthorityError> {
        let value = value.into();
        let trimmed = value.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_DISPLAY_NAME_BYTES
            || trimmed.chars().any(char::is_control)
        {
            return Err(AuthorityError::InvalidDisplayName);
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Borrow the admitted name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<DisplayName> for String {
    fn from(value: DisplayName) -> Self {
        value.0
    }
}

impl TryFrom<String> for DisplayName {
    type Error = AuthorityError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// Bounded guest command text.
///
/// On the wire it is a JSON string. Decode is strict: an invalid value fails
/// with the fixed [`AuthorityError`] message and never carries the input.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CommandText(String);

impl CommandText {
    /// Validate and construct nonempty text of at most
    /// [`MAX_COMMAND_TEXT_BYTES`] UTF-8 bytes.
    pub fn new(value: impl Into<String>) -> Result<Self, AuthorityError> {
        let value = value.into();
        if value.trim().is_empty() || value.len() > MAX_COMMAND_TEXT_BYTES {
            return Err(AuthorityError::InvalidCommandText);
        }
        Ok(Self(value))
    }

    /// Borrow the admitted text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<CommandText> for String {
    fn from(value: CommandText) -> Self {
        value.0
    }
}

impl TryFrom<String> for CommandText {
    type Error = AuthorityError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// The grant a host confers on one participant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParticipantGrant {
    pub participant: ParticipantId,
    pub display_name: DisplayName,
    pub grant: Grant,
}

// ---------------------------------------------------------------------------
// Disclosure policy
// ---------------------------------------------------------------------------

/// Which session details a guest may see.
///
/// Secrets never leave the host under any policy: provider credentials, the
/// per-turn `decision_token`, environment blocks, and permission arguments are
/// not shareable wire fields at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disclosure {
    /// Assistant text, tool-call names, status and participants. No thinking,
    /// no tool arguments, no tool output, no workspace paths.
    Summary,
    /// Everything the host session's own client would see: thinking, tool
    /// arguments and outputs, and the workspace path.
    Full,
}

/// The closed set of commands a guest may be allowed to send. Anything outside
/// this set is not a wire value and is refused before evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestCommandKind {
    /// Start a new turn with a prompt.
    Prompt,
    /// Deliver text into the turn that is running now.
    Steer,
    /// Cancel a turn.
    Cancel,
}

/// Disclosure policy for one shared session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisclosurePolicy {
    /// Session detail visible to every participant regardless of grant.
    pub disclosure: Disclosure,
    /// Commands a `control` participant may send. `view` participants may send
    /// none, whatever this list holds. An empty list is a valid read-only share.
    #[serde(default)]
    pub allowed_commands: BTreeSet<GuestCommandKind>,
}

impl Default for DisclosurePolicy {
    fn default() -> Self {
        // A share starts read-only: nothing is allowed until the host opts in.
        Self {
            disclosure: Disclosure::Summary,
            allowed_commands: BTreeSet::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Host-authoritative topology
// ---------------------------------------------------------------------------

/// The fixed shape of a shared session.
///
/// Exactly one host owns the session and evaluates every frame. Guests address
/// the host only; the host never relays a guest frame to another guest as a
/// command, and no guest frame carries a session id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topology {
    /// The host daemon is the sole authority; guests speak only to it.
    HostAuthoritative,
}

// ---------------------------------------------------------------------------
// Wire frames
// ---------------------------------------------------------------------------

/// A command from a guest to the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum GuestCommand {
    /// Start a turn on the shared session.
    Prompt { text: CommandText },
    /// Steer the turn `turn` that is live on the shared session.
    Steer { turn: TurnRef, text: CommandText },
    /// Cancel the turn `turn` on the shared session.
    Cancel { turn: TurnRef },
}

impl GuestCommand {
    /// The allowlist kind of this command.
    #[must_use]
    pub fn kind(&self) -> GuestCommandKind {
        match self {
            GuestCommand::Prompt { .. } => GuestCommandKind::Prompt,
            GuestCommand::Steer { .. } => GuestCommandKind::Steer,
            GuestCommand::Cancel { .. } => GuestCommandKind::Cancel,
        }
    }
}

/// A frame a guest sends to the host. The `participant` is assigned by the
/// host at admission; the host evaluates the frame against that participant's
/// grant and the share's policy before acting on it.
///
/// `protocol` and `version` are strict markers: a frame with the wrong name or
/// an unknown version does not decode, so an old host and a new guest reject
/// each other at the wire boundary rather than misreading a frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestFrame {
    pub protocol: ProtocolName,
    pub version: ProtocolV1,
    /// The share this frame belongs to.
    pub share: ShareId,
    /// The sending participant.
    pub participant: ParticipantId,
    /// Exactly one command.
    pub command: GuestCommand,
}

/// The host's answer to a [`GuestFrame`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostAck {
    /// The host admitted the command. For an accepted prompt or steer the
    /// `turn` names the turn the text entered, so a guest can fence a later
    /// steer or cancel against exactly that turn.
    Accepted { turn: TurnRef },
    /// The host refused the command before it reached any session. `reason` is
    /// a fixed vocabulary; it never echoes guest text or host secrets.
    Refused { reason: Refusal },
}

/// Fixed refusal vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// `protocol` or `version` did not match.
    UnsupportedProtocol,
    /// The share does not exist or is closed.
    UnknownShare,
    /// The participant is not admitted to the share, or its grant was revoked.
    UnknownParticipant,
    /// The participant's grant does not cover this command.
    NotPermitted,
    /// The policy does not allow this command for any guest.
    CommandNotAllowed,
    /// No such turn is live on the shared session.
    NoActiveTurn,
    /// The frame or command was malformed.
    Malformed,
}

// ---------------------------------------------------------------------------
// Authority evaluation
// ---------------------------------------------------------------------------

/// A live turn on the shared session, as the host knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveTurn {
    pub turn: TurnRef,
    /// A turn accepts steering only while it is running.
    pub steerable: bool,
}

/// The host's authority table for one shared session.
///
/// The host builds this from its own records: the share it opened, the grants
/// it conferred, the policy it set and the turn it is running. Guests hold no
/// copy and cannot influence it except through frames it evaluates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authority {
    share: ShareId,
    policy: DisclosurePolicy,
    grants: Vec<ParticipantGrant>,
    live_turn: Option<LiveTurn>,
}

impl Authority {
    /// Build the authority table for one share. The grant list must name each
    /// participant at most once; a duplicate is a host bug and is refused.
    pub fn new(
        share: ShareId,
        policy: DisclosurePolicy,
        grants: impl IntoIterator<Item = ParticipantGrant>,
        live_turn: Option<LiveTurn>,
    ) -> Result<Self, AuthorityError> {
        let grants: Vec<ParticipantGrant> = grants.into_iter().collect();
        let mut seen = BTreeSet::new();
        for grant in &grants {
            if !seen.insert(grant.participant) {
                return Err(AuthorityError::DuplicateParticipant);
            }
        }
        Ok(Self {
            share,
            policy,
            grants,
            live_turn,
        })
    }

    /// The share this authority governs.
    #[must_use]
    pub fn share(&self) -> ShareId {
        self.share
    }

    /// The share's disclosure policy.
    #[must_use]
    pub fn policy(&self) -> &DisclosurePolicy {
        &self.policy
    }

    /// The grant conferred on `participant`, or `None` when it is not admitted.
    #[must_use]
    pub fn grant_of(&self, participant: ParticipantId) -> Option<Grant> {
        self.grants
            .iter()
            .find(|grant| grant.participant == participant)
            .map(|grant| grant.grant)
    }

    /// Replace the live turn. The host calls this when a turn starts or ends.
    pub fn set_live_turn(&mut self, live_turn: Option<LiveTurn>) {
        self.live_turn = live_turn;
    }

    /// Evaluate a guest frame exactly as the host must: protocol and version
    /// first, then the share, then the participant's grant, then the policy,
    /// then the turn. Every refusal names a fixed reason and nothing about the
    /// frame reaches a session unless this returns [`HostAck::Accepted`].
    ///
    /// The frame carries no session id, so a guest cannot address any session
    /// other than the one this authority governs. Protocol and version are
    /// checked again here even though the markers refuse to decode, so a frame
    /// built in process is held to the same gate as one read off the wire.
    #[must_use]
    pub fn evaluate(&self, frame: &GuestFrame) -> HostAck {
        let refuse = |reason| HostAck::Refused { reason };
        if frame.protocol != ProtocolName || frame.version != ProtocolV1 {
            return refuse(Refusal::UnsupportedProtocol);
        }
        if frame.share != self.share {
            return refuse(Refusal::UnknownShare);
        }
        let Some(grant) = self.grant_of(frame.participant) else {
            return refuse(Refusal::UnknownParticipant);
        };
        let kind = frame.command.kind();
        if !grant.includes(Grant::Control) {
            return refuse(Refusal::NotPermitted);
        }
        if !self.policy.allowed_commands.contains(&kind) {
            return refuse(Refusal::CommandNotAllowed);
        }
        match &frame.command {
            GuestCommand::Prompt { .. } => match self.live_turn {
                // A prompt needs an idle session; a busy one has a live turn.
                Some(_) => refuse(Refusal::NoActiveTurn),
                None => HostAck::Accepted {
                    turn: TurnRef(uuid::Uuid::nil()),
                },
            },
            GuestCommand::Steer { turn, .. } | GuestCommand::Cancel { turn } => {
                match self.live_turn {
                    Some(live) if live.turn == *turn && live.steerable => {
                        HostAck::Accepted { turn: *turn }
                    }
                    _ => refuse(Refusal::NoActiveTurn),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One admitted `control` participant, as the host confers it.
    fn control_grant(participant: u128) -> ParticipantGrant {
        ParticipantGrant {
            participant: ParticipantId::from_u128(participant),
            display_name: DisplayName::new("operator").expect("valid display name"),
            grant: Grant::Control,
        }
    }

    /// An authority over one share with every guest command allowed and no
    /// live turn, admitting one `control` and one `view` participant.
    fn host() -> Authority {
        let policy = DisclosurePolicy {
            allowed_commands: BTreeSet::from([
                GuestCommandKind::Prompt,
                GuestCommandKind::Steer,
                GuestCommandKind::Cancel,
            ]),
            ..DisclosurePolicy::default()
        };
        let viewer = ParticipantGrant {
            participant: ParticipantId::from_u128(8),
            display_name: DisplayName::new("viewer").expect("valid display name"),
            grant: Grant::View,
        };
        Authority::new(
            ShareId::from_u128(1),
            policy,
            [control_grant(7), viewer],
            None,
        )
        .expect("participants are unique")
    }

    #[test]
    fn grant_of_returns_admitted_grant_and_none_for_unadmitted() {
        let host = host();
        assert_eq!(
            host.grant_of(ParticipantId::from_u128(7)),
            Some(Grant::Control)
        );
        assert_eq!(
            host.grant_of(ParticipantId::from_u128(8)),
            Some(Grant::View)
        );
        assert_eq!(host.grant_of(ParticipantId::from_u128(0xdead)), None);
    }

    #[test]
    fn set_live_turn_changes_what_evaluate_answers_for_a_turn_bound_frame() {
        let mut host = host();
        let turn = TurnRef::from_u128(42);
        let frame = GuestFrame {
            protocol: ProtocolName,
            version: ProtocolV1,
            share: host.share(),
            participant: ParticipantId::from_u128(7),
            command: GuestCommand::Steer {
                turn,
                text: CommandText::new("hold course").expect("valid command text"),
            },
        };

        // With no live turn the steer cannot land.
        let idle = host.evaluate(&frame);
        assert_eq!(
            idle,
            HostAck::Refused {
                reason: Refusal::NoActiveTurn
            }
        );

        // Once that turn is live and steerable, the same frame is accepted.
        host.set_live_turn(Some(LiveTurn {
            turn,
            steerable: true,
        }));
        let live = host.evaluate(&frame);
        assert_eq!(live, HostAck::Accepted { turn });
        assert_ne!(live, idle);

        // When the turn ends, the frame is refused as before.
        host.set_live_turn(None);
        assert_eq!(host.evaluate(&frame), idle);
    }
}
