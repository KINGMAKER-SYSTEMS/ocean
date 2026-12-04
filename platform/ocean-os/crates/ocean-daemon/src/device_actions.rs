//! Device actions: one guarded path from a room agent to a named device.
//!
//! A device is an ssh alias (reached over Tailscale) with its own dedicated,
//! restricted key. On the device that key is pinned in `authorized_keys` to a
//! forced-command gate that allows only that device's fixed commands, so this
//! side never sends a free-form shell: every attempt becomes one fixed argv
//! built from a declared action and validated arguments.
//!
//! The registry is `devices.toml` in the Ocean config dir. A grant is
//! `device:<device>:<action>` and travels on the ordinary room capability
//! grant lane: off by default, listed by the room preview, and re-checked on
//! every call against the live binding. The requester is always the binding's
//! agent member id; the model cannot name one.
//!
//! Every attempt, allowed or refused, appends to the room transcript and to an
//! append-only `device-actions-v2.jsonl` under the Ocean state dir. Quotas
//! use separate per-requester/grant files. A device
//! command failure is reported once and never retried: the command may have
//! taken effect, and a second run could double a write.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use ocean_core::{RoomMessageKind, RoomParticipantKind};
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::room_agent_authority::RoomAgentAdmission;
use crate::AppState;

use super::{
    registry::{DeviceActionSpec, DeviceRegistry, DEVICE_GRANT_PREFIX},
    ssh::{self, SshError, SshOutput},
};

/// The one reserved tool name. Ambient providers can never claim it.
pub(crate) const DEVICE_ACTION_TOOL: &str = "device_action";
/// Append-only attempt ledger inside the Ocean state dir.
const LEDGER_FILE: &str = "device-actions-v2.jsonl";
const LEGACY_LEDGER_FILE: &str = "device-actions.jsonl";
/// stdout and stderr kept for the model. Output is never persisted.
const MAX_OUTPUT_CHARS: usize = 4000;
/// At most 16 ASCII slugs of at most 64 bytes each. With the fixed fields and
/// JSON punctuation, the complete argument summary is under 1152 bytes.
const MAX_LOGGED_ARG_NAMES: usize = 16;
/// Upper bound of the reason the model gives.
const MAX_REASON_CHARS: usize = 500;
/// The `status` of a reservation row: written before ssh so a concurrent
/// attempt in another room sees the cap already spent.
const RESERVATION_STATUS: &str = "reserved";
/// The number of in-flight reservations per (requester, grant), across every
/// room of this daemon. Each counter also serializes admission for that key.
type ReservationCounts = HashMap<(String, String), Arc<Mutex<usize>>>;
static RESERVATION_COUNTS: LazyLock<Mutex<ReservationCounts>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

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

/// One attempt: what the ledger and the room line record.
#[derive(Debug, Clone)]
pub(crate) struct DeviceActionRecord {
    /// Opaque id shared by this attempt's `reserved` row and its settled row,
    /// so the two rows of one run are read back as one unit of usage.
    pub(crate) attempt_id: String,
    pub(crate) requester: String,
    pub(crate) room: String,
    pub(crate) device: String,
    pub(crate) action: String,
    args: AuditArgs,
    pub(crate) reason: String,
    /// `allowed`, `device_failed`, `transport_failed`, or a refusal code.
    pub(crate) result: String,
    /// `ok`, `failed`, or `refused`.
    pub(crate) status: String,
    pub(crate) duration_ms: u64,
}

impl DeviceActionRecord {
    /// The label this record persists: a validated registry-shaped slug, or
    /// the fixed placeholder. Nothing else reaches the ledger or the room.
    fn checked(label: Label) -> String {
        label.as_str().to_string()
    }

    /// The grant this attempt named, built from the checked labels only.
    fn grant(&self) -> String {
        format!("{DEVICE_GRANT_PREFIX}{}:{}", self.device, self.action)
    }

    fn line(&self, ts: DateTime<Utc>) -> Value {
        json!({
            "ts": ts.to_rfc3339(),
            "attempt_id": self.attempt_id,
            "requester": self.requester,
            "room": self.room,
            "device": self.device,
            "action": self.action,
            "grant": self.grant(),
            "args": self.args,
            "reason": if matches!(self.status.as_str(), "ok" | "failed") {
                self.reason.as_str()
            } else {
                ""
            },
            "result": self.result,
            "status": self.status,
            "duration_ms": self.duration_ms,
        })
    }

    fn room_line(&self) -> String {
        format!(
            "device action {} {} {} ({}) {} {}",
            self.device,
            self.action,
            self.status,
            self.requester,
            self.result,
            json!(self.args)
        )
    }
}

/// Audit argument shape only. No values are copied or traversed.
#[derive(Debug, Clone, serde::Serialize)]
struct AuditArgs {
    kind: &'static str,
    names: Vec<String>,
    omitted_names: bool,
}

impl AuditArgs {
    fn from_input(args: &Value) -> Self {
        let kind = match args {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        let mut names = Vec::new();
        let mut omitted_names = false;
        if let Some(object) = args.as_object() {
            for name in object.keys().take(MAX_LOGGED_ARG_NAMES) {
                if is_slug(name) {
                    names.push(name.clone());
                }
            }
            omitted_names = names.len() != object.len();
        }
        Self {
            kind,
            names,
            omitted_names,
        }
    }
}

/// Today's usage of one action by one requester.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct LedgerUsage {
    pub(crate) used: u64,
    pub(crate) last: Option<DateTime<Utc>>,
}

/// Prefer the existing Ocean state locations. If neither is available, use
/// the daemon's persistent config directory, including Windows USERPROFILE.
pub(crate) fn ledger_path() -> Option<PathBuf> {
    let absolute_dir = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute_dir("XDG_STATE_HOME")
        .map(|dir| dir.join("ocean"))
        .or_else(|| absolute_dir("HOME").map(|dir| dir.join(".local/state/ocean")))
        .or_else(|| ocean_providers::default_config_dir().filter(|dir| dir.is_absolute()))
        .map(|dir| dir.join(LEDGER_FILE))
}

/// Keeps a successful reservation active until its outcome has been recorded,
/// including when the tool future is dropped.
struct InFlightReservation(Arc<Mutex<usize>>);

impl Drop for InFlightReservation {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|poison| poison.into_inner()) -= 1;
    }
}

fn reservation_count(requester: &str, grant: &str) -> Arc<Mutex<usize>> {
    RESERVATION_COUNTS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .entry((requester.to_string(), grant.to_string()))
        .or_default()
        .clone()
}

/// Check the quota and durably claim it before dispatch. The same key lock
/// covers settlement so an admission never reads a partially appended quota.
fn reserve(
    ledger: Option<&Path>,
    action_spec: &DeviceActionSpec,
    record: &DeviceActionRecord,
) -> Result<InFlightReservation, &'static str> {
    let ledger = ledger.ok_or("ledger_unwritable")?;
    let grant = record.grant();
    let count = reservation_count(&record.requester, &grant);
    let mut in_flight = count.lock().unwrap_or_else(|poison| poison.into_inner());
    let now = Utc::now();
    let today = now.date_naive();
    let quota = QuotaFiles::new(ledger, &record.requester, &grant);
    let latest = quota.latest().map_err(|_| "ledger_unreadable")?;
    if action_spec.daily_cap().is_some() || action_spec.cooldown_minutes().is_some() {
        let legacy = legacy_usage(ledger, today, &record.requester, &grant)
            .map_err(|_| "ledger_unreadable")?;
        if let Some(cap) = action_spec.daily_cap() {
            let used = quota.used(today).map_err(|_| "ledger_unreadable")?;
            if used.saturating_add(legacy.used) >= cap {
                return Err("daily_cap_reached");
            }
        }
        if let Some(minutes) = action_spec.cooldown_minutes() {
            if *in_flight > 0
                || latest.max(legacy.last).is_some_and(|last| {
                    now.signed_duration_since(last) < chrono::Duration::minutes(minutes as i64)
                })
            {
                return Err("cooldown_active");
            }
        }
    }
    // An unfinished dispatch has no durable completion time. Never infer that
    // its cooldown expired from the older reservation timestamp, even after
    // a restart or a settlement write that failed without changing latest.
    if action_spec.cooldown_minutes().is_some()
        && quota
            .has_pending_settlement()
            .map_err(|_| "ledger_unreadable")?
    {
        return Err("ledger_unreadable");
    }
    // A crash or audit error may spend quota without a dispatch. Charge the
    // quota first so every reservation in the audit is already counted.
    append_durable(&quota.day(today), &[1]).map_err(|_| "ledger_unwritable")?;
    quota
        .advance_latest(now.max(latest.unwrap_or(now)))
        .map_err(|_| "ledger_unwritable")?;
    let mut reservation = record.clone();
    reservation.result = "reserved".into();
    reservation.status = RESERVATION_STATUS.into();
    append_ledger(ledger, &reservation, now).map_err(|_| "ledger_unwritable")?;
    // Persist the fence before dispatch; only a durable settlement clears it.
    if action_spec.cooldown_minutes().is_some() {
        quota.begin_dispatch().map_err(|_| "ledger_unwritable")?;
    }
    *in_flight += 1;
    drop(in_flight);
    Ok(InFlightReservation(count))
}

/// Quota files contain no refusal rows or argument payloads. Today's file has
/// one byte per reservation, so its length is the UTC cap usage. The clock
/// journal appends a high-water timestamp for each reservation and settlement,
/// so its final entry suffices even across midnight or clock rollback. Neither
/// lookup depends on the amount of history, and both files are append-only.
struct QuotaFiles(PathBuf);

impl QuotaFiles {
    const TIMESTAMP_BYTES: usize = 12;

    fn new(ledger: &Path, requester: &str, grant: &str) -> Self {
        // The length prefix makes the pair unambiguous; the digest is a
        // fixed-length filename independent of requester characters.
        let mut hash = Sha256::new();
        hash.update((requester.len() as u64).to_be_bytes());
        hash.update(requester.as_bytes());
        hash.update(grant.as_bytes());
        Self(
            ledger
                .with_file_name("device-action-quota")
                .join(format!("{:x}", hash.finalize())),
        )
    }

    fn day(&self, today: NaiveDate) -> PathBuf {
        self.0.join(today.to_string())
    }

    fn used(&self, today: NaiveDate) -> io::Result<u64> {
        open_optional(&self.day(today))?.map_or(Ok(0), |file| file.metadata().map(|m| m.len()))
    }

    fn latest(&self) -> io::Result<Option<DateTime<Utc>>> {
        let Some(mut file) = open_optional(&self.0.join("latest"))? else {
            return Ok(None);
        };
        let size = file.metadata()?.len();
        if size == 0 || size % Self::TIMESTAMP_BYTES as u64 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incomplete quota timestamp",
            ));
        }
        let mut seconds = [0; 8];
        let mut nanos = [0; 4];
        file.seek(SeekFrom::End(-(Self::TIMESTAMP_BYTES as i64)))?;
        file.read_exact(&mut seconds)?;
        file.read_exact(&mut nanos)?;
        DateTime::from_timestamp(i64::from_be_bytes(seconds), u32::from_be_bytes(nanos))
            .map(Some)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid quota timestamp"))
    }

    fn has_pending_settlement(&self) -> io::Result<bool> {
        open_optional(&self.0.join("pending")).map(|file| file.is_some())
    }

    fn finish_settlement(&self, ts: DateTime<Utc>) -> io::Result<()> {
        let last = self.latest()?;
        self.advance_latest(ts.max(last.unwrap_or(ts)))?;
        self.clear_pending()
    }

    fn begin_dispatch(&self) -> io::Result<()> {
        if let Err(error) = append_durable(&self.0.join("pending"), &[]) {
            // No dispatch is possible on this path. Do not strand a visible
            // fence left behind by a failed durability barrier.
            let _ = self.clear_pending();
            return Err(error);
        }
        Ok(())
    }

    fn clear_pending(&self) -> io::Result<()> {
        match fs::remove_file(self.0.join("pending")) {
            Ok(()) => sync_parent_directory(&self.0),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn advance_latest(&self, ts: DateTime<Utc>) -> io::Result<()> {
        let mut entry = [0; Self::TIMESTAMP_BYTES];
        entry[..8].copy_from_slice(&ts.timestamp().to_be_bytes());
        entry[8..].copy_from_slice(&ts.timestamp_subsec_nanos().to_be_bytes());
        append_durable(&self.0.join("latest"), &entry)
    }
}

fn open_optional(path: &Path) -> io::Result<Option<File>> {
    match File::open(path) {
        Ok(file) if file.metadata()?.is_file() => Ok(Some(file)),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a ledger file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn append_durable(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = open_append(path)?;
    file.write_all(bytes)?;
    sync_append(path, &file)
}

fn open_append(path: &Path) -> io::Result<File> {
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(path)
}

fn sync_append(path: &Path, file: &File) -> io::Result<()> {
    ledger_sync_fault("file")?;
    file.sync_all()?;
    // Include newly created ancestors and retry the namespace barrier even
    // when a previous failed append left the file and directories visible.
    for directory in path
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        sync_parent_directory(directory)?;
    }
    Ok(())
}

/// Serialize audit appends across rooms. Preserve any torn tail as evidence
/// and start the next JSON record on a fresh line.
static LEDGER_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn append_ledger(path: &Path, record: &DeviceActionRecord, ts: DateTime<Utc>) -> io::Result<()> {
    let mut line = record.line(ts).to_string().into_bytes();
    line.push(b'\n');
    let _serialized = LEDGER_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let mut file = open_append(path)?;
    if file.metadata()?.len() != 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            line.insert(0, b'\n');
        }
    }
    file.write_all(&line)?;
    sync_append(path, &file)
}

/// Flush a directory entry to stable storage. On Unix, opening the directory
/// read-only and calling `sync_all` makes the new ledger's name durable; on
/// platforms without that guarantee the entry is already as durable as the
/// platform makes it.
#[cfg(unix)]
fn sync_parent_directory(directory: &Path) -> std::io::Result<()> {
    ledger_sync_fault("directory")?;
    std::fs::File::open(directory)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent_directory(_directory: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
thread_local! {
    static LEDGER_SYNC_FAULT: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

/// Test-only fault injection for the file and directory durability barriers.
#[cfg(test)]
fn ledger_sync_fault(barrier: &'static str) -> std::io::Result<()> {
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
fn ledger_sync_fault(_barrier: &'static str) -> std::io::Result<()> {
    Ok(())
}

/// Persist settlement time under the same key lock used by admission. Refused
/// calls write audit evidence only, including when a reservation was refused
/// after its quota writes (such as a failed audit sync or revoked authority).
fn record_ledger(path: Option<&Path>, record: &DeviceActionRecord) {
    let Some(path) = path else { return };
    let ts = Utc::now();
    if matches!(record.status.as_str(), "ok" | "failed") {
        let grant = record.grant();
        let count = reservation_count(&record.requester, &grant);
        let _in_flight = count.lock().unwrap_or_else(|poison| poison.into_inner());
        let quota = QuotaFiles::new(path, &record.requester, &grant);
        if let Err(error) = quota.finish_settlement(ts) {
            tracing::warn!(%error, "device action quota settlement failed");
        }
    }
    if let Err(error) = append_ledger(path, record, ts) {
        tracing::warn!(path = %path.display(), %error, "device action ledger append failed");
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct LedgerUnreadable;

fn legacy_usage(
    ledger: &Path,
    today: NaiveDate,
    requester: &str,
    grant: &str,
) -> Result<LedgerUsage, LedgerUnreadable> {
    match open_optional(&ledger.with_file_name(LEGACY_LEDGER_FILE)).map_err(|_| LedgerUnreadable)? {
        Some(file) => usage_from_reader(file, today, requester, grant),
        None => Ok(LedgerUsage::default()),
    }
}

/// The old audit is read-only. Stream its quota fields, ignoring args and
/// reasons, so even a large valid legacy refusal cannot exhaust a global
/// replay limit. Only the queried key contributes IDs or quota usage.
fn usage_from_reader(
    reader: impl Read,
    today: NaiveDate,
    requester: &str,
    grant: &str,
) -> Result<LedgerUsage, LedgerUnreadable> {
    #[derive(serde::Deserialize)]
    struct LegacyRow {
        ts: Option<String>,
        requester: Option<String>,
        grant: Option<String>,
        status: Option<String>,
        attempt_id: Option<String>,
    }

    let mut usage = LedgerUsage::default();
    let mut reserved_ids = HashSet::new();
    let mut settled_today = HashSet::new();
    let rows =
        serde_json::Deserializer::from_reader(io::BufReader::new(reader)).into_iter::<LegacyRow>();
    for row in rows {
        let row = match row {
            Ok(row) => row,
            // An incomplete terminal append could never have confirmed a
            // reservation. Syntax and I/O errors elsewhere fail closed.
            Err(error) if error.is_eof() => break,
            Err(_) => return Err(LedgerUnreadable),
        };
        if row.requester.as_deref() != Some(requester) || row.grant.as_deref() != Some(grant) {
            continue;
        }
        let status = row.status.as_deref();
        if !matches!(status, Some(RESERVATION_STATUS | "ok" | "failed")) {
            continue;
        }
        let ts = row
            .ts
            .and_then(|ts| DateTime::parse_from_rfc3339(&ts).ok())
            .ok_or(LedgerUnreadable)?
            .with_timezone(&Utc);
        if status == Some(RESERVATION_STATUS) {
            reserved_ids.extend(row.attempt_id);
            if ts.date_naive() == today {
                usage.used += 1;
            }
        } else if ts.date_naive() == today {
            if let Some(id) = row.attempt_id {
                settled_today.insert(id);
            } else {
                usage.used += 1;
            }
        }
        usage.last = Some(usage.last.map_or(ts, |previous| previous.max(ts)));
    }
    // A standalone settlement from older versions counts. Paired rows
    // count once on the reservation day, even across midnight.
    usage.used += settled_today.difference(&reserved_ids).count() as u64;
    Ok(usage)
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

/// Runs the fixed argv on a device. Tests substitute a recording runner.
#[async_trait]
trait DeviceRunner: Send + Sync {
    async fn run(
        &self,
        alias: &str,
        identity_file: &Path,
        argv: &[String],
        cancellation: &CancellationToken,
    ) -> Result<SshOutput, SshError>;
}

struct SshRunner;

#[async_trait]
impl DeviceRunner for SshRunner {
    async fn run(
        &self,
        alias: &str,
        identity_file: &Path,
        argv: &[String],
        cancellation: &CancellationToken,
    ) -> Result<SshOutput, SshError> {
        ssh::run(alias, identity_file, argv, cancellation).await
    }
}

fn truncate(text: &str) -> String {
    let mut out: String = text.chars().take(MAX_OUTPUT_CHARS).collect();
    if text.chars().count() > MAX_OUTPUT_CHARS {
        out.push_str("…[truncated]");
    }
    out
}

// ---------------------------------------------------------------------------
// Decision
// ---------------------------------------------------------------------------

/// Fixed result codes. These are the only strings a `result` ever holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Allowed,
    DeviceFailed,
    /// ssh could not start, connect, or finish in time. The command may or may
    /// not have run; the operator has to look.
    TransportFailed,
    /// The tool future was dropped mid-ssh (operator cancel or a shorter tool
    /// timeout). The command may or may not have taken effect.
    Interrupted,
    Refused(&'static str),
}

impl Outcome {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::DeviceFailed => "device_failed",
            Self::TransportFailed => "transport_failed",
            Self::Interrupted => "interrupted",
            Self::Refused(code) => code,
        }
    }

    fn status(self) -> &'static str {
        match self {
            Self::Allowed => "ok",
            Self::DeviceFailed | Self::TransportFailed | Self::Interrupted => "failed",
            Self::Refused(_) => "refused",
        }
    }

    /// The tool error for a refusal: the fixed code plus what to do about it.
    fn refusal(self) -> String {
        let code = self.as_str();
        let advice = match self {
            Self::Refused("device_grant_required") => {
                "this room has not granted that device action. Ask the room operator for the grant."
            }
            Self::Refused("reason_required") => {
                "`reason` is required for this action: state why, in one or two sentences."
            }
            Self::Refused("reason_too_long") => "`reason` is too long: shorten it.",
            Self::Refused("daily_cap_reached") => {
                "this action has used its daily cap. It resets at 00:00 UTC; do not retry."
            }
            Self::Refused("cooldown_active") => {
                "this action is still running or cooling down. Do not retry yet."
            }
            Self::Refused("ledger_unreadable") => {
                "the device action ledger could not be read to its end, so the daily cap \
                 and cooldown cannot be checked. Nothing ran. Tell the operator; do not retry."
            }
            Self::Refused("ledger_unwritable") => {
                "the device action ledger could not be written to stable storage, so this \
                 attempt could not be counted. Nothing ran. Tell the operator; do not retry."
            }
            Self::Refused("authority_changed") => {
                "this agent's room authority changed, so nothing ran. Stop and report."
            }
            Self::Refused("invalid_target") => {
                "`device` and `action` must be registry names from the granted list. Nothing ran."
            }
            Self::Refused("invalid_argument") => {
                "an argument failed its rule. Check the granted list; nothing ran."
            }
            _ => "the device action did not run",
        };
        format!("{code}: {advice}")
    }
}

/// Everything one device tool is bound to.
struct DeviceToolBinding {
    pub(crate) state: AppState,
    pub(crate) admission: Arc<RoomAgentAdmission>,
    /// The device registry as it stood at admission: aliases, keys and argv
    /// stay fixed for the turn, so an operator edit mid-turn cannot change
    /// what a running turn sends. The next turn reads the edit.
    pub(crate) registry: Arc<DeviceRegistry>,
    /// The device grants the binding held when the turn was admitted. It only
    /// decides which actions the tool offers; every call re-checks the live
    /// binding.
    pub(crate) grants: Vec<String>,
    pub(crate) ledger: Option<PathBuf>,
    runner: Arc<dyn DeviceRunner>,
}

/// The live authority for one call: the binding is still current and holds
/// the grant. The requester is the binding's agent member id; the model has no
/// say in it.
struct Authorized {
    requester: String,
}

impl DeviceToolBinding {
    /// Re-check the live binding against the admitted generation and digest,
    /// and this turn's own cancellation: an issued capability shares the
    /// turn's lifetime, so a cancelled turn holds no device authority even
    /// while the store still reports its binding current.
    fn authorize(&self, grant: &str) -> Result<Authorized, Outcome> {
        if self.admission.operation_cancel.is_cancelled() {
            return Err(Outcome::Refused("authority_changed"));
        }
        if !self.grants.iter().any(|held| held == grant) {
            return Err(Outcome::Refused("device_grant_required"));
        }
        let admission = self.admission.as_ref();
        let (room, member, generation) = (
            &admission.room,
            &admission.agent_member_id,
            admission.generation,
        );
        let digest = admission.package.definition_digest.as_str();
        let current = crate::persistent_rooms::with_rooms(&self.state, |store| {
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
        .ok_or(Outcome::Refused("authority_changed"))?;
        if !current
            .effective_capabilities()
            .iter()
            .any(|held| held == grant)
        {
            return Err(Outcome::Refused("device_grant_required"));
        }
        Ok(Authorized {
            requester: current.agent_member_id,
        })
    }

    /// Decide and run one attempt. Every path records exactly once and returns
    /// its outcome; `Err` carries the record of a refusal so the caller can
    /// read the fixed code without a second source of truth.
    ///
    /// The `device` and `action` labels are reduced to a slug or the fixed
    /// `unknown` placeholder before the record exists, so whatever the model
    /// wrote can only reach the ledger and the room as a registry-shaped name
    /// or that placeholder. A label that is not a slug is refused outright as
    /// `invalid_target`: no registry declares it, and no grant can name it.
    async fn attempt(
        &self,
        device: &str,
        action: &str,
        args: &Value,
        reason: &str,
    ) -> Result<(Outcome, Option<String>), Outcome> {
        let started = Instant::now();
        let (device, action) = (Label::parse(device), Label::parse(action));
        let record = DeviceActionRecord {
            attempt_id: uuid::Uuid::new_v4().to_string(),
            requester: self.admission.agent_member_id.clone(),
            room: self.admission.room.as_str().to_string(),
            device: DeviceActionRecord::checked(device.clone()),
            action: DeviceActionRecord::checked(action.clone()),
            args: AuditArgs::from_input(args),
            reason: String::new(),
            result: String::new(),
            status: String::new(),
            duration_ms: 0,
        };
        // From here the attempt is live: if the future is dropped while ssh
        // runs (operator cancel, a shorter tool timeout), the guard records an
        // `interrupted` attempt on the way out. The command may already have
        // taken effect, so the room and the ledger must not fall silent.
        let mut guard = AttemptGuard {
            binding: self,
            record: Some(record),
            started,
            reservation: None,
        };
        let decided = if device == Label::Unknown || action == Label::Unknown {
            // Not a registry-shaped label: no grant can name it and no
            // lookup is attempted. Nothing of it reaches ssh, the ledger
            // or the room beyond the fixed placeholder.
            Err(Outcome::Refused("invalid_target"))
        } else {
            let record = guard
                .record
                .as_mut()
                .expect("record is present until settled");
            // The refusal-shaped early returns of `do_run` are one
            // settled outcome; the run path returns its own triple.
            do_run(
                self,
                &DeviceActionRecord::checked(device.clone()),
                &DeviceActionRecord::checked(action.clone()),
                args,
                reason,
                record,
                &mut guard.reservation,
            )
            .await
        };
        let (outcome, output) = match decided {
            Ok(run) => run,
            Err(outcome) => (outcome, None),
        };
        guard.settle(outcome);
        match outcome {
            Outcome::Refused(_) => Err(outcome),
            _ => Ok((outcome, output)),
        }
    }

    /// Ledger first, then the room line, then the wake. All best-effort: the
    /// decision was already made, and a closed room must not turn it into an
    /// error. The wake is published only after `with_rooms` has returned, so
    /// the allocating transaction has committed and the store guard is released.
    fn record(&self, record: &DeviceActionRecord) {
        record_ledger(self.ledger.as_deref(), record);
        let line = record.room_line();
        let room = self.admission.room.clone();
        let committed = crate::persistent_rooms::with_rooms(&self.state, |store| {
            store.append_message_threaded(
                &room,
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
            crate::persistent_rooms::publish_room_wake(&self.state, &room, &message);
        }
    }
}

/// Owns one live attempt's record. A settled attempt records once; an attempt
/// whose future is dropped before it settles records `interrupted` on drop,
/// so a cancelled turn still leaves a room line and a ledger row for a command
/// that may have run.
struct AttemptGuard<'a> {
    binding: &'a DeviceToolBinding,
    record: Option<DeviceActionRecord>,
    /// When the attempt began: every settled or interrupted row reports the
    /// time the attempt took, ssh included.
    started: Instant,
    /// Held through settlement, including the ledger write in `Drop`.
    reservation: Option<InFlightReservation>,
}

impl AttemptGuard<'_> {
    fn settle(&mut self, outcome: Outcome) {
        let Some(mut record) = self.record.take() else {
            return;
        };
        record.duration_ms = self.started.elapsed().as_millis() as u64;
        record.result = outcome.as_str().to_string();
        record.status = outcome.status().to_string();
        self.binding.record(&record);
    }
}

impl Drop for AttemptGuard<'_> {
    fn drop(&mut self) {
        let Some(mut record) = self.record.take() else {
            return;
        };
        record.duration_ms = self.started.elapsed().as_millis() as u64;
        // Nothing had been reserved and nothing was sent: the attempt was
        // dropped before ssh. Record the refusal-shaped outcome that was in
        // flight as an interruption, never as a success.
        if self.reservation.is_none() {
            record.result = "interrupted".into();
            record.status = "refused".into();
        } else {
            record.result = Outcome::Interrupted.as_str().into();
            record.status = Outcome::Interrupted.status().into();
        }
        self.binding.record(&record);
    }
}

struct DeviceActionTool {
    binding: Arc<DeviceToolBinding>,
    description: String,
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
                    "description": "Why you are running this action, in one or two sentences."
                }
            },
            "required": ["device", "action"],
            "additionalProperties": false
        })
    }

    /// A device action is permission-requiring whenever any action the tool
    /// offers writes. The room grant only widens what the binding may ask for;
    /// it never stands in for the ordinary permission-mode gate, so in the
    /// default Automatic mode a `writes = true` action still waits for the
    /// operator's approval like any other mutating tool. A binding holding
    /// only read actions is a read-only tool.
    fn requires_permission(&self) -> bool {
        self.binding
            .grants
            .iter()
            .filter_map(|grant| self.binding.registry.action_for_grant(grant))
            .any(DeviceActionSpec::writes)
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let text = |key: &str| args.get(key).and_then(Value::as_str);
        let device = text("device").unwrap_or_default();
        let action = text("action").unwrap_or_default();
        let reason = text("reason").unwrap_or_default();
        let args = args.get("args").unwrap_or(&Value::Null);
        let outcome = self.binding.attempt(device, action, args, reason).await;
        match outcome {
            Ok((outcome, output)) => Ok(AgentToolResult::text(format!(
                "{}\n{}",
                json!({
                    "status": outcome.status(),
                    "result": outcome.as_str(),
                    "device": device,
                    "action": action,
                }),
                output.unwrap_or_default()
            ))),
            Err(outcome) => Err(outcome.refusal()),
        }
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
    device_tool(DeviceToolBinding {
        state,
        admission: Arc::new(admission.clone()),
        registry: admission.device_registry.clone(),
        grants: admission.device_action_grants.clone(),
        ledger: ledger_path(),
        runner: Arc::new(SshRunner),
    })
}

/// Build the one device tool, or `None` when the binding holds no grant the
/// registry declares.
fn device_tool(binding: DeviceToolBinding) -> Option<SharedTool> {
    let granted: Vec<_> = binding
        .grants
        .iter()
        .filter_map(|grant| binding.registry.action_for_grant(grant))
        .collect();
    let description = describe(&granted);
    (!granted.is_empty()).then(|| {
        Arc::new(DeviceActionTool {
            binding: Arc::new(binding),
            description,
        }) as SharedTool
    })
}

/// Decide and run one attempt in a fixed order, so that nothing reaches ssh
/// before every refusal has had its chance:
///
/// 1. the live binding is current and holds this exact grant;
/// 2. the registry declares the action (an undeclared grant grants nothing);
/// 3. the reason, when the action requires one, is present and bounded;
/// 4. every argument passes its rule and the fixed argv is built;
/// 5. the day's cap, if configured, and the cooldown, if configured, are
///    checked and the reservation is written durably. The reservation stays
///    active per (requester, grant) until the attempt has been recorded;
/// 6. the authority is re-checked immediately before the side effect, and
///    once more against this turn's cancellation.
///
/// A device command failure is reported once; it is never retried.
#[allow(clippy::too_many_arguments)]
async fn do_run(
    binding: &DeviceToolBinding,
    device: &str,
    action: &str,
    args: &Value,
    reason: &str,
    record: &mut DeviceActionRecord,
    reservation: &mut Option<InFlightReservation>,
) -> Result<(Outcome, Option<String>), Outcome> {
    let requester = binding.authorize(&record.grant())?;
    let device_spec = binding
        .registry
        .device(device)
        .ok_or(Outcome::Refused("device_grant_required"))?;
    let action_spec = device_spec
        .action(action)
        .ok_or(Outcome::Refused("device_grant_required"))?;
    record.requester = requester.requester;
    let reason = reason.trim();
    if reason.chars().count() > MAX_REASON_CHARS {
        return Err(Outcome::Refused("reason_too_long"));
    }
    let supplied_reason = (!reason.is_empty()).then_some(reason);
    action_spec.validate_reason(supplied_reason).map_err(|_| {
        Outcome::Refused(if supplied_reason.is_none() {
            "reason_required"
        } else {
            "invalid_reason"
        })
    })?;
    let argv = build_argv(action_spec, args, &record.requester)?;
    *reservation =
        Some(reserve(binding.ledger.as_deref(), action_spec, record).map_err(Outcome::Refused)?);
    // A revocation during validation must not slip through. This is still
    // before dispatch, so the pending completion fence is no longer needed.
    if let Err(outcome) = binding.authorize(&record.grant()) {
        if let Some(ledger) = binding.ledger.as_deref() {
            let grant = record.grant();
            let count = reservation_count(&record.requester, &grant);
            let _locked = count.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Err(error) = QuotaFiles::new(ledger, &record.requester, &grant).clear_pending() {
                tracing::warn!(%error, "device action pre-dispatch fence cleanup failed");
            }
        }
        return Err(outcome);
    }
    record.reason = reason.to_string();
    let run = binding
        .runner
        .run(
            &device_spec.ssh_alias,
            Path::new(&device_spec.identity_file),
            &argv,
            &binding.admission.operation_cancel,
        )
        .await;
    let (outcome, output) = match run {
        Ok(run) => {
            let mut output = truncate(&String::from_utf8_lossy(&run.stdout));
            if !run.stderr.is_empty() {
                output.push_str("\nstderr: ");
                output.push_str(&truncate(&run.stderr));
                output.push('\n');
            }
            (Outcome::Allowed, Some(output))
        }
        Err(SshError::Failed { status, diagnostic }) => (
            Outcome::DeviceFailed,
            Some(format!(
                "exit code {}\n{}",
                status.unwrap_or(-1),
                truncate(&diagnostic)
            )),
        ),
        Err(SshError::Cancelled) => (Outcome::Interrupted, None),
        Err(_) => (Outcome::TransportFailed, None),
    };
    Ok((outcome, output))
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
    action.build_argv(&named, requester).map_err(|_| invalid)
}

/// The catalog the model reads: granted actions, their arguments, caps, and
/// whether a reason is required.
fn describe(granted: &[&DeviceActionSpec]) -> String {
    let mut lines = String::from(
        "Run one fixed, operator-declared command on a device this room has granted you. \
         You never write the command: choose `device` and `action` below and pass the declared \
         arguments in `args`. Every call is logged under your agent id; a failure is reported once \
         and is never retried. Granted actions:",
    );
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
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::{RoomKey, RoomParticipant};
    use ocean_store::RoomStore;

    const REGISTRY: &str = r#"
        [devices.adb-rail]
        ssh_alias = "adb-rail"
        identity_file = "/keys/ocean-adb-rail"

        [[devices.adb-rail.actions]]
        name = "kill_switch"
        argv = ["rail", "operator", "kill-switch", "{state}", "--requester", "{requester}"]
        reason_required = true
        daily_cap = 2
        cooldown_minutes = 5
        writes = true
        [[devices.adb-rail.actions.arg]]
        name = "state"
        one_of = ["on", "off"]
        "#;

    #[test]
    fn tool_arguments_cannot_supply_the_requester() {
        let registry = DeviceRegistry::parse(REGISTRY).unwrap();
        let action = registry
            .action_for_grant("device:adb-rail:kill_switch")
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

    #[test]
    fn ledger_usage_counts_reservations_once_and_honours_the_cooldown() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 3).expect("date");
        let ledger = concat!(
            r#"{"ts":"2026-12-03T10:00:00Z","attempt_id":"a","requester":"rt-ops","grant":"device:adb-rail:kill_switch","status":"reserved"}"#,
            "\n",
            r#"{"ts":"2026-12-03T10:00:04Z","attempt_id":"a","requester":"rt-ops","grant":"device:adb-rail:kill_switch","status":"ok"}"#,
            "\n",
            // Another requester and another grant spend nothing of this one.
            r#"{"ts":"2026-12-03T10:01:00Z","attempt_id":"b","requester":"other","grant":"device:adb-rail:kill_switch","status":"reserved"}"#,
            "\n",
            r#"{"ts":"2026-12-03T10:02:00Z","attempt_id":"c","requester":"rt-ops","grant":"device:adb-rail:status","status":"reserved"}"#,
            "\n",
            // A refusal never reached the device: it spends nothing.
            r#"{"ts":"2026-12-03T10:03:00Z","attempt_id":"d","requester":"rt-ops","grant":"device:adb-rail:kill_switch","status":"refused","result":"cooldown_active"}"#,
            "\n",
            // Before midnight UTC the cap resets, but the cooldown clock keeps running.
            r#"{"ts":"2026-12-02T23:59:00Z","attempt_id":"e","requester":"rt-ops","grant":"device:adb-rail:kill_switch","status":"reserved"}"#,
            "\n",
            // An incomplete final append never confirmed another reservation.
            r#"{"ts":"2026-12-03T10:04:00Z","status":"reser"#,
        );
        let usage = usage_from_reader(
            ledger.as_bytes(),
            today,
            "rt-ops",
            "device:adb-rail:kill_switch",
        )
        .expect("readable");
        assert_eq!(usage.used, 1, "only today's reservation counts");
        assert_eq!(
            usage.last.map(|t| t.to_rfc3339()),
            Some("2026-12-03T10:00:04+00:00".to_string())
        );
        // A ledger that cannot be read to its end proves no headroom.
        struct Broken;
        impl std::io::Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("io error"))
            }
        }
        assert_eq!(
            usage_from_reader(Broken, today, "rt-ops", "device:adb-rail:kill_switch"),
            Err(LedgerUnreadable)
        );
        // A ledger no attempt ever reached proves headroom.
        assert_eq!(
            usage_from_reader(
                "".as_bytes(),
                today,
                "rt-ops",
                "device:adb-rail:kill_switch"
            ),
            Ok(LedgerUsage::default())
        );
    }

    /// A reader over `(timestamp, attempt id, status)` rows for one requester and grant.
    fn usage_of_rows(rows: &[(&str, &str, &str)], today: NaiveDate) -> LedgerUsage {
        let ledger: String = rows
            .iter()
            .map(|(ts, id, status)| {
                format!(
                    r#"{{"ts":"{ts}","attempt_id":"{id}","requester":"rt-ops","grant":"device:adb-rail:kill_switch","status":"{status}"}}"#
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        usage_from_reader(
            ledger.as_bytes(),
            today,
            "rt-ops",
            "device:adb-rail:kill_switch",
        )
        .expect("readable")
    }

    #[test]
    fn settled_row_dates_the_attempt_even_when_it_adds_no_count() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 3).expect("date");
        // An action that ran longer than its cooldown: the settled row, not
        // the reservation, is the latest attempt, or it could start again the
        // moment it finished.
        let usage = usage_of_rows(
            &[
                ("2026-12-03T10:00:00Z", "a", "reserved"),
                ("2026-12-03T10:01:05Z", "a", "ok"),
            ],
            today,
        );
        assert_eq!(usage.used, 1, "a reserved attempt is counted once");
        assert_eq!(
            usage.last.map(|t| t.to_rfc3339()),
            Some("2026-12-03T10:01:05+00:00".to_string())
        );
        // A failed run reached the device all the same: it spent the cap and
        // it starts the cooldown.
        let usage = usage_of_rows(
            &[
                ("2026-12-03T10:00:00Z", "a", "reserved"),
                ("2026-12-03T10:00:04Z", "a", "failed"),
            ],
            today,
        );
        assert_eq!(usage.used, 1);
        assert_eq!(
            usage.last.map(|t| t.to_rfc3339()),
            Some("2026-12-03T10:00:04+00:00".to_string())
        );
        // Out-of-order rows still take the latest time, and never count a
        // reserved attempt twice.
        let usage = usage_of_rows(
            &[
                ("2026-12-03T10:00:04Z", "a", "ok"),
                ("2026-12-03T10:00:00Z", "a", "reserved"),
            ],
            today,
        );
        assert_eq!(usage.used, 1, "a reservation counts once in either order");
        assert_eq!(
            usage.last.map(|t| t.to_rfc3339()),
            Some("2026-12-03T10:00:04+00:00".to_string())
        );
        // A reservation before midnight whose settled row lands after it: the
        // cap resets with the UTC day and the attempt is not counted twice,
        // while the cooldown is dated by the settled row.
        let usage = usage_of_rows(
            &[
                ("2026-12-02T23:59:58Z", "a", "reserved"),
                ("2026-12-03T00:00:03Z", "a", "ok"),
            ],
            today,
        );
        assert_eq!(usage.used, 0, "yesterday's reservation is not today's");
        assert_eq!(
            usage.last.map(|t| t.to_rfc3339()),
            Some("2026-12-03T00:00:03+00:00".to_string())
        );
        // A refusal touches neither the count nor the timestamp.
        let usage = usage_of_rows(
            &[
                ("2026-12-03T10:00:04Z", "a", "ok"),
                ("2026-12-03T10:05:00Z", "b", "refused"),
            ],
            today,
        );
        assert_eq!(usage.used, 1, "only the standalone settlement counts");
        assert_eq!(
            usage.last.map(|t| t.to_rfc3339()),
            Some("2026-12-03T10:00:04+00:00".to_string())
        );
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
            requester: "rt-ops".into(),
            room: "rt-hq".into(),
            device: "adb-rail".into(),
            action: "kill_switch".into(),
            args: AuditArgs::from_input(&json!({ "state": "on" })),
            reason: "drill".into(),
            result: result.into(),
            status: status.into(),
            duration_ms: 0,
        }
    }

    #[test]
    fn audit_args_keep_only_bounded_shape_and_slug_names() {
        let payload = "private payload\n".repeat(100_000);
        let mut args = json!({
            "state": {"nested": [{"inside": &payload}]},
            "extra": [false, 1, {"inside": &payload}],
            "under_score": &payload,
            "control\nkey": true,
            (&payload): null,
        });
        let mut record = record_of("refused", "invalid_argument");
        record.args = AuditArgs::from_input(&args);
        let row = record.line(Utc::now());
        assert_eq!(
            row["args"],
            json!({"kind": "object", "names": ["extra", "state", "under_score"], "omitted_names": true})
        );
        assert_eq!(row["reason"], "");
        assert!(!record.room_line().contains("inside"));
        assert!(record.room_line().contains("state"));
        assert!(!record.room_line().contains("private payload"));
        for index in 0..32 {
            let key = format!("a-{index:02}-{}", "b".repeat(59));
            assert_eq!(key.len(), 64);
            args.as_object_mut().unwrap().insert(key, Value::Null);
        }
        record.args = AuditArgs::from_input(&args);
        let summary = json!(record.args);
        assert_eq!(summary["names"].as_array().unwrap().len(), 16);
        assert_eq!(summary["omitted_names"], true);
        assert!(summary.to_string().len() < 1152);
        for (input, kind) in [
            (json!(payload), "string"),
            (json!([args]), "array"),
            (json!(f64::MAX), "number"),
            (json!(true), "boolean"),
            (Value::Null, "null"),
        ] {
            assert_eq!(
                json!(AuditArgs::from_input(&input)),
                json!({"kind": kind, "names": [], "omitted_names": false})
            );
        }
    }

    #[test]
    fn refusal_volume_leaves_an_unrelated_quota_enforceable_after_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(LEDGER_FILE);
        let refusal = record_of("refused", "invalid_argument");
        let now = Utc::now();
        record_ledger(Some(&ledger), &refusal);
        assert!(
            !QuotaFiles::new(&ledger, &refusal.requester, &refusal.grant())
                .0
                .exists()
        );
        let mut old_refusal = refusal.line(now);
        old_refusal["args"] = json!({"oversized": ["x".repeat(512)]});
        // Batch-write the same refusal evidence without 20,000 fsyncs.
        let burst = format!("{old_refusal}\n").repeat(20_001);
        assert!(burst.len() > 8 * 1024 * 1024);
        fs::write(ledger.with_file_name(LEGACY_LEDGER_FILE), &burst).unwrap();
        let mut audit = OpenOptions::new().append(true).open(&ledger).unwrap();
        let audit_line = format!("{}\n", refusal.line(now));
        let repetitions = (8 * 1024 * 1024 / audit_line.len()).max(20_000) + 1;
        audit
            .write_all(audit_line.repeat(repetitions).as_bytes())
            .unwrap();
        drop(audit);

        let registry = DeviceRegistry::parse(&REGISTRY.replace("kill_switch", "pause")).unwrap();
        let mut other = record_of("reserved", "reserved");
        other.requester = "another-agent".into();
        other.action = "pause".into();
        let grant = other.grant();
        let action = registry.action_for_grant(&grant).unwrap();
        drop(reserve(Some(&ledger), action, &other).expect("unrelated request can reserve"));

        let reopened = QuotaFiles::new(&ledger, &other.requester, &grant);
        let reserved_at = reopened.latest().unwrap().unwrap();
        assert_eq!(reopened.used(reserved_at.date_naive()).unwrap(), 1);
        assert_eq!(
            reopened
                .used(reserved_at.date_naive().succ_opt().unwrap())
                .unwrap(),
            0
        );
        assert!(matches!(
            reserve(Some(&ledger), action, &other),
            Err("cooldown_active")
        ));

        // A legacy reservation still contributes to the cap after the upgrade.
        let mut old = OpenOptions::new()
            .append(true)
            .open(ledger.with_file_name(LEGACY_LEDGER_FILE))
            .unwrap();
        let mut legacy_reservation = other.clone();
        legacy_reservation.attempt_id = uuid::Uuid::new_v4().to_string();
        writeln!(old, "{}", legacy_reservation.line(reserved_at)).unwrap();
        assert!(matches!(
            reserve(Some(&ledger), action, &other),
            Err("daily_cap_reached")
        ));
    }

    #[test]
    fn quota_survives_an_audit_failure_before_dispatch() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(LEDGER_FILE);
        fs::create_dir(&ledger).expect("block audit append");
        let record = record_of("reserved", "reserved");
        let registry = DeviceRegistry::parse(REGISTRY).unwrap();
        let grant = record.grant();
        let action = registry.action_for_grant(&grant).unwrap();
        assert!(matches!(
            reserve(Some(&ledger), action, &record),
            Err("ledger_unwritable")
        ));

        fs::remove_dir(&ledger).expect("restore audit availability");
        let reopened = QuotaFiles::new(&ledger, &record.requester, &grant);
        let reserved_at = reopened.latest().unwrap().unwrap();
        assert_eq!(reopened.used(reserved_at.date_naive()).unwrap(), 1);
        assert!(matches!(
            reserve(Some(&ledger), action, &record),
            Err("cooldown_active")
        ));
    }

    #[test]
    fn incomplete_quota_timestamp_refuses_only_its_own_key() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(LEDGER_FILE);
        let mut first = record_of("reserved", "reserved");
        let registry = DeviceRegistry::parse(REGISTRY).unwrap();
        let grant = first.grant();
        let action = registry.action_for_grant(&grant).unwrap();
        drop(reserve(Some(&ledger), action, &first).unwrap());
        let quota = QuotaFiles::new(&ledger, &first.requester, &grant);
        append_durable(&quota.0.join("latest"), &[0]).expect("simulate a torn append");
        assert!(matches!(
            reserve(Some(&ledger), action, &first),
            Err("ledger_unreadable")
        ));
        assert_eq!(quota.used(Utc::now().date_naive()).unwrap(), 1);
        first.requester = "another-agent".into();
        assert!(reserve(Some(&ledger), action, &first).is_ok());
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
        append_ledger(path, &record_of("reserved", "reserved"), Utc::now()).expect("created");
        append_ledger(path, &record_of("ok", "allowed"), Utc::now()).expect("appended");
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
        let error = append_ledger(&fresh, &record_of("reserved", "reserved"), Utc::now())
            .expect_err("an unconfirmed name is not a reservation");
        assert!(error.to_string().contains("directory"), "{error}");
        // The record was written and flushed; only its name is unconfirmed.
        assert_eq!(ledger_lines(&fresh).len(), 1);
        drop(_fault);

        // An existing ledger: the file barrier fails.
        let _fault = SyncFaultGuard::arm("file");
        let error = append_ledger(&fresh, &record_of("reserved", "reserved"), Utc::now())
            .expect_err("an unconfirmed write is not a reservation");
        assert!(error.to_string().contains("file"), "{error}");
        assert_eq!(ledger_lines(&fresh).len(), 2);
    }

    #[test]
    fn failed_settlement_keeps_a_durable_fence_after_writes_recover() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(LEDGER_FILE);
        let registry = DeviceRegistry::parse(REGISTRY).unwrap();
        let mut first = record_of("reserved", "reserved");
        // Unique key so this fixture cannot share live counts with other tests.
        first.requester = uuid::Uuid::new_v4().to_string();
        let grant = first.grant();
        let action = registry.action_for_grant(&grant).unwrap();
        let active = reserve(Some(&ledger), action, &first).unwrap();
        let quota = QuotaFiles::new(&ledger, &first.requester, &grant);
        let latest = quota.0.join("latest");
        fs::remove_file(&latest).unwrap();
        let earlier = Utc::now() - chrono::Duration::minutes(10);
        quota.advance_latest(earlier).unwrap();

        // Deterministic write failure, including under privileged test users:
        // preserve the old contents while making the latest path unwritable.
        let saved = quota.0.join("saved-latest");
        fs::rename(&latest, &saved).unwrap();
        fs::create_dir(&latest).unwrap();
        first.status = "ok".into();
        first.result = "allowed".into();
        record_ledger(Some(&ledger), &first);
        drop(active);
        assert_eq!(ledger_lines(&ledger).last().unwrap()["status"], "ok");
        fs::remove_dir(&latest).unwrap();
        fs::rename(&saved, &latest).unwrap();

        // Reopening uses only durable files, not a live failed-settlement flag.
        let reopened = QuotaFiles::new(&ledger, &first.requester, &grant);
        assert_eq!(reopened.latest().unwrap(), Some(earlier));
        assert!(reopened.has_pending_settlement().unwrap());
        assert!(matches!(
            reserve(Some(&ledger), action, &first),
            Err("ledger_unreadable")
        ));
        let mut unrelated = first.clone();
        unrelated.requester = uuid::Uuid::new_v4().to_string();
        assert!(reserve(Some(&ledger), action, &unrelated).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn settlement_sync_failure_keeps_fence_until_completion_is_durable() {
        for barrier in ["file", "directory"] {
            let tmp = tempfile::tempdir().unwrap();
            let quota = QuotaFiles::new(&tmp.path().join(LEDGER_FILE), "agent", "grant");
            append_durable(&quota.0.join("pending"), &[]).unwrap();
            let completed = Utc::now();
            let fault = SyncFaultGuard::arm(barrier);
            assert!(quota.finish_settlement(completed).is_err());
            drop(fault);
            assert!(quota.has_pending_settlement().unwrap());
            // Recovery must durably establish the completion timestamp, not
            // simply erase the fence or retry the device action.
            quota.finish_settlement(completed).unwrap();
            assert!(!quota.has_pending_settlement().unwrap());
            assert_eq!(quota.latest().unwrap(), Some(completed));
        }
    }

    #[test]
    fn actions_without_cooldown_do_not_require_settlement_before_readmission() {
        for cap in ["daily_cap = 2", ""] {
            let tmp = tempfile::tempdir().unwrap();
            let ledger = tmp.path().join(LEDGER_FILE);
            let registry = DeviceRegistry::parse(
                &REGISTRY
                    .replace("writes = true", "writes = false")
                    .replace("cooldown_minutes = 5", "")
                    .replace("daily_cap = 2", cap),
            )
            .unwrap();
            let mut record = record_of("reserved", "reserved");
            record.requester = uuid::Uuid::new_v4().to_string();
            let grant = record.grant();
            let action = registry.action_for_grant(&grant).unwrap();
            let first = reserve(Some(&ledger), action, &record).unwrap();
            let reopened = QuotaFiles::new(&ledger, &record.requester, &grant);
            assert!(!reopened.has_pending_settlement().unwrap());
            // No cooldown means overlap is allowed, and a crash without a
            // settlement must not introduce a permanent fence either.
            drop(reserve(Some(&ledger), action, &record).unwrap());
            drop(first);
            if cap.is_empty() {
                assert!(reserve(Some(&ledger), action, &record).is_ok());
            } else {
                assert!(matches!(
                    reserve(Some(&ledger), action, &record),
                    Err("daily_cap_reached")
                ));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn pre_dispatch_exits_clear_the_fence_without_refunding_quota() {
        let tmp = tempfile::tempdir().unwrap();
        let quota = QuotaFiles::new(&tmp.path().join(LEDGER_FILE), "agent", "grant");
        let today = Utc::now().date_naive();
        append_durable(&quota.day(today), &[1]).unwrap();
        for barrier in ["file", "directory"] {
            let fault = SyncFaultGuard::arm(barrier);
            assert!(quota.begin_dispatch().is_err());
            drop(fault);
            assert!(!quota.has_pending_settlement().unwrap());
        }
        quota.begin_dispatch().unwrap();
        // Authority recheck refused, so no command could have run.
        quota.clear_pending().unwrap();
        assert!(!quota.has_pending_settlement().unwrap());
        assert_eq!(quota.used(today).unwrap(), 1);
    }

    #[test]
    fn unfinished_dispatch_stays_fenced_after_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(LEDGER_FILE);
        let registry = DeviceRegistry::parse(REGISTRY).unwrap();
        let mut record = record_of("reserved", "reserved");
        record.requester = uuid::Uuid::new_v4().to_string();
        let grant = record.grant();
        let action = registry.action_for_grant(&grant).unwrap();
        drop(reserve(Some(&ledger), action, &record).unwrap());
        let reopened = QuotaFiles::new(&ledger, &record.requester, &grant);
        fs::remove_file(reopened.0.join("latest")).unwrap();
        reopened
            .advance_latest(Utc::now() - chrono::Duration::minutes(10))
            .unwrap();
        assert!(matches!(
            reserve(Some(&ledger), action, &record),
            Err("ledger_unreadable")
        ));
    }

    #[test]
    fn cooled_action_refuses_another_room_until_the_live_attempt_settles() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ledger = tmp.path().join(LEDGER_FILE);
        let registry = DeviceRegistry::parse(REGISTRY).unwrap();
        let action = registry
            .action_for_grant("device:adb-rail:kill_switch")
            .unwrap();
        let mut first = record_of("reserved", "reserved");
        let active = reserve(Some(&ledger), action, &first).expect("first reservation");

        // Move the reservation timestamp beyond the cooldown without waiting.
        let quota = QuotaFiles::new(&ledger, &first.requester, &first.grant());
        let earlier = Utc::now() - chrono::Duration::minutes(10);
        fs::remove_file(quota.0.join("latest")).expect("remove fixture timestamp");
        quota
            .advance_latest(earlier)
            .expect("backdate the reservation");

        let mut second = record_of("reserved", "reserved");
        second.room = "another-room".into();
        assert!(matches!(
            reserve(Some(&ledger), action, &second),
            Err("cooldown_active")
        ));

        first.status = "ok".into();
        first.result = "allowed".into();
        record_ledger(Some(&ledger), &first);
        drop(active);
        assert!(!quota.has_pending_settlement().unwrap());
        assert!(matches!(
            reserve(Some(&ledger), action, &second),
            Err("cooldown_active")
        ));
        fs::remove_file(quota.0.join("latest")).expect("remove fixture timestamp");
        quota
            .advance_latest(earlier)
            .expect("backdate the settlement");
        assert!(reserve(Some(&ledger), action, &second).is_ok());
    }

    /// A stub device that records every argv it is asked to run.
    struct RecordingRunner {
        runs: std::sync::Mutex<Vec<Vec<String>>>,
    }

    #[async_trait]
    impl DeviceRunner for RecordingRunner {
        async fn run(
            &self,
            _alias: &str,
            _identity_file: &Path,
            argv: &[String],
            _cancellation: &CancellationToken,
        ) -> Result<SshOutput, SshError> {
            self.runs.lock().unwrap().push(argv.to_vec());
            Ok(SshOutput {
                stdout: b"{}".to_vec(),
                stderr: String::new(),
                json: Some(json!({})),
            })
        }
    }

    /// One admitted device tool over a real bound agent, with `grants` held by
    /// the binding and its ledger at `ledger`.
    async fn admitted_tool(
        tmp: &tempfile::TempDir,
        grants: &[&str],
        ledger: Option<&Path>,
    ) -> (
        Result<ocean_runtime::AgentToolResult, String>,
        Arc<RecordingRunner>,
        Vec<String>,
    ) {
        let state = crate::tests::isolated_room_fixture_state(tmp);
        let agents = tmp.path().join("agents");
        // The package requests the grants, as `validate_capability_grants`
        // requires of every grant a binding may hold.
        let capabilities = grants
            .iter()
            .map(|grant| format!("\"{grant}\""))
            .collect::<Vec<_>>()
            .join(", ");
        crate::tests::write_agent_fixture(
            &agents,
            "builder",
            &format!("capabilities = [{capabilities}]\n"),
            None,
        );
        std::env::set_var("OCEAN_AGENTS_DIR", &agents);
        // The registry the daemon reads at admission.
        std::fs::write(
            state
                .runtime
                .config_dir()
                .join(super::super::registry::DEVICES_FILE),
            REGISTRY,
        )
        .expect("registry");
        let package = crate::room_agent_authority::resolve_package("builder").expect("package");
        let room = RoomKey::new("device-durability");
        crate::persistent_rooms::with_rooms(&state, |store| {
            store.create_in_workspace(
                room.clone(),
                "Devices",
                Some(crate::tests::canonical_test_workspace(tmp.path())),
                None,
                Utc::now(),
            )?;
            store.add_participant(
                &room,
                RoomParticipant {
                    id: "human".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Human".into(),
                },
                Utc::now(),
            )?;
            store.add_participant(
                &room,
                RoomParticipant {
                    id: "builder".into(),
                    kind: RoomParticipantKind::Agent,
                    display_name: "Builder".into(),
                },
                Utc::now(),
            )?;
            store.bootstrap_local_room_agent(
                &room,
                "human",
                RoomParticipant {
                    id: "builder".into(),
                    kind: RoomParticipantKind::Agent,
                    display_name: "Builder".into(),
                },
                "builder",
                "fixture-operator",
                Utc::now(),
            )?;
            store.authorize_room_agent(
                &room,
                ocean_store::AuthorizeAgentInput {
                    agent_member_id: "builder".into(),
                    agent_package_id: package.package_id.clone(),
                    agent_definition_digest: package.definition_digest.clone(),
                    agent_definition_revision: None,
                    display_name: "Builder".into(),
                    owner_member_id: "human".into(),
                    authorized_by: "fixture-operator".into(),
                    activation_policy: ocean_store::ActivationPolicy::ExplicitOnly,
                    context_policy: ocean_store::ContextPolicy::InvocationOnly,
                    memory_scope: ocean_store::MemoryScope::None,
                    requested_capabilities: package.requested_capabilities.clone(),
                    room_capability_grants: grants.iter().map(|grant| grant.to_string()).collect(),
                    decision_id: "authorize-device".into(),
                    request_digest: "authorize-device-digest".into(),
                },
                Utc::now(),
            )?;
            Ok::<_, ocean_store::RoomStoreError>(())
        })
        .expect("room-agent authority fixture");
        let (admission, _permit) = crate::room_agent_authority::admit_room_agent(
            &state,
            &room,
            "builder",
            "builder",
            crate::room_agent_authority::AdmissionTrigger::Explicit,
        )
        .await
        .expect("admitted");
        assert_eq!(
            admission.device_action_grants,
            grants
                .iter()
                .map(|grant| grant.to_string())
                .collect::<Vec<_>>(),
            "the admitted binding holds the declared device grants"
        );
        let runner = Arc::new(RecordingRunner {
            runs: std::sync::Mutex::new(Vec::new()),
        });
        let tool = device_tool(DeviceToolBinding {
            state: state.clone(),
            registry: admission.device_registry.clone(),
            admission: Arc::new(admission),
            grants: grants.iter().map(|grant| grant.to_string()).collect(),
            ledger: ledger.map(Path::to_path_buf),
            runner: runner.clone(),
        })
        .expect("the binding holds a device grant, so the tool exists");
        let result = tool
            .execute(
                "call-1",
                json!({
                    "device": "adb-rail",
                    "action": "kill_switch",
                    "args": { "state": "on" },
                    "reason": "drill"
                }),
            )
            .await;
        let room_rows =
            crate::persistent_rooms::with_rooms(&state, |store| store.transcript(&room, None))
                .expect("transcript");
        let recorded: Vec<String> = room_rows
            .iter()
            .filter(|row| row.body.starts_with("device action "))
            .map(|row| row.body.clone())
            .collect();
        (result, runner, recorded)
    }

    #[tokio::test]
    async fn ledger_sync_failure_refuses_the_attempt_and_never_runs_the_device() {
        use crate::tests::{TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&[
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
        ]);
        let tmp = tempfile::tempdir().expect("tempdir");
        let ledger = tmp.path().join("ledger").join(LEDGER_FILE);
        let grants = ["device:adb-rail:kill_switch"];
        let fault = SyncFaultGuard::arm("file");
        let (result, runner, room_rows) = admitted_tool(&tmp, &grants, Some(&ledger)).await;
        let refused = result.expect_err("an unconfirmed reservation refuses");
        assert!(
            refused.starts_with("ledger_unwritable:"),
            "wrong refusal: {refused}"
        );
        assert!(runner.runs.lock().unwrap().is_empty(), "ssh never ran");
        let rows = ledger_lines(&ledger);
        assert_eq!(rows.len(), 1, "only the refusal reached the audit");
        assert_eq!(rows[0]["status"], "refused");
        assert_eq!(rows[0]["result"], "ledger_unwritable");
        assert_eq!(rows[0]["reason"], "");
        assert!(room_rows
            .iter()
            .any(|line| line.contains("ledger_unwritable")));
        drop(fault);

        // A healthy ledger lets the same authorized action reach the runner.
        let tmp = tempfile::tempdir().expect("tempdir");
        let ledger = tmp.path().join("ledger").join(LEDGER_FILE);
        let (result, runner, _) = admitted_tool(&tmp, &grants, Some(&ledger)).await;
        assert!(result.is_ok(), "a healthy ledger permits the action");
        assert_eq!(
            runner.runs.lock().unwrap().as_slice(),
            [vec![
                "rail",
                "operator",
                "kill-switch",
                "on",
                "--requester",
                "builder"
            ]]
        );
    }

    #[tokio::test]
    async fn missing_ledger_path_refuses_the_attempt_and_never_runs_the_device() {
        use crate::tests::{TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&[
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
        ]);
        let tmp = tempfile::tempdir().expect("tempdir");
        let grants = ["device:adb-rail:kill_switch"];
        let (result, runner, room_rows) = admitted_tool(&tmp, &grants, None).await;
        let refused = result.expect_err("an attempt without a ledger path refuses");
        assert!(refused.starts_with("ledger_unwritable:"), "{refused}");
        assert!(runner.runs.lock().unwrap().is_empty(), "ssh never ran");
        assert!(room_rows
            .iter()
            .any(|line| line.contains("ledger_unwritable")));
    }
}
