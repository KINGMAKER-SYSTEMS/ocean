//! Device actions: one guarded path from a room agent, from a chat of the owner,
//! or from the owner's own route, to a named device.
//!
//! A device is a machine with its own dedicated, restricted ssh key. On the
//! device that key is pinned in `authorized_keys` to a forced-command gate that
//! allows only that device's fixed commands, so this side never sends a
//! free-form shell: every attempt becomes one fixed argv built from a declared
//! action and validated arguments. Before the first action, and daily, Ocean
//! checks that the device does hold the key to a gate.
//!
//! The registry is `devices.toml` in the Ocean config dir. A grant is
//! `device:<device>:<action>` and travels on the ordinary room capability
//! grant lane: off by default, listed by the room preview, and re-checked on
//! every call against the live binding. A chat (`chat.rs`) needs none. The device
//! is told the package name of the bound agent, or `owner`; the model cannot name
//! a requester. Of what the device answers, only the fields that the action
//! declares are passed on.
//!
//! Before an action that writes, a person is asked, in every approval mode, and
//! the limits in `uses.rs` are the same for everybody who asks.
//!
//! Every attempt, allowed or refused, appends to an append-only
//! `device-actions.jsonl` under the Ocean state dir, and an agent's attempt
//! also to the room transcript. A device command failure is reported once and
//! never retried: the command may have taken effect, and a second run could
//! double a write.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use axum::{
    body::Bytes,
    extract::{Path as UrlPath, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Local, Utc};
use ocean_core::{RoomMessageKind, RoomParticipantKind, SessionId};
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::room_agent_authority::{ApiError, MapOnly, RoomAgentAdmission};
use crate::AppState;

use super::{
    registry::{ArgError, Device, DeviceActionSpec, DeviceRegistry, DEVICE_GRANT_PREFIX},
    ssh::Ssh,
    uses::{Counter, OpenSince, Ran, Running},
};

/// The one reserved tool name. Ambient providers can never claim it.
pub(crate) const DEVICE_ACTION_TOOL: &str = "device_action";
/// Append-only attempt ledger inside the Ocean state dir.
pub(crate) const LEDGER_FILE: &str = "device-actions.jsonl";
/// The requester of an action that the owner runs, or a chat of theirs.
const OWNER: &str = "owner";
/// Found in the fixed `PATH` that `Ssh` sets.
pub(crate) const SSH: &str = "ssh";
/// Summary ceiling, including JSON quotes, commas and field names: at most
/// 16 * (64 slug bytes + 2 quotes + 1 comma) + 64 fixed bytes. Slugs need
/// no JSON escaping. Argument values are never inspected or copied.
const MAX_AUDIT_ARGS_BYTES: usize = 16 * 67 + 64;
const MAX_AUDIT_NAMES: usize = 16;
/// Upper bound of the reason the model gives.
const MAX_REASON_CHARS: usize = 500;
/// The `status` of a reservation row: written before the action is sent so a
/// concurrent attempt in another room sees the cap already spent.
const RESERVATION_STATUS: &str = "reserved";

fn is_slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// The one label a room line and a ledger row may hold for a `device` or
/// `action` the model supplied that is not a registry-shaped slug. The model's
/// own text is never copied into a durable audit row: a refused call must not
/// become a way to post arbitrary prose into the room, on a scheduled turn
/// that has no room-posting tool as much as on any other.
pub(crate) const UNKNOWN_LABEL: &str = "unknown";

/// A `device` or `action` label as the model supplied it, reduced to a value
/// that is safe to persist before anything is authorized: a registry-shaped
/// slug is kept as is (the registry then decides whether it is declared);
/// anything else, long text, control characters, newlines or prose, becomes
/// the fixed [`UNKNOWN_LABEL`] and the call is refused as `invalid_target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Label {
    Slug(String),
    Unknown,
}

impl Label {
    fn parse(supplied: &str) -> Self {
        if is_slug(supplied) {
            Self::Slug(supplied.to_string())
        } else {
            Self::Unknown
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Slug(slug) => slug,
            Self::Unknown => UNKNOWN_LABEL,
        }
    }
}

/// Fixed-shape, value-free audit payload, constructed before any decision.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct AuditArgs {
    kind: &'static str,
    names: Vec<String>,
    /// Some top-level names (or a non-object input) were not represented.
    omitted: bool,
}

impl AuditArgs {
    fn summarize(args: &Value) -> Self {
        let kind = match args {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        let mut summary = Self {
            kind,
            names: Vec::new(),
            omitted: !args.is_object(),
        };
        if let Value::Object(map) = args {
            summary.omitted = map.len() > MAX_AUDIT_NAMES;
            // Inspect only bounded top-level keys, never their values. Check
            // byte length before scanning a name; do not truncate invalid names.
            for name in map.keys().take(MAX_AUDIT_NAMES) {
                if is_slug(name) {
                    summary.names.push(name.clone());
                } else {
                    summary.omitted = true;
                }
            }
        }
        summary
    }

    fn json(&self) -> Value {
        let value = json!(self);
        debug_assert!(value.to_string().len() <= MAX_AUDIT_ARGS_BYTES);
        value
    }
}

/// One attempt: what the ledger and the room line record.
#[derive(Debug, Clone)]
pub(crate) struct DeviceActionRecord {
    /// Opaque id shared by this attempt's `reserved` row and its settled row,
    /// so the two rows of one run are read back as one unit of usage.
    pub(crate) attempt_id: String,
    /// The agent's member id, or `owner`.
    pub(crate) requester: String,
    /// Absent when a chat or the owner asked.
    pub(crate) room: Option<String>,
    pub(crate) chat: Option<SessionId>,
    pub(crate) device: String,
    pub(crate) action: String,
    pub(crate) args: AuditArgs,
    pub(crate) reason: String,
    /// The fixed code of the [`Outcome`].
    pub(crate) result: String,
    /// `ok`, `failed`, or `refused`, which means that nothing ran.
    pub(crate) status: String,
    pub(crate) duration_ms: u64,
}

impl DeviceActionRecord {
    /// The grant this attempt named, built from the checked labels only.
    fn grant(&self) -> String {
        format!("{DEVICE_GRANT_PREFIX}{}:{}", self.device, self.action)
    }

    fn line(&self) -> Value {
        let mut line = json!({
            "ts": Utc::now().to_rfc3339(),
            "attempt_id": self.attempt_id,
            "requester": self.requester,
            "room": self.room,
            "device": self.device,
            "action": self.action,
            "grant": self.grant(),
            "args": self.args.json(),
            "reason": if matches!(self.status.as_str(), "ok" | "failed") {
                self.reason.as_str()
            } else { "" },
            "result": self.result,
            "status": self.status,
            "duration_ms": self.duration_ms,
        });
        if let Some(chat) = self.chat {
            line["chat"] = json!(chat);
        }
        line
    }

    /// Value-free summary only: neither argv, reason nor device output is
    /// durable room content, even for successful attempts.
    fn room_line(&self) -> String {
        format!(
            "device action {} {} {} ({}) {}: {}",
            self.device,
            self.action,
            self.status,
            self.requester,
            self.result,
            self.args.json()
        )
    }
}

/// Every append to the ledger, from any room, goes through this one lock so a
/// complete JSONL record is the only thing another writer or reader ever sees.
/// It is held for one whole append: the write, and the flush to stable storage
/// that follows it.
static LEDGER_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Append one attempt to the ledger, whole, in order and on stable storage.
/// Returns `Err` when the record could not be written or could not be made
/// durable; [`reserve`] turns that into a refusal before the action reaches the
/// device, and every other caller treats the outcome already decided as final
/// and logs the miss. The record and its newline are one buffer under one
/// lock, written with one `write_all`, so two concurrent attempts can never
/// interleave into a line that no reader can parse. `sync_all` then forces the
/// appended bytes to the device, and when this append created the ledger its
/// parent directory is synced too, so a host that loses power right after ssh
/// performs the action still reboots into a ledger that shows the cap spent.
/// A sync failure is reported: an unconfirmed reservation is no reservation.
fn append_ledger(path: &Path, record: &DeviceActionRecord) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut line = record.line().to_string().into_bytes();
    line.push(b'\n');
    let _serialized = LEDGER_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let created = !path.exists();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(&line)?;
    ledger_sync_fault("file")?;
    file.sync_all()?;
    if created {
        sync_parent_directory(parent)?;
    }
    Ok(())
}

/// Flush a directory entry to stable storage. On Unix, opening the directory
/// read-only and calling `sync_all` makes the new ledger's name durable; on
/// platforms without that guarantee the entry is already as durable as the
/// platform makes it.
#[cfg(unix)]
pub(super) fn sync_parent_directory(directory: &Path) -> std::io::Result<()> {
    ledger_sync_fault("directory")?;
    std::fs::File::open(directory)?.sync_all()
}

#[cfg(not(unix))]
pub(super) fn sync_parent_directory(_directory: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
thread_local! {
    static LEDGER_SYNC_FAULT: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

/// Test-only fault injection for the file and directory durability barriers.
#[cfg(test)]
pub(super) fn ledger_sync_fault(barrier: &'static str) -> std::io::Result<()> {
    let armed = LEDGER_SYNC_FAULT.with(|fault| fault.get().is_some_and(|armed| armed == barrier));
    if armed {
        LEDGER_SYNC_FAULT.with(|fault| fault.set(None));
        return Err(std::io::Error::other(format!(
            "injected {barrier} sync failure"
        )));
    }
    Ok(())
}

#[cfg(not(test))]
pub(super) fn ledger_sync_fault(_barrier: &'static str) -> std::io::Result<()> {
    Ok(())
}

/// Count one use and write its reservation, both durably. If the ledger cannot
/// take the row, nothing is sent and the use is given back.
fn reserve(
    state_dir: &Path,
    action: &DeviceActionSpec,
    record: &DeviceActionRecord,
    shown: &[OpenSince],
) -> Result<Running, &'static str> {
    let running = Counter::of(state_dir, action).reserve(action, shown)?;
    // The reservation claims the use now. It is never shown in the room.
    let mut reservation = record.clone();
    reservation.result = "reserved".into();
    reservation.status = RESERVATION_STATUS.into();
    if let Err(error) = append_ledger(&state_dir.join(LEDGER_FILE), &reservation) {
        tracing::warn!(%error, "the device action ledger cannot be written");
        settle(&running, Ran::No);
        return Err("ledger_unwritable");
    }
    Ok(running)
}

/// Never changes the outcome already decided.
fn settle(running: &Running, ran: Ran) {
    if let Err(error) = running.settle(ran) {
        tracing::warn!(%error, "the end of a device action was not saved with its uses");
    }
}

// ---------------------------------------------------------------------------
// Decision
// ---------------------------------------------------------------------------

/// What became of an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Allowed,
    DeviceFailed,
    /// A reading action was sent, but its end was not seen.
    Interrupted,
    /// A writing action was sent, but its end was not seen: the time limit
    /// passed, the connection broke, or the turn was stopped.
    NotKnown,
    /// There was no connection to send the action over, for this reason.
    CouldNotConnect(&'static str),
    /// Nothing ran, for this reason.
    Refused(&'static str),
}

impl Outcome {
    /// Fixed codes. These are the only strings a `result` ever holds.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::DeviceFailed => "device_failed",
            Self::Interrupted => "interrupted",
            Self::NotKnown => "not_known_whether_it_ran",
            Self::CouldNotConnect(_) => "could_not_connect",
            Self::Refused(code) => code,
        }
    }

    fn status(self) -> &'static str {
        match self {
            Self::Allowed => "ok",
            Self::DeviceFailed | Self::Interrupted | Self::NotKnown => "failed",
            Self::CouldNotConnect(_) | Self::Refused(_) => "refused",
        }
    }

    fn ran(self) -> Ran {
        match self {
            Self::Allowed | Self::DeviceFailed | Self::Interrupted => Ran::Yes,
            Self::NotKnown => Ran::Unknown,
            Self::CouldNotConnect(_) | Self::Refused(_) => Ran::No,
        }
    }

    /// Why nothing ran, and what to do about it.
    fn advice(self) -> &'static str {
        match self {
            Self::CouldNotConnect("wrong_host_key") => {
                "the machine that answered does not have the agreed host key, so Ocean did not \
                 log in. Nothing ran. Tell the person; do not retry."
            }
            Self::CouldNotConnect("key_refused") => {
                "the machine did not accept this device's key. Nothing ran. Tell the person; \
                 do not retry. If it joined through /connect and this computer has a new \
                 Tailscale address, they have to connect the machine again."
            }
            Self::CouldNotConnect("connection_lost") => {
                "the connection broke, or 30 seconds passed, while Ocean checked that this \
                 device's key is limited. The action was not sent; try again later."
            }
            Self::CouldNotConnect(_) => {
                "the machine did not answer. Nothing ran. It may be off or out of reach; \
                 try again later."
            }
            Self::Refused("device_grant_required") => {
                "this room has not granted that device action. Ask the room operator for the grant."
            }
            Self::Refused("device_action_unknown") => {
                "devices.toml declares no such device or action. Nothing ran."
            }
            Self::Refused("owner_reads_only") => {
                "only an action that reads can run without a room. Nothing ran."
            }
            Self::Refused("package_name_not_allowed") => {
                "a device cannot be told this agent's package name: it may hold only letters, \
                 digits, `.`, `-` and `_`, and may not be `owner`. Nothing ran. Tell the person; \
                 do not retry."
            }
            Self::Refused("reason_required") => {
                "`reason` is required for this action: state why, in one or two sentences."
            }
            Self::Refused("reason_too_long") => "`reason` is too long: shorten it.",
            Self::Refused("invalid_reason") => {
                "`reason` must not contain line breaks or other control characters."
            }
            Self::Refused("daily_cap_reached") => {
                "this action has used its daily cap. It resets at 00:00 UTC; do not retry."
            }
            Self::Refused("cooldown_active") => {
                "this action was used a short while ago and is cooling down. Do not retry yet."
            }
            Self::Refused("already_running") => {
                "this change is running on the device right now, so it was not started a \
                 second time. Do not retry; wait for the one that runs."
            }
            Self::Refused("earlier_run_unknown") => {
                "an earlier run of this action was cut off after the person was asked about \
                 this one. Nothing ran. Call it again, and the person sees that before they \
                 answer."
            }
            Self::Refused("not_asked") => {
                "no person was asked about this change, so nothing ran. Call it again."
            }
            Self::Refused("ledger_unreadable") => {
                "the counts of this device action could not be read, so the daily cap and \
                 cooldown cannot be checked. Nothing ran. Tell the operator; do not retry."
            }
            Self::Refused("ledger_unwritable") => {
                "the device action ledger could not be written to stable storage, so this \
                 attempt could not be counted. Nothing ran. Tell the operator; do not retry."
            }
            Self::Refused("authority_changed") => {
                "what this turn may do was changed or ended, so nothing ran. Stop and report."
            }
            Self::Refused("invalid_target") => {
                "`device` and `action` must be registry names from the granted list. Nothing ran."
            }
            Self::Refused("invalid_argument") => {
                "an argument failed its rule. Check the granted list; nothing ran."
            }
            Self::Refused("machine_not_limited") => {
                "the machine did not clearly refuse a harmless command that no action allows, \
                 so this device's key may open more than the agreed actions. The action did not \
                 run. Tell the person; do not retry."
            }
            Self::Refused(
                "key_missing" | "key_not_a_file" | "key_not_yours" | "key_open_to_others",
            ) => {
                "this device's key file must exist, belong to the account that runs Ocean, and \
                 be readable by nobody else. Nothing ran. Tell the person; do not retry."
            }
            Self::Refused("known_hosts_unusable" | "ssh_not_started") => {
                "Ocean could not start ssh on its own computer; its log says why. Nothing ran. \
                 Tell the person; do not retry."
            }
            Self::Refused("devices_need_unix") => {
                "device actions work only when Ocean runs on macOS or Linux. Nothing ran."
            }
            _ => "the device action did not run",
        }
    }

    /// The tool error when nothing ran: the fixed code plus what to do about it.
    fn refusal(self) -> String {
        match self {
            Self::CouldNotConnect(reason) => {
                format!("{} ({reason}): {}", self.as_str(), self.advice())
            }
            _ => format!("{}: {}", self.as_str(), self.advice()),
        }
    }
}

/// Who asks for an action.
pub(super) enum Caller {
    Room(Arc<RoomAgentAdmission>),
    /// A chat of the owner, for as long as `cancel` lets its turn run. It may
    /// use every action: only the owner can put one into `devices.toml`.
    Chat {
        session_id: SessionId,
        cancel: CancellationToken,
    },
    /// The person who runs this Ocean, through [`owner_action`].
    Owner,
}

/// Everything one caller's device actions are bound to.
pub(super) struct DeviceToolBinding {
    pub(super) state: AppState,
    pub(super) caller: Caller,
    /// The device registry as it stood at admission: machines, keys and argv
    /// stay fixed for the turn, so an operator edit mid-turn cannot change
    /// what a running turn sends. The next turn reads the edit.
    pub(super) registry: Arc<DeviceRegistry>,
    /// The actions that the tool offers: the device grants the binding held
    /// when the turn was admitted, or what a chat is told about. Every call
    /// checks again what the caller may do.
    pub(super) grants: Vec<String>,
    pub(super) state_dir: Option<PathBuf>,
    pub(super) ssh_program: PathBuf,
}

/// One call as the model wrote it.
struct Call<'a> {
    device: Label,
    action: Label,
    args: &'a Value,
    reason: &'a str,
}

impl<'a> Call<'a> {
    fn new(device: &str, action: &str, args: &'a Value, reason: &'a str) -> Self {
        Self {
            device: Label::parse(device),
            action: Label::parse(action),
            args,
            reason: reason.trim(),
        }
    }

    fn of_tool(input: &'a Value) -> Self {
        let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default();
        let args = input.get("args").unwrap_or(&Value::Null);
        Self::new(text("device"), text("action"), args, text("reason"))
    }
}

/// A call that may run as far as the caller, the registry and the arguments go.
struct Prepared<'a> {
    device: &'a Device,
    action: &'a DeviceActionSpec,
    argv: Vec<String>,
}

impl DeviceToolBinding {
    /// Check once more what the caller may do now. A room agent needs its live
    /// binding, unchanged since admission, with this grant. A chat needs the
    /// action to stand in `devices.toml` as it did when the turn began. Both
    /// share the lifetime of their turn, so a cancelled turn holds no device
    /// authority. The owner's key was checked by the route.
    fn authorize(&self, grant: &str) -> Result<(), Outcome> {
        let changed = Outcome::Refused("authority_changed");
        let admission = match &self.caller {
            Caller::Owner => return Ok(()),
            Caller::Chat { cancel, .. } => {
                let stands = DeviceRegistry::of(&self.state)
                    .is_ok_and(|now| now.agrees_with(&self.registry, grant));
                return if stands && !cancel.is_cancelled() {
                    Ok(())
                } else {
                    Err(changed)
                };
            }
            Caller::Room(admission) => admission,
        };
        if admission.operation_cancel.is_cancelled() {
            return Err(changed);
        }
        if !self.grants.iter().any(|held| held == grant) {
            return Err(Outcome::Refused("device_grant_required"));
        }
        let (room, member, generation) = (
            &admission.room,
            &admission.agent_member_id,
            admission.generation,
        );
        let digest = admission.package.definition_digest.as_str();
        let current = self
            .state
            .rooms
            .read(|store| {
                // Checked again under the store guard: a cancel that landed while
                // this call waited for the room-store mutex must not slip through
                // to a binding that still reads as current.
                if admission.operation_cancel.is_cancelled() {
                    return None;
                }
                crate::room_agent_authority::current_binding_on(store, room, member, generation)
                    .ok()
                    .flatten()
                    .filter(|binding| binding.agent_definition_digest == digest)
            })
            .ok_or(changed)?;
        if !current
            .effective_capabilities()
            .iter()
            .any(|held| held == grant)
        {
            return Err(Outcome::Refused("device_grant_required"));
        }
        Ok(())
    }

    /// Everything about a call that can be decided without its machine and its
    /// counts, in a fixed order: the caller, the action, the reason, the
    /// arguments. The question to a person and the run both begin here.
    fn prepare(&self, call: &Call<'_>) -> Result<Prepared<'_>, Outcome> {
        let (Label::Slug(device), Label::Slug(action)) = (&call.device, &call.action) else {
            return Err(Outcome::Refused("invalid_target"));
        };
        self.authorize(&format!("{DEVICE_GRANT_PREFIX}{device}:{action}"))?;
        let (requester, undeclared) = match &self.caller {
            Caller::Room(admission) if admission.package.package_id == OWNER => {
                return Err(Outcome::Refused("package_name_not_allowed"));
            }
            Caller::Room(admission) => (
                admission.package.package_id.as_str(),
                Outcome::Refused("device_grant_required"),
            ),
            Caller::Chat { .. } | Caller::Owner => {
                (OWNER, Outcome::Refused("device_action_unknown"))
            }
        };
        let device = self.registry.device(device).ok_or(undeclared)?;
        let action = device.action(action).ok_or(undeclared)?;
        if action.writes() && matches!(self.caller, Caller::Owner) {
            return Err(Outcome::Refused("owner_reads_only"));
        }
        if call.reason.chars().count() > MAX_REASON_CHARS {
            return Err(Outcome::Refused("reason_too_long"));
        }
        let supplied_reason = (!call.reason.is_empty()).then_some(call.reason);
        action.validate_reason(supplied_reason).map_err(|_| {
            Outcome::Refused(if supplied_reason.is_none() {
                "reason_required"
            } else {
                "invalid_reason"
            })
        })?;
        Ok(Prepared {
            device,
            action,
            argv: build_argv(action, call.args, requester)?,
        })
    }

    /// What a person has to be asked about this call, and the cut-off change
    /// that the question mentions. `None` for a call that reads, and for one
    /// that can never run: [`Self::attempt`] then answers it. The error is a
    /// change that the limits forbid now, so nobody is asked about it.
    fn question(&self, call: &Call<'_>) -> Result<Option<(Value, OpenSince)>, String> {
        let Ok(Prepared { device, action, .. }) = self.prepare(call) else {
            return Ok(None);
        };
        let Some(state_dir) = self.state_dir.as_deref().filter(|_| action.writes()) else {
            return Ok(None);
        };
        let uses = match Counter::of(state_dir, action).check(action) {
            Ok(uses) => uses,
            Err(code) => {
                let refused = Outcome::Refused(code);
                self.begin(call).settle(refused);
                return Err(refused.refusal());
            }
        };
        let mut question = json!({
            "machine": device.id,
            "action": action.action(),
            "limit": format!(
                "{} of {} used today",
                uses.used,
                action.daily_cap().unwrap_or_default()
            ),
        });
        for (name, value) in call.args.as_object().into_iter().flatten() {
            question[format!("argument {name}")] = value.clone();
        }
        if !call.reason.is_empty() {
            question["reason"] = json!(call.reason);
        }
        if let Some(open) = uses.open_since {
            question["earlier_run"] = json!(earlier_run(action.action(), open));
        }
        Ok(Some((question, uses.open_since)))
    }

    /// The record of an attempt that begins now.
    ///
    /// The `device` and `action` labels are a slug or the fixed `unknown`
    /// placeholder, so whatever the model wrote can only reach the ledger and
    /// the room as a registry-shaped name or that placeholder.
    fn begin(&self, call: &Call<'_>) -> AttemptGuard<'_> {
        let (requester, room, chat) = match &self.caller {
            Caller::Room(admission) => (
                admission.agent_member_id.clone(),
                Some(admission.room.as_str().to_string()),
                None,
            ),
            Caller::Chat { session_id, .. } => (OWNER.to_string(), None, Some(*session_id)),
            Caller::Owner => (OWNER.to_string(), None, None),
        };
        AttemptGuard {
            binding: self,
            record: DeviceActionRecord {
                attempt_id: uuid::Uuid::new_v4().to_string(),
                requester,
                room,
                chat,
                device: call.device.as_str().to_string(),
                action: call.action.as_str().to_string(),
                args: AuditArgs::summarize(call.args),
                reason: String::new(),
                result: String::new(),
                status: String::new(),
                duration_ms: 0,
            },
            started: Instant::now(),
            reservation: None,
            if_dropped: Some(Outcome::Refused("interrupted")),
        }
    }

    /// Decide and run one attempt, and record it exactly once. `Ok` is the
    /// answer of an action that was sent to its device; `Err` says why nothing
    /// ran. `shown` is what the questions about this call said about a cut-off
    /// change; it is empty when nobody was asked.
    async fn attempt(&self, call: &Call<'_>, shown: &[OpenSince]) -> Result<Value, Outcome> {
        let mut guard = self.begin(call);
        let (outcome, answer) = match do_run(&mut guard, call, shown).await {
            Ok((outcome, answer)) => (outcome, Ok(answer)),
            Err(outcome) => (outcome, Err(outcome)),
        };
        guard.settle(outcome);
        answer
    }

    /// Ledger first, then the room line, then the wake. All best-effort: the
    /// decision was already made, and a closed room must not turn it into an
    /// error. The wake is published only after `Rooms::write` has returned, so
    /// the allocating transaction has committed and the store guard is released.
    fn record(&self, record: &DeviceActionRecord) {
        if let Some(state_dir) = &self.state_dir {
            if let Err(error) = append_ledger(&state_dir.join(LEDGER_FILE), record) {
                tracing::warn!(%error, "a device action is missing in the ledger");
            }
        }
        let Caller::Room(admission) = &self.caller else {
            return;
        };
        let line = record.room_line();
        let room = &admission.room;
        let committed = self
            .state
            .rooms
            .write(|store| {
                store.append_message_threaded(
                    room,
                    "system",
                    RoomParticipantKind::System,
                    RoomMessageKind::System,
                    &line,
                    Utc::now(),
                    None,
                    None,
                )
            })
            .ok();
        if let Some(message) = committed {
            crate::persistent_rooms::publish_room_wake(&self.state, room, &message);
        }
    }
}

/// Owns one live attempt's record and settles it exactly once. If the future is
/// dropped before that (operator cancel, a shorter tool timeout), the attempt
/// still leaves a room line and a ledger row, because the command may have run.
struct AttemptGuard<'a> {
    binding: &'a DeviceToolBinding,
    record: DeviceActionRecord,
    /// When the attempt began: every settled or interrupted row reports the
    /// time the attempt took, ssh included.
    started: Instant,
    /// Held through settlement, also in `Drop`.
    reservation: Option<Running>,
    /// What became of the attempt if it is dropped now. `None` once settled.
    if_dropped: Option<Outcome>,
}

impl AttemptGuard<'_> {
    fn settle(&mut self, outcome: Outcome) {
        self.if_dropped = None;
        self.record.duration_ms = self.started.elapsed().as_millis() as u64;
        self.record.result = outcome.as_str().to_string();
        self.record.status = outcome.status().to_string();
        if let Some(running) = &self.reservation {
            settle(running, outcome.ran());
        }
        self.binding.record(&self.record);
    }
}

impl Drop for AttemptGuard<'_> {
    fn drop(&mut self) {
        if let Some(outcome) = self.if_dropped {
            self.settle(outcome);
        }
    }
}

struct DeviceActionTool {
    binding: DeviceToolBinding,
    description: String,
    /// The changes that a person was asked about and that have not run, with the
    /// cut-off change each question mentioned.
    asked: Mutex<HashMap<String, Vec<OpenSince>>>,
}

impl DeviceActionTool {
    /// The questions about one call, by all of its input. One that a person denied
    /// stays, because nobody says so here. It can only add a condition, and
    /// [`Self::execute`] drops it once that has refused a call.
    fn asked_about<T>(&self, input: &Value, with: impl FnOnce(&mut Vec<OpenSince>) -> T) -> T {
        let mut asked = self
            .asked
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        with(asked.entry(input.to_string()).or_default())
    }
}

#[async_trait]
impl AgentTool for DeviceActionTool {
    fn name(&self) -> &str {
        DEVICE_ACTION_TOOL
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "device": { "type": "string", "description": "Registry name of the device (from the granted list)." },
                "action": { "type": "string", "description": "Registry name of the action (from the granted list)." },
                "args": {
                    "type": "object",
                    "description": "Named string arguments the action declares; see the granted list for each action's arguments."
                },
                "reason": {
                    "type": "string",
                    "maxLength": MAX_REASON_CHARS,
                    "description": "Why you are running this action, in one or two sentences on one line."
                }
            },
            "required": ["device", "action"],
            "additionalProperties": false
        })
    }

    /// A change asks a person in every approval mode, "always allow" included.
    /// A read runs freely, so `requires_permission` stays false.
    fn explicit_permission_preview(&self, input: &Value) -> Result<Option<Value>, String> {
        let question = self.binding.question(&Call::of_tool(input));
        self.asked_about(input, |asked| match &question {
            Ok(Some((_, shown))) => asked.push(*shown),
            _ => asked.clear(),
        });
        Ok(question?.map(|(question, _)| question))
    }

    fn writes_files(&self) -> bool {
        false
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let shown = self.asked_about(&args, |asked| {
            let shown = asked.clone();
            asked.pop();
            shown
        });
        let answer = self.binding.attempt(&Call::of_tool(&args), &shown).await;
        if answer == Err(Outcome::Refused("earlier_run_unknown")) {
            // So the yes to the next question counts by itself.
            self.asked_about(&args, Vec::clear);
        }
        answer
            .map(|answer| AgentToolResult::text(answer.to_string()))
            .map_err(Outcome::refusal)
    }
}

/// Build the one device tool for an admitted room turn, or `None` when the
/// admission holds no device grant the registry declares. The room turn
/// attaches it beside `room_post_update` / `room_ask` through the opaque
/// `AdmittedRoomTurnTools` handle, so it is offered only when the binding
/// holds at least one device grant and is suppressed by `without_tools()`.
pub(crate) fn admitted_device_tool(
    state: AppState,
    admission: &RoomAgentAdmission,
) -> Option<SharedTool> {
    device_tool(
        ROOM_INTRODUCTION,
        DeviceToolBinding {
            state,
            caller: Caller::Room(Arc::new(admission.clone())),
            registry: admission.device_registry.clone(),
            grants: admission.device_action_grants.clone(),
            state_dir: ocean_providers::default_state_dir(),
            ssh_program: SSH.into(),
        },
    )
}

/// Build the one device tool, or `None` when the binding holds no grant the
/// registry declares.
pub(super) fn device_tool(introduction: &str, binding: DeviceToolBinding) -> Option<SharedTool> {
    let granted: Vec<_> = binding
        .grants
        .iter()
        .filter_map(|grant| binding.registry.action_for_grant(grant))
        .collect();
    let description = describe(introduction, &granted);
    (!granted.is_empty()).then(|| {
        Arc::new(DeviceActionTool {
            binding,
            description,
            asked: Mutex::default(),
        }) as SharedTool
    })
}

/// The optional body of [`owner_action`].
#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OwnerRequest {
    args: Value,
    reason: String,
}

/// `POST /v1/devices/{device}/actions/{action}`: the owner runs a reading
/// action without a room, to find out whether Ocean can use the machine.
pub(crate) async fn owner_action(
    State(state): State<AppState>,
    UrlPath((device, action)): UrlPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    let ssh = SSH.into();
    owner_action_with(
        state,
        &device,
        &action,
        &headers,
        &body,
        ocean_providers::default_state_dir(),
        ssh,
    )
    .await
}

async fn owner_action_with(
    state: AppState,
    device: &str,
    action: &str,
    headers: &HeaderMap,
    body: &[u8],
    state_dir: Option<PathBuf>,
    ssh_program: PathBuf,
) -> (StatusCode, Json<Value>) {
    if let Err(error) = crate::room_agent_authority::operator(&state, headers) {
        return error.response();
    }
    let body: &[u8] = if body.trim_ascii().is_empty() {
        b"{}"
    } else {
        body
    };
    let Ok(request) = serde_json::from_slice::<MapOnly<OwnerRequest>>(body) else {
        return ApiError::bad_request("invalid_device_action_body").response();
    };
    let request = request.into_inner();
    let refused = |status, error: &str, reason: Option<&str>, message: &str| {
        let answer = json!({"ok": false, "error": error, "reason": reason, "message": message});
        (status, Json(answer))
    };
    let registry = match DeviceRegistry::of(&state) {
        Ok(registry) => Arc::new(registry),
        Err(error) => {
            let message = error.to_string();
            return refused(StatusCode::CONFLICT, "devices_file_refused", None, &message);
        }
    };
    let binding = DeviceToolBinding {
        state,
        caller: Caller::Owner,
        registry,
        grants: Vec::new(),
        state_dir,
        ssh_program,
    };
    let answer = binding
        .attempt(
            &Call::new(device, action, &request.args, &request.reason),
            &[],
        )
        .await;
    match answer {
        Ok(mut answer) => {
            answer["ok"] = json!(answer["status"] == "ok");
            (StatusCode::OK, Json(answer))
        }
        Err(outcome) => {
            let (status, reason) = match outcome {
                Outcome::Refused("device_action_unknown" | "invalid_target") => {
                    (StatusCode::NOT_FOUND, None)
                }
                Outcome::CouldNotConnect(reason) => (StatusCode::CONFLICT, Some(reason)),
                _ => (StatusCode::CONFLICT, None),
            };
            refused(status, outcome.as_str(), reason, outcome.advice())
        }
    }
}

/// Decide and run one attempt in a fixed order, so that no action reaches the
/// device before every refusal has had its chance:
///
/// 1. the call is one that this caller may make ([`DeviceToolBinding::prepare`]);
/// 2. a person was asked about it, if it writes;
/// 3. the device shows that it holds Ocean's key to the agreed actions. This
///    may take a while and runs no action, so nothing is counted yet;
/// 4. the day's cap, the cooldown and what the person was told about a cut-off
///    change still hold, and the use is counted and written durably. It counts
///    as running until the attempt has been recorded;
/// 5. the authority is re-checked immediately before the side effect.
///
/// A device command failure is reported once; it is never retried.
async fn do_run(
    guard: &mut AttemptGuard<'_>,
    call: &Call<'_>,
    shown: &[OpenSince],
) -> Result<(Outcome, Value), Outcome> {
    let binding = guard.binding;
    let Prepared {
        device,
        action,
        argv,
    } = binding.prepare(call)?;
    let state_dir = binding
        .state_dir
        .as_deref()
        .ok_or(Outcome::Refused("ledger_unwritable"))?;
    if action.writes() && shown.is_empty() {
        return Err(Outcome::Refused("not_asked"));
    }
    let ssh = Ssh {
        program: &binding.ssh_program,
        state_dir,
        device,
    };
    ssh.check_limits().await?;
    guard.reservation =
        Some(reserve(state_dir, action, &guard.record, shown).map_err(Outcome::Refused)?);
    // A grant that was taken away during the check must not slip through.
    binding.authorize(&guard.record.grant())?;
    // Attach validated reason only when dispatching, never to a reservation.
    guard.record.reason = call.reason.to_string();
    let unseen = if action.writes() {
        Outcome::NotKnown
    } else {
        Outcome::Interrupted
    };
    guard.if_dropped = Some(unseen);
    let (exit_code, stdout) = ssh.run(&argv).await?;
    let outcome = match exit_code {
        Some(0) => Outcome::Allowed,
        Some(_) => Outcome::DeviceFailed,
        None => unseen,
    };
    if exit_code.is_some() {
        binding.state.devices.machine_used(&device.identity_file);
    }
    let mut answer = json!({
        "status": outcome.status(),
        "result": outcome.as_str(),
        "device": device.id,
        "action": action.action(),
    });
    if let Some(code) = exit_code.filter(|code| *code != 0) {
        answer["exit_code"] = json!(code);
    }
    if exit_code.is_some() && !action.output().is_empty() {
        match action.read_output(&stdout) {
            Some(output) => answer["output"] = output,
            None => {
                answer["note"] = json!("The answer was not one JSON object of at most 64 KiB.");
            }
        }
    }
    if outcome == Outcome::NotKnown {
        answer["note"] = json!("Not known whether it ran. Do not try again; tell the person.");
    }
    Ok((outcome, answer))
}

fn build_argv(
    action: &DeviceActionSpec,
    args: &Value,
    requester: &str,
) -> Result<Vec<String>, Outcome> {
    let invalid = Outcome::Refused("invalid_argument");
    let mut named = BTreeMap::new();
    if !args.is_null() {
        for (name, value) in args.as_object().ok_or(invalid)? {
            named.insert(name.clone(), value.as_str().ok_or(invalid)?.to_owned());
        }
    }
    action
        .build_argv(&named, requester)
        .map_err(|error| match error {
            ArgError::Requester => Outcome::Refused("package_name_not_allowed"),
            _ => invalid,
        })
}

/// The line of a question about a change whose latest run was cut off.
fn earlier_run(action: &str, started: DateTime<Utc>) -> String {
    let started = started.with_timezone(&Local);
    let today = started.date_naive() == Local::now().date_naive();
    let format = if today { "%H:%M" } else { "%Y-%m-%d %H:%M" };
    format!(
        "The last {action} at {} was cut off. It may have run. Check the machine before you \
         allow this.",
        started.format(format)
    )
}

/// How the tool of a room turn begins. [`describe`] adds the actions.
const ROOM_INTRODUCTION: &str =
    "Run one fixed, operator-declared command on a device this room has granted you. \
     You never write the command: choose `device` and `action` below and pass the declared \
     arguments in `args`. Every call is logged under your agent id; a failure is reported once \
     and is never retried. Granted actions:";

/// The catalog the model reads: granted actions, their arguments, caps, and
/// whether a reason is required.
fn describe(introduction: &str, granted: &[&DeviceActionSpec]) -> String {
    let mut lines = introduction.to_string();
    for action in granted {
        lines.push_str(&format!(
            "\n- {}.{} ({}):",
            action.device(),
            action.action(),
            if action.writes() { "write" } else { "read" }
        ));
        for argument in action.argument_descriptions() {
            lines.push_str(&format!(" {argument};"));
        }
        if action.reason_required() {
            lines.push_str(" requires `reason`;");
        }
        if let Some(cap) = action.daily_cap() {
            lines.push_str(&format!(" at most {cap} per day;"));
        }
        if let Some(minutes) = action.cooldown_minutes() {
            lines.push_str(&format!(" {minutes} minute cooldown;"));
        }
        if !action.output().is_empty() {
            lines.push_str(&format!(" answers {};", action.output().join(", ")));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::{RoomKey, RoomParticipant};
    use ocean_store::RoomStore;

    const REGISTRY: &str = r#"
        [devices.greenhouse]
        host = "greenhouse.example"
        user = "plants"
        host_key = "HOST_KEY"
        identity_file = "IDENTITY"

        [[devices.greenhouse.actions]]
        name = "heater"
        argv = ["device-gate", "heater", "{state}", "--requester", "{requester}"]
        reason_required = true
        daily_cap = 2
        cooldown_minutes = 5
        writes = true
        [[devices.greenhouse.actions.arg]]
        name = "state"
        one_of = ["on", "off"]

        [[devices.greenhouse.actions]]
        name = "status"
        argv = ["device-gate", "status", "--requester", "{requester}"]
        output = ["temperature"]
        "#;

    fn registry_text(key: &Path) -> String {
        REGISTRY
            .replace("HOST_KEY", super::super::TEST_HOST_KEY)
            .replace("IDENTITY", key.to_str().unwrap())
    }

    fn registry() -> DeviceRegistry {
        DeviceRegistry::parse(&registry_text(Path::new("/keys/greenhouse"))).unwrap()
    }

    #[test]
    fn tool_arguments_cannot_supply_the_requester() {
        let registry = registry();
        let action = registry
            .action_for_grant("device:greenhouse:heater")
            .unwrap();
        for args in [
            json!({"state": "half"}),
            json!({"state": "on", "requester": "someone-else"}),
            json!({"state": 1}),
            json!({}),
            json!("on"),
        ] {
            assert_eq!(
                build_argv(action, &args, "builder"),
                Err(Outcome::Refused("invalid_argument"))
            );
        }
    }

    // ---- Reservation durability ------------------------------------------

    /// Arms one durability barrier to fail once, and disarms it on drop so a
    /// panicked test cannot leak the fault into its neighbours.
    struct SyncFaultGuard;

    impl SyncFaultGuard {
        fn arm(barrier: &'static str) -> Self {
            LEDGER_SYNC_FAULT.with(|fault| {
                assert!(fault.get().is_none(), "one armed fault at a time");
                fault.set(Some(barrier));
            });
            Self
        }
    }

    impl Drop for SyncFaultGuard {
        fn drop(&mut self) {
            LEDGER_SYNC_FAULT.with(|fault| fault.set(None));
        }
    }

    fn record_of(status: &str, result: &str) -> DeviceActionRecord {
        DeviceActionRecord {
            attempt_id: uuid::Uuid::new_v4().to_string(),
            requester: "gardener".into(),
            room: Some("garden-room".into()),
            chat: None,
            device: "greenhouse".into(),
            action: "heater".into(),
            args: AuditArgs::summarize(&json!({ "state": "on" })),
            reason: "drill".into(),
            result: result.into(),
            status: status.into(),
            duration_ms: 0,
        }
    }

    #[test]
    fn audit_summary_is_bounded_and_value_free() {
        let secret = "PAYLOAD_SENTINEL\"\n\\".repeat(10_000);
        let mut deep = json!(secret);
        for _ in 0..256 {
            deep = json!([deep]);
        }
        let cases = [
            (json!({}), "object", false, 0),
            (json!({"state": secret}), "object", false, 1),
            (json!({"state": {"nested": [secret]}}), "object", false, 1),
            (json!({"state": deep}), "object", false, 1),
            (json!({"x".repeat(100_000): secret}), "object", true, 0),
            (
                json!({"bad\"\n\\": secret, "é": secret, "": secret}),
                "object",
                true,
                0,
            ),
            (json!(secret), "string", true, 0),
            (json!([secret, {"nested": secret}]), "array", true, 0),
            (json!(true), "boolean", true, 0),
            (json!(123456789), "number", true, 0),
            (Value::Null, "null", true, 0),
        ];
        for (input, kind, omitted, count) in cases {
            let summary = AuditArgs::summarize(&input);
            let encoded = summary.json().to_string();
            assert_eq!(summary.kind, kind);
            assert_eq!(summary.omitted, omitted);
            assert_eq!(summary.names.len(), count);
            assert!(encoded.len() <= MAX_AUDIT_ARGS_BYTES);
            for (status, result) in [
                ("refused", "invalid_argument"),
                ("refused", "invalid_reason"),
                ("refused", "reason_too_long"),
                ("refused", "ledger_unwritable"),
                ("refused", "device_grant_required"),
                ("reserved", "reserved"),
                ("ok", "allowed"),
                ("failed", "interrupted"),
            ] {
                let mut record = record_of(status, result);
                record.args = summary.clone();
                record.reason = "REASON_SENTINEL".into();
                let ledger = record.line();
                let room = record.room_line();
                assert_eq!(ledger["args"], summary.json());
                assert!(room.ends_with(&encoded));
                assert!(!ledger.to_string().contains("PAYLOAD_SENTINEL"));
                assert!(!room.contains("PAYLOAD_SENTINEL"));
                assert!(!room.contains("REASON_SENTINEL"));
                assert_eq!(
                    ledger["reason"],
                    if matches!(status, "ok" | "failed") {
                        "REASON_SENTINEL"
                    } else {
                        ""
                    }
                );
            }
        }
        // Max-length legal names do not escape; invalid keys are omitted,
        // never shortened into a legal name. Count includes invalid keys.
        for count in [16, 17, 1000] {
            let input = Value::Object(
                (0..count)
                    .map(|i| (format!("{i:064}"), Value::Null))
                    .collect(),
            );
            let summary = AuditArgs::summarize(&input);
            assert_eq!(summary.names.len(), 16);
            assert_eq!(summary.omitted, count > 16);
            assert!(summary
                .names
                .iter()
                .all(|name| name.len() == 64 && is_slug(name)));
            let encoded = serde_json::to_vec(&summary).unwrap();
            assert!(encoded.len() <= MAX_AUDIT_ARGS_BYTES);
            assert_eq!(encoded.len(), 16 * 67 + if count == 16 { 43 } else { 42 });
        }
    }

    fn ledger_lines(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .expect("ledger")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("a whole record"))
            .collect()
    }

    #[test]
    fn first_append_creates_the_ledger_and_its_directory_durably() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ledger = tmp.path().join("state/ocean").join(LEDGER_FILE);
        let path = ledger.as_path();
        // Nothing of the ledger or its directory exists yet.
        assert!(!ledger.exists());
        append_ledger(path, &record_of("reserved", "reserved")).expect("created");
        append_ledger(path, &record_of("ok", "allowed")).expect("appended");
        let rows = ledger_lines(&ledger);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["status"], "ok");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_sync_refuses_the_reservation_before_anything_reaches_the_device() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let parent = tmp.path().join("state/ocean");
        let fresh = parent.join(LEDGER_FILE);
        // A ledger this append creates: the directory barrier fails.
        let _fault = SyncFaultGuard::arm("directory");
        let error = append_ledger(&fresh, &record_of("reserved", "reserved"))
            .expect_err("an unconfirmed name is not a reservation");
        assert!(error.to_string().contains("directory"), "{error}");
        // The record was written and flushed; only its name is unconfirmed.
        assert_eq!(ledger_lines(&fresh).len(), 1);
        drop(_fault);

        // An existing ledger: the file barrier fails.
        let _fault = SyncFaultGuard::arm("file");
        let error = append_ledger(&fresh, &record_of("reserved", "reserved"))
            .expect_err("an unconfirmed write is not a reservation");
        assert!(error.to_string().contains("file"), "{error}");
        assert_eq!(ledger_lines(&fresh).len(), 2);
    }

    /// Everything below runs actions with a script in place of ssh.
    #[cfg(unix)]
    mod with_a_fake_ssh {
        use super::super::super::{registry::DEVICES_FILE, ssh::fake::FakeSsh, uses::Uses};
        use super::*;

        const AGENT: &str = "florist";

        /// One bound agent in one room, one device, and a state folder.
        struct Garden {
            state: AppState,
            room: RoomKey,
            admission: Arc<RoomAgentAdmission>,
            fake: FakeSsh,
            _permit: crate::turn_limiter::TurnPermit,
            _tmp: tempfile::TempDir,
            _restore: crate::tests::TestEnvRestore,
            _env: tokio::sync::MutexGuard<'static, ()>,
        }

        impl Garden {
            /// `agent` is the name of a package, and in a local room also the
            /// member ID.
            async fn new(agent: &str, fake: FakeSsh) -> Self {
                let env = crate::tests::process_env_guard_async().await;
                let restore = crate::tests::TestEnvRestore::capture(&[
                    "OCEAN_CONFIG_DIR",
                    "OCEAN_MODEL",
                    "OCEAN_YOLO",
                    "OCEAN_AGENTS_DIR",
                    "OCEAN_AUTH_FILE",
                    "OCEAN_CODEX_AUTH_FILE",
                ]);
                let tmp = tempfile::tempdir().expect("tempdir");
                let state = crate::tests::isolated_room_fixture_state(&tmp);
                let agents = tmp.path().join("agents");
                // The package requests the grants, as `validate_capability_grants`
                // requires of every grant a binding may hold.
                let grants = ["device:greenhouse:heater", "device:greenhouse:status"];
                let config = format!("capabilities = {grants:?}\n");
                crate::tests::write_agent_fixture(&agents, agent, &config, None);
                std::env::set_var("OCEAN_AGENTS_DIR", &agents);
                // The registry the daemon reads at admission.
                let registry = registry_text(&fake.key());
                std::fs::write(state.runtime.config_dir().join(DEVICES_FILE), registry)
                    .expect("registry");
                let package = crate::room_agent_authority::resolve_package(agent).expect("package");
                let room = RoomKey::new("garden-room");
                state
                    .rooms
                    .write(|store| {
                        store.create_in_workspace(
                            room.clone(),
                            "Garden",
                            Some(crate::tests::canonical_test_workspace(tmp.path())),
                            None,
                            Utc::now(),
                        )?;
                        let member = RoomParticipant {
                            id: agent.into(),
                            kind: RoomParticipantKind::Agent,
                            display_name: "Florist".into(),
                        };
                        for participant in [
                            RoomParticipant {
                                id: "human".into(),
                                kind: RoomParticipantKind::Human,
                                display_name: "Human".into(),
                            },
                            member.clone(),
                        ] {
                            store.add_participant(&room, participant, Utc::now())?;
                        }
                        store.bootstrap_local_room_agent(
                            &room,
                            "human",
                            member,
                            agent,
                            "fixture-operator",
                            Utc::now(),
                        )?;
                        store.authorize_room_agent(
                            &room,
                            ocean_store::AuthorizeAgentInput {
                                agent_member_id: agent.into(),
                                agent_package_id: agent.into(),
                                agent_definition_digest: package.definition_digest.clone(),
                                agent_definition_revision: None,
                                display_name: "Florist".into(),
                                owner_member_id: "human".into(),
                                authorized_by: "fixture-operator".into(),
                                activation_policy: ocean_store::ActivationPolicy::ExplicitOnly,
                                context_policy: ocean_store::ContextPolicy::InvocationOnly,
                                memory_scope: ocean_store::MemoryScope::None,
                                requested_capabilities: package.requested_capabilities.clone(),
                                room_capability_grants: grants.map(str::to_string).to_vec(),
                                decision_id: "authorize-device".into(),
                                request_digest: "authorize-device-digest".into(),
                            },
                            Utc::now(),
                        )?;
                        Ok::<_, ocean_store::RoomStoreError>(())
                    })
                    .expect("room-agent authority fixture");
                let (admission, permit) = crate::room_agent_authority::admit_room_agent(
                    &state,
                    &room,
                    agent,
                    agent,
                    crate::room_agent_authority::AdmissionTrigger::Explicit,
                )
                .await
                .expect("admitted");
                assert_eq!(
                    admission.device_action_grants, grants,
                    "the admitted binding holds the declared device grants"
                );
                Self {
                    state,
                    room,
                    admission: Arc::new(admission),
                    fake,
                    _permit: permit,
                    _tmp: tmp,
                    _restore: restore,
                    _env: env,
                }
            }

            fn state_dir(&self) -> PathBuf {
                self.fake.folder().join("state")
            }

            fn tool(&self, state_dir: Option<PathBuf>) -> SharedTool {
                device_tool(
                    ROOM_INTRODUCTION,
                    DeviceToolBinding {
                        state: self.state.clone(),
                        caller: Caller::Room(self.admission.clone()),
                        registry: self.admission.device_registry.clone(),
                        grants: self.admission.device_action_grants.clone(),
                        state_dir,
                        ssh_program: self.fake.program(),
                    },
                )
                .expect("the binding holds a device grant, so the tool exists")
            }

            /// The tool of the agent, with its state folder.
            fn agent(&self) -> SharedTool {
                self.tool(Some(self.state_dir()))
            }

            /// The tool of a chat of the owner.
            fn chat(&self) -> SharedTool {
                super::super::super::chat::tool(
                    &self.state,
                    SessionId::new_v4(),
                    &CancellationToken::new(),
                    Some(self.state_dir()),
                    self.fake.program(),
                )
                .expect("devices.toml has a machine")
            }

            /// Run `heater` or `status` as the agent.
            async fn call(&self, action: &str) -> Result<Value, String> {
                call(&self.agent(), action).await
            }

            /// Run an action as the owner.
            async fn owner(&self, action: &str, key: &str, body: &str) -> (u16, Value) {
                let mut headers = HeaderMap::new();
                headers.insert("x-ocean-operator", key.parse().unwrap());
                let (status, Json(answer)) = owner_action_with(
                    self.state.clone(),
                    "greenhouse",
                    action,
                    &headers,
                    body.as_bytes(),
                    Some(self.state_dir()),
                    self.fake.program(),
                )
                .await;
                (status.as_u16(), answer)
            }

            /// The remote commands, without the check of the limits.
            fn actions(&self) -> Vec<String> {
                let mut commands = self.fake.commands();
                commands.retain(|command| !command.starts_with("echo "));
                commands
            }

            fn ledger(&self) -> Vec<Value> {
                ledger_lines(&self.state_dir().join(LEDGER_FILE))
            }

            /// The counts of `heater` or `status`.
            fn counter(&self, action: &str) -> Counter {
                let device = self.admission.device_registry.device("greenhouse");
                Counter::of(&self.state_dir(), device.unwrap().action(action).unwrap())
            }

            fn uses(&self, action: &str) -> Uses {
                self.counter(action).saved()
            }

            /// `status` and `result` of every settled attempt.
            fn results(&self) -> Vec<(String, String)> {
                let text = |value: &Value| value.as_str().unwrap().to_string();
                self.ledger()
                    .iter()
                    .filter(|row| row["status"] != RESERVATION_STATUS)
                    .map(|row| (text(&row["status"]), text(&row["result"])))
                    .collect()
            }

            fn room_lines(&self) -> Vec<String> {
                self.state
                    .rooms
                    .read(|store| store.transcript(&self.room, None))
                    .expect("transcript")
                    .into_iter()
                    .map(|row| row.body)
                    .filter(|body| body.starts_with("device action "))
                    .collect()
            }
        }

        fn input(action: &str) -> Value {
            let args = match action {
                "heater" => json!({"state": "on"}),
                _ => json!({}),
            };
            json!({
                "device": "greenhouse",
                "action": action,
                "args": args,
                "reason": "frost tonight"
            })
        }

        /// Ask a person who says yes, if the tool wants that, and run it.
        async fn call(tool: &SharedTool, action: &str) -> Result<Value, String> {
            tool.explicit_permission_preview(&input(action))?;
            run(tool, action).await
        }

        async fn run(tool: &SharedTool, action: &str) -> Result<Value, String> {
            let answer = tool.execute("call-1", input(action)).await?;
            let [ocean_protocol::Content::Text { text }] = answer.content.as_slice() else {
                panic!("one text: {:?}", answer.content);
            };
            Ok(serde_json::from_str(text).expect("one JSON object"))
        }

        #[tokio::test]
        async fn ledger_sync_failure_refuses_the_attempt_and_never_runs_the_device() {
            let garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            for (barrier, rows) in [("uses", 1), ("file", 3)] {
                let fault = SyncFaultGuard::arm(barrier);
                let refused = garden.call("heater").await.unwrap_err();
                drop(fault);
                assert!(refused.starts_with("ledger_unwritable:"), "{refused}");
                assert!(garden.actions().is_empty());
                let ledger = garden.ledger();
                assert_eq!(ledger.len(), rows, "{barrier}");
                let last = ledger.last().unwrap();
                assert_eq!(last["status"], "refused");
                assert_eq!(last["result"], "ledger_unwritable");
                assert_eq!(last["reason"], "", "no reason on refusal");
                assert_eq!(
                    last["args"],
                    json!({"kind": "object", "names": ["state"], "omitted": false})
                );
                let uses = garden.uses("heater");
                assert_eq!((uses.used, uses.last, uses.open_since), (0, None, None));
            }
            let lines = garden.room_lines();
            assert_eq!(lines.len(), 2);
            assert!(lines[0].contains("ledger_unwritable") && !lines[0].contains("frost"));

            // A healthy ledger lets the same authorized action reach the device.
            assert_eq!(garden.call("heater").await.unwrap()["result"], "allowed");
        }

        #[tokio::test]
        async fn what_changes_in_the_project_during_an_action_is_not_its_work() {
            let garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            assert!(!garden.tool(None).writes_files());
        }

        #[tokio::test]
        async fn a_change_asks_a_person_with_every_detail_and_a_read_does_not() {
            let garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            for tool in [garden.agent(), garden.chat()] {
                assert!(!tool.requires_permission(), "a read runs freely");
                let asked = |action| tool.explicit_permission_preview(&input(action)).unwrap();
                assert_eq!(asked("status"), None);
                let question = json!({
                    "machine": "greenhouse",
                    "action": "heater",
                    "argument state": "on",
                    "limit": "0 of 2 used today",
                    "reason": "frost tonight",
                });
                assert_eq!(asked("heater"), Some(question));
                // Nobody is asked about a call that can never run.
                for (field, value) in [
                    ("action", json!("water")),
                    ("device", json!("Not a name")),
                    ("args", json!({"state": "half"})),
                    ("reason", json!("")),
                ] {
                    let mut wrong = input("heater");
                    wrong[field] = value;
                    assert_eq!(
                        tool.explicit_permission_preview(&wrong),
                        Ok(None),
                        "{field}"
                    );
                }
            }
            assert!(garden.fake.commands().is_empty());
            assert!(!garden.state_dir().exists(), "a question leaves nothing");
        }

        #[tokio::test]
        async fn a_change_that_nobody_was_asked_about_does_not_run() {
            let garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            for tool in [garden.agent(), garden.chat()] {
                let refused = run(&tool, "heater").await.unwrap_err();
                assert!(refused.starts_with("not_asked:"), "{refused}");
                // The yes to one call is not a yes to another.
                let mut off = input("heater");
                off["args"]["state"] = json!("off");
                assert!(tool.explicit_permission_preview(&off).unwrap().is_some());
                let refused = run(&tool, "heater").await.unwrap_err();
                assert!(refused.starts_with("not_asked:"), "{refused}");
            }
            assert!(garden.fake.commands().is_empty());
        }

        #[tokio::test]
        async fn two_calls_in_one_message_both_ask_and_the_second_does_not_run() {
            let garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            let tool = garden.agent();
            for _ in 0..2 {
                let asked = tool.explicit_permission_preview(&input("heater"));
                assert!(asked.unwrap().is_some());
            }
            assert_eq!(run(&tool, "heater").await.unwrap()["result"], "allowed");
            let refused = run(&tool, "heater").await.unwrap_err();
            assert!(refused.starts_with("cooldown_active:"), "{refused}");
            assert_eq!(garden.actions().len(), 1);
        }

        #[tokio::test]
        async fn rooms_and_chats_share_one_limit() {
            let garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            for (tool, then) in [
                (garden.agent(), "cooldown_active:"),
                (garden.chat(), "daily_cap_reached:"),
            ] {
                assert_eq!(call(&tool, "heater").await.unwrap()["result"], "allowed");
                let error = garden.call("heater").await.unwrap_err();
                assert!(error.starts_with(then), "{error}");
                garden.counter("heater").wait(10);
            }
            for tool in [garden.agent(), garden.chat()] {
                let refused = tool.explicit_permission_preview(&input("heater"));
                let refused = refused.unwrap_err();
                assert!(refused.starts_with("daily_cap_reached:"), "{refused}");
            }
            assert_eq!(garden.actions().len(), 2);
            let refused = ("refused".to_string(), "daily_cap_reached".to_string());
            assert_eq!(garden.results().last(), Some(&refused));
            // What a chat did is in the ledger alone.
            let ledger = garden.ledger();
            let of_chat = ledger.iter().filter(|row| row["chat"].is_string());
            let of_chat: Vec<_> = of_chat.collect();
            assert_eq!(of_chat.len(), 3);
            for row in of_chat {
                assert_eq!(
                    (&row["requester"], &row["room"]),
                    (&json!("owner"), &Value::Null)
                );
            }
            let lines = garden.room_lines();
            assert_eq!(lines.len(), 4, "{lines:?}");
            assert!(lines.iter().all(|line| line.contains(AGENT)), "{lines:?}");
        }

        #[tokio::test]
        async fn a_change_that_is_running_is_not_started_again() {
            let fake = FakeSsh::gated(
                r#": > "$folder/ready"
                until [ -e "$folder/end" ]; do sleep 0.01; done"#,
            );
            let garden = Garden::new(AGENT, fake).await;
            let meanwhile = async {
                garden.fake.ready().await;
                garden.counter("heater").wait(10);
                let chat = garden.chat();
                let refused = chat.explicit_permission_preview(&input("heater"));
                std::fs::write(garden.fake.folder().join("end"), "").unwrap();
                refused.unwrap_err()
            };
            let both = async { tokio::join!(garden.call("heater"), meanwhile) };
            let both = tokio::time::timeout(std::time::Duration::from_secs(60), both);
            let (first, refused) = both.await.expect("the first run ends");
            assert_eq!(first.unwrap()["result"], "allowed");
            assert!(refused.starts_with("already_running:"), "{refused}");
            assert_eq!(garden.actions().len(), 1);
        }

        #[tokio::test]
        async fn missing_state_folder_refuses_the_attempt_and_never_runs_the_device() {
            let garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            let refused = call(&garden.tool(None), "heater").await.unwrap_err();
            assert!(refused.starts_with("ledger_unwritable:"), "{refused}");
            assert!(garden.fake.commands().is_empty(), "ssh never ran");
            assert!(garden.room_lines()[0].contains("ledger_unwritable"));
        }

        #[tokio::test]
        async fn a_device_hears_the_package_name_and_the_ledger_keeps_the_member() {
            let mut garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            // In a room that is shared with others, these two names differ.
            let mut admission = RoomAgentAdmission::clone(&garden.admission);
            admission.package.package_id = "gardener".into();
            garden.admission = Arc::new(admission);
            let answer = garden.call("heater").await.unwrap();
            assert_eq!(
                answer,
                json!({
                    "status": "ok",
                    "result": "allowed",
                    "device": "greenhouse",
                    "action": "heater",
                })
            );
            assert!(
                garden.fake.commands()[0].starts_with("echo "),
                "limits are checked first"
            );
            assert_eq!(
                garden.actions(),
                ["'device-gate' 'heater' 'on' '--requester' 'gardener'"]
            );
            for row in garden.ledger() {
                assert_eq!(row["requester"], AGENT);
                assert_eq!(row["room"], "garden-room");
            }
            assert_eq!(garden.ledger()[1]["reason"], "frost tonight");
        }

        #[tokio::test]
        async fn a_package_named_owner_cannot_pass_for_the_owner() {
            let garden = Garden::new("owner", FakeSsh::gated("")).await;
            let refused = garden.call("status").await.unwrap_err();
            assert!(
                refused.starts_with("package_name_not_allowed:"),
                "{refused}"
            );
            assert!(garden.fake.commands().is_empty());
        }

        #[tokio::test]
        async fn only_declared_fields_reach_the_agent_and_no_machine_text_the_room() {
            let fake = FakeSsh::gated(
                r#"echo SENTINEL >&2
                printf '{"temperature": -273.15, "note": "SENTINEL"}'
                case "$command" in *heater*) exit 3;; esac"#,
            );
            let garden = Garden::new(AGENT, fake).await;
            let status = garden.call("status").await.unwrap();
            assert_eq!(status["output"], json!({"temperature": -273.15}));
            let heater = garden.call("heater").await.unwrap();
            assert_eq!(
                heater,
                json!({
                    "status": "failed",
                    "result": "device_failed",
                    "device": "greenhouse",
                    "action": "heater",
                    "exit_code": 3,
                })
            );
            assert!(!status.to_string().contains("SENTINEL"));
            assert_eq!(garden.room_lines().len(), 2);
            for text in garden
                .room_lines()
                .into_iter()
                .chain(garden.ledger().iter().map(Value::to_string))
            {
                assert!(
                    !text.contains("SENTINEL") && !text.contains("273.15"),
                    "{text}"
                );
            }
        }

        #[tokio::test]
        async fn an_unreachable_device_costs_no_use_and_no_cooldown() {
            let fake = FakeSsh::new(
                r#"
                [ -e "$folder/on" ] || { echo 'ssh: connect to host: timed out' >&2; exit 255; }
                echo "$login" >&2
                case "$command" in echo\ *) exit 1;; esac"#,
            );
            let garden = Garden::new(AGENT, fake).await;
            // More often than the daily cap allows.
            for _ in 0..3 {
                let error = garden.call("heater").await.unwrap_err();
                assert!(
                    error.starts_with("could_not_connect (unreachable): "),
                    "{error}"
                );
            }
            std::fs::write(garden.fake.folder().join("on"), "").unwrap();
            assert_eq!(garden.call("heater").await.unwrap()["status"], "ok");
            let refused = |result: &str| ("refused".to_string(), result.to_string());
            let mut expected = vec![refused("could_not_connect"); 3];
            expected.push(("ok".into(), "allowed".into()));
            assert_eq!(garden.results(), expected);
            let error = garden.call("heater").await.unwrap_err();
            assert!(error.starts_with("cooldown_active:"), "{error}");
        }

        #[tokio::test]
        async fn a_machine_without_limits_gets_no_action_and_costs_no_use() {
            let open = r#"echo "$login" >&2; eval "$command""#;
            let garden = Garden::new(AGENT, FakeSsh::new(open)).await;
            for _ in 0..3 {
                let error = garden.call("heater").await.unwrap_err();
                assert!(error.starts_with("machine_not_limited:"), "{error}");
            }
            assert_eq!(garden.fake.commands().len(), 3);
            assert!(garden.actions().is_empty());
        }

        #[tokio::test]
        async fn a_grant_that_is_taken_away_during_the_check_stops_the_action() {
            let fake = FakeSsh::new(
                r#"echo "$login" >&2
                : > "$folder/ready"
                until [ -e "$folder/revoked" ]; do sleep 0.01; done
                exit 1"#,
            );
            let garden = Garden::new(AGENT, fake).await;
            let revoke = async {
                garden.fake.ready().await;
                garden
                    .state
                    .rooms
                    .write(|store| {
                        store.set_room_agent_binding_status(
                            &garden.room,
                            AGENT,
                            ocean_store::SetAgentBindingStatusInput {
                                status: ocean_store::AgentBindingStatus::Revoked,
                                actor: "fixture-operator".into(),
                                decision_id: "revoke-device".into(),
                                request_digest: "revoke-device-digest".into(),
                            },
                            Utc::now(),
                        )
                    })
                    .expect("revoked");
                std::fs::write(garden.fake.folder().join("revoked"), "").unwrap();
            };
            let (refused, ()) = tokio::join!(garden.call("heater"), revoke);
            let refused = refused.unwrap_err();
            assert!(refused.starts_with("authority_changed:"), "{refused}");
            assert!(garden.actions().is_empty());
            let uses = garden.uses("heater");
            assert_eq!((uses.used, uses.last, uses.open_since), (0, None, None));
        }

        #[tokio::test]
        async fn a_refusal_says_in_its_own_text_what_is_wrong() {
            let garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            let call = json!({
                "device": "greenhouse",
                "action": "heater",
                "args": {"state": "on"},
                "reason": "Frost tonight.\n\nThe seedlings would not survive it."
            });
            let tool = garden.tool(Some(garden.state_dir()));
            let refused = tool.execute("call-1", call).await.unwrap_err();
            assert_eq!(
                refused,
                "invalid_reason: `reason` must not contain line breaks or other control characters."
            );
            assert!(garden.fake.commands().is_empty());
            // Only a build for another system gives this one.
            let refused = Outcome::Refused("devices_need_unix").refusal();
            assert!(refused.contains("macOS or Linux"), "{refused}");
        }

        #[tokio::test]
        async fn a_connection_that_breaks_leaves_a_write_unknown_and_a_read_repeatable() {
            let garden = Garden::new(AGENT, FakeSsh::gated("exit 255")).await;
            let heater = garden.call("heater").await.unwrap();
            assert_eq!(
                heater,
                json!({
                    "status": "failed",
                    "result": "not_known_whether_it_ran",
                    "device": "greenhouse",
                    "action": "heater",
                    "note": "Not known whether it ran. Do not try again; tell the person.",
                })
            );
            let error = garden.call("heater").await.unwrap_err();
            assert!(error.starts_with("cooldown_active:"), "{error}");
            // After the pause the next question says so, to every caller.
            garden.counter("heater").wait(10);
            let tool = garden.chat();
            let asked = tool.explicit_permission_preview(&input("heater"));
            let warning = asked.unwrap().unwrap()["earlier_run"].to_string();
            assert!(
                warning.contains("The last heater at ") && warning.contains("It may have run."),
                "{warning}"
            );
            // While that question waits, another run is cut off. The yes was
            // not about that one.
            assert!(garden.call("heater").await.is_ok());
            garden.counter("heater").wait(10);
            assert_eq!(garden.uses("heater").used, 2);
            garden.counter("heater").give_back_one();
            let error = run(&tool, "heater").await.unwrap_err();
            assert!(error.starts_with("earlier_run_unknown:"), "{error}");
            assert_eq!(garden.actions().len(), 2);
            for _ in 0..2 {
                assert_eq!(
                    garden.call("status").await.unwrap()["result"],
                    "interrupted"
                );
            }
        }

        #[tokio::test]
        async fn a_question_that_was_denied_stops_a_later_yes_at_most_once() {
            let garden = Garden::new(AGENT, FakeSsh::gated("exit 255")).await;
            let tool = garden.agent();
            let ask = || tool.explicit_permission_preview(&input("heater")).unwrap();
            // The person says no to this one, so it never runs.
            assert_eq!(ask().unwrap().get("earlier_run"), None);
            // Then another chat's run is cut off.
            assert!(call(&garden.chat(), "heater").await.is_ok());
            garden.counter("heater").wait(10);

            assert!(ask().unwrap()["earlier_run"].is_string());
            let refused = run(&tool, "heater").await.unwrap_err();
            assert!(refused.starts_with("earlier_run_unknown:"), "{refused}");
            assert_eq!(garden.actions().len(), 1);
            // Another call of the same message has lost its question with that.
            let refused = run(&tool, "heater").await.unwrap_err();
            assert!(refused.starts_with("not_asked:"), "{refused}");

            assert!(ask().unwrap()["earlier_run"].is_string());
            assert!(run(&tool, "heater").await.is_ok());
            assert_eq!(garden.actions().len(), 2);
        }

        #[tokio::test]
        async fn a_dropped_call_is_recorded_as_what_it_may_have_done() {
            // `open` is what a crash at the same moment would leave behind.
            for (script, action, open, status, result, used) in [
                // Dropped while the action runs.
                (
                    r#"echo "$login" >&2
                    case "$command" in echo\ *) exit 1;; esac
                    : > "$folder/ready"; exec sleep 60"#,
                    "heater",
                    true,
                    "failed",
                    "not_known_whether_it_ran",
                    1,
                ),
                // Dropped while the limits are checked.
                (
                    r#"echo "$login" >&2; : > "$folder/ready"; exec sleep 60"#,
                    "heater",
                    false,
                    "refused",
                    "interrupted",
                    0,
                ),
                (
                    r#"echo "$login" >&2
                    case "$command" in echo\ *) exit 1;; esac
                    : > "$folder/ready"; exec sleep 60"#,
                    "status",
                    false,
                    "failed",
                    "interrupted",
                    1,
                ),
            ] {
                let garden = Garden::new(AGENT, FakeSsh::new(script)).await;
                let while_it_runs = async {
                    garden.fake.ready().await;
                    garden.uses(action).open_since.is_some()
                };
                let open_then = tokio::select! {
                    ended = garden.call(action) => panic!("ended early: {ended:?}"),
                    open = while_it_runs => open,
                };
                assert_eq!(open_then, open, "{action} {result}");
                assert_eq!(garden.results(), [(status.to_string(), result.to_string())]);
                assert_eq!(garden.room_lines().len(), 1);
                let uses = garden.uses(action);
                assert_eq!(
                    (uses.used, uses.open_since.is_some()),
                    (used, open),
                    "{action} {result}"
                );
            }
        }

        #[tokio::test]
        async fn the_owner_can_try_a_reading_action_without_a_room() {
            const KEY: &str = "test-room-operator";
            let garden = Garden::new(AGENT, FakeSsh::gated("printf '{\"temperature\": 21}'")).await;
            for body in ["", r#"{"args": {}, "reason": "a first look"}"#] {
                assert_eq!(
                    garden.owner("status", KEY, body).await,
                    (
                        200,
                        json!({
                            "ok": true,
                            "status": "ok",
                            "result": "allowed",
                            "device": "greenhouse",
                            "action": "status",
                            "output": {"temperature": 21},
                        })
                    )
                );
            }
            assert_eq!(
                garden.fake.commands()[1],
                "'device-gate' 'status' '--requester' 'owner'"
            );
            let ledger = garden.ledger();
            assert_eq!(ledger.len(), 4);
            for row in &ledger {
                assert_eq!(row["requester"], "owner");
                assert_eq!(row["room"], Value::Null);
            }
            assert_eq!(ledger[3]["reason"], "a first look");
            assert!(garden.room_lines().is_empty());

            let ran = garden.fake.commands().len();
            for (action, key, body, status, error) in [
                ("status", "wrong", "", 403, "operator_credential_invalid"),
                ("status", KEY, "[]", 400, "invalid_device_action_body"),
                (
                    "status",
                    KEY,
                    r#"{"room": "x"}"#,
                    400,
                    "invalid_device_action_body",
                ),
                (
                    "status",
                    KEY,
                    r#"{"args": {"a": "b"}}"#,
                    409,
                    "invalid_argument",
                ),
                (
                    "heater",
                    KEY,
                    r#"{"args": {"state": "on"}, "reason": "frost"}"#,
                    409,
                    "owner_reads_only",
                ),
                ("water", KEY, "", 404, "device_action_unknown"),
                ("Status", KEY, "", 404, "invalid_target"),
            ] {
                let (found, answer) = garden.owner(action, key, body).await;
                assert_eq!(
                    (found, &answer["error"]),
                    (status, &json!(error)),
                    "{answer}"
                );
                assert_eq!(answer["ok"], false);
            }
            // A mistake in the file is named to the person who can repair it.
            let file = garden.state.runtime.config_dir().join(DEVICES_FILE);
            let text = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, text.replace("user = \"plants\"", "")).unwrap();
            assert_eq!(
                garden.owner("status", KEY, "").await,
                (
                    409,
                    json!({
                        "ok": false,
                        "error": "devices_file_refused",
                        "reason": null,
                        "message":
                            "device `greenhouse`: `user` is missing or is not an account name",
                    })
                )
            );
            assert_eq!(
                garden.fake.commands().len(),
                ran,
                "none of these reached ssh"
            );
        }

        #[tokio::test]
        async fn an_answer_that_is_not_one_object_says_so() {
            for script in [
                r#"echo 'Warning: the disk is nearly full'; echo '{"temperature": 21}'"#,
                r#"echo '{"temperature": }'"#,
                r#"printf '{"temperature": 21, "log": "%070000d"}' 0"#,
            ] {
                let garden = Garden::new(AGENT, FakeSsh::gated(script)).await;
                assert_eq!(
                    garden.call("status").await.unwrap(),
                    json!({
                        "status": "ok",
                        "result": "allowed",
                        "device": "greenhouse",
                        "action": "status",
                        "note": "The answer was not one JSON object of at most 64 KiB.",
                    }),
                    "{script}"
                );
            }
        }

        #[tokio::test]
        async fn the_owner_learns_why_a_machine_cannot_be_used() {
            for (script, error, reason, advice) in [
                (
                    "echo 'Host key verification failed.' >&2; exit 255",
                    "could_not_connect",
                    json!("wrong_host_key"),
                    "do not retry",
                ),
                (
                    "exit 255",
                    "could_not_connect",
                    json!("unreachable"),
                    "try again later",
                ),
                (
                    r#"echo "$login" >&2; exit 255"#,
                    "could_not_connect",
                    json!("connection_lost"),
                    "try again later",
                ),
                (
                    r#"echo "$login" >&2; eval "$command""#,
                    "machine_not_limited",
                    Value::Null,
                    "do not retry",
                ),
            ] {
                let garden = Garden::new(AGENT, FakeSsh::new(script)).await;
                let (status, answer) = garden.owner("status", "test-room-operator", "").await;
                assert_eq!(status, 409);
                assert_eq!(
                    (&answer["error"], &answer["reason"]),
                    (&json!(error), &reason)
                );
                let message = answer["message"].as_str().unwrap();
                assert!(message.contains(advice), "{answer}");
            }
        }
    }
}
