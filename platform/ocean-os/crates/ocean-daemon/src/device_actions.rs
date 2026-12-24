//! Device actions: one guarded path from a room agent, or from the owner, to a
//! named device.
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
//! every call against the live binding. The device is told the package name of
//! the bound agent, or `owner`; the model cannot name a requester. Of what the
//! device answers, only the fields that the action declares are passed on.
//!
//! Every attempt, allowed or refused, appends to an append-only
//! `device-actions.jsonl` under the Ocean state dir, and an agent's attempt
//! also to the room transcript. A device command failure is reported once and
//! never retried: the command may have taken effect, and a second run could
//! double a write.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use axum::{
    body::Bytes,
    extract::{Path as UrlPath, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, NaiveDate, Utc};
use ocean_core::{RoomMessageKind, RoomParticipantKind};
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde_json::{json, Value};

use crate::room_agent_authority::{ApiError, MapOnly, RoomAgentAdmission};
use crate::AppState;

use super::{
    registry::{ArgError, DeviceActionSpec, DeviceRegistry, DEVICE_GRANT_PREFIX},
    ssh::Ssh,
};

/// The one reserved tool name. Ambient providers can never claim it.
pub(crate) const DEVICE_ACTION_TOOL: &str = "device_action";
/// Append-only attempt ledger inside the Ocean state dir.
pub(crate) const LEDGER_FILE: &str = "device-actions.jsonl";
/// The requester of an action that the owner runs without a room.
const OWNER: &str = "owner";
/// Found in the fixed `PATH` that `Ssh` sets.
const SSH: &str = "ssh";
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
    /// Absent when the owner asked.
    pub(crate) room: Option<String>,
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
    /// The label this record persists: a validated registry-shaped slug, or
    /// the fixed placeholder. Nothing else reaches the ledger or the room.
    fn checked(label: Label) -> String {
        label.as_str().to_string()
    }

    /// The grant this attempt named, built from the checked labels only.
    fn grant(&self) -> String {
        format!("{DEVICE_GRANT_PREFIX}{}:{}", self.device, self.action)
    }

    fn line(&self) -> Value {
        json!({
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
        })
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

/// Today's usage of one action by one requester.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct LedgerUsage {
    pub(crate) used: u64,
    pub(crate) last: Option<DateTime<Utc>>,
}

/// Prefer the existing Ocean state locations. If neither is available, use
/// the daemon's persistent config directory, including Windows USERPROFILE.
pub(crate) fn state_dir() -> Option<PathBuf> {
    let absolute_dir = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute_dir("XDG_STATE_HOME")
        .map(|dir| dir.join("ocean"))
        .or_else(|| absolute_dir("HOME").map(|dir| dir.join(".local/state/ocean")))
        .or_else(|| ocean_providers::default_config_dir().filter(|dir| dir.is_absolute()))
}

/// Keeps a successful reservation active until its outcome has been recorded,
/// including when the tool future is dropped.
struct InFlightReservation {
    count: Arc<Mutex<usize>>,
    /// The UTC day whose cap it spent.
    day: NaiveDate,
    /// Whether it counts as [`Quota::pending`] too.
    writes: bool,
}

impl Drop for InFlightReservation {
    fn drop(&mut self) {
        *self
            .count
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) -= 1;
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

/// Check the day's cap and the cooldown and write the reservation in one
/// critical section per (requester, grant). The returned guard keeps the
/// reservation active across SSH without holding the mutex.
///
/// A ledger that cannot be read to its end refuses: an unknown count proves
/// no headroom, and an unknown last attempt cannot be shown to have cooled.
/// The reservation row itself must land durably before the action is sent: a
/// ledger that cannot be written, or written and not yet on the storage the
/// next boot will read, proves no future reader a spent cap, so the attempt is
/// refused rather than run uncounted. Every append is flushed to stable
/// storage while the write lock is held, and a ledger created by this append
/// has its directory flushed too, so the new file's name survives as well.
fn reserve(
    ledger: &Path,
    action_spec: &DeviceActionSpec,
    record: &DeviceActionRecord,
) -> Result<InFlightReservation, &'static str> {
    let grant = record.grant();
    let count = reservation_count(&record.requester, &grant);
    let mut in_flight = count.lock().unwrap_or_else(|poison| poison.into_inner());
    let now = Utc::now();
    let mut quota = load_quota(ledger, now.date_naive(), &record.requester, &grant)
        .map_err(|_| "ledger_unreadable")?;
    if action_spec.writes() && quota.pending > *in_flight as u64 {
        return Err("cooldown_active"); // An unfinished or unrecorded dispatch never ages out.
    }
    if action_spec.daily_cap().is_some_and(|cap| quota.used >= cap) {
        return Err("daily_cap_reached");
    }
    if let Some(minutes) = action_spec.cooldown_minutes() {
        if *in_flight > 0
            || quota
                .last
                .is_some_and(|last| now < last + chrono::Duration::minutes(minutes as i64))
        {
            return Err("cooldown_active");
        }
    }
    quota.used += 1;
    quota.pending += u64::from(action_spec.writes());
    save_quota(ledger, &record.requester, &grant, &quota).map_err(|_| "ledger_unwritable")?;
    // The reservation claims the cap now. It is never shown in the room.
    let mut reservation = record.clone();
    reservation.result = "reserved".into();
    reservation.status = RESERVATION_STATUS.into();
    append_ledger(ledger, &reservation).map_err(|_| "ledger_unwritable")?;
    *in_flight += 1;
    drop(in_flight);
    Ok(InFlightReservation {
        count,
        day: quota.day,
        writes: action_spec.writes(),
    })
}

/// Every append to the ledger, from any room, goes through this one lock so a
/// complete JSONL record is the only thing another writer or reader ever sees.
/// It is held for one whole append: the write, and the flush to stable storage
/// that follows it.
static LEDGER_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Append one attempt to the ledger, whole, in order and on stable storage.
/// Returns `Err` when the record could not be written or could not be made
/// durable; `reserve` turns that into a refusal before the action reaches the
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

/// Record a settled attempt (never a reservation). A ledger write that fails
/// here is logged, and never changes the outcome already decided.
fn record_ledger(
    path: &Path,
    record: &DeviceActionRecord,
    reservation: Option<&InFlightReservation>,
) {
    let grant = record.grant();
    let count = reservation_count(&record.requester, &grant);
    let _key = count.lock().unwrap_or_else(|poison| poison.into_inner());
    let result = append_ledger(path, record).and_then(|()| {
        let Some(reservation) = reservation else {
            return Ok(());
        };
        let mut quota = load_quota(path, Utc::now().date_naive(), &record.requester, &grant)?;
        quota.pending = quota
            .pending
            .checked_sub(u64::from(reservation.writes))
            .ok_or_else(|| std::io::Error::other("missing dispatch fence"))?;
        if record.status != "refused" {
            quota.last = Some(Utc::now());
        } else if quota.day == reservation.day {
            // Nothing ran, so the use is given back and no cooldown starts.
            quota.used = quota.used.saturating_sub(1);
        }
        save_quota(path, &record.requester, &grant, &quota)
    });
    if let Err(error) = result {
        tracing::warn!(path = %path.display(), %error, "device action settlement failed; fence retained");
    }
}

/// One bounded snapshot per exact key; the original ledger remains evidence.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Quota {
    day: NaiveDate,
    used: u64,
    last: Option<DateTime<Utc>>,
    /// Writing actions that were reserved and not settled. A read that is cut
    /// off does no harm.
    pending: u64,
}

fn quota_path(ledger: &Path, requester: &str, grant: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let key = serde_json::to_vec(&(requester, grant)).expect("string tuple");
    ledger.with_file_name(format!("device-quota-{:x}.json", Sha256::digest(key)))
}

fn load_quota(
    ledger: &Path,
    day: NaiveDate,
    requester: &str,
    grant: &str,
) -> std::io::Result<Quota> {
    use std::io::Read as _;
    let mut quota: Quota = match std::fs::File::open(quota_path(ledger, requester, grant)) {
        Ok(file) => {
            if file.metadata()?.len() > 1024 {
                return Err(std::io::Error::other("oversized quota"));
            }
            serde_json::from_reader(file.take(1024))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let (usage, pending) = match std::fs::File::open(ledger) {
                Ok(file) => replay_legacy(file, day, requester, grant)
                    .map_err(|_| std::io::Error::other("legacy quota unreadable"))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    (LedgerUsage::default(), false)
                }
                Err(e) => return Err(e),
            };
            let migrated = Quota {
                day,
                used: usage.used,
                last: usage.last,
                pending: u64::from(pending),
            };
            if ledger.exists() {
                save_quota(ledger, requester, grant, &migrated)?;
            }
            migrated
        }
        Err(e) => return Err(e),
    };
    if quota.day != day {
        quota.day = day;
        quota.used = 0;
    }
    Ok(quota)
}

fn durable_directory(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        durable_directory(parent)?;
        if !path.exists() {
            std::fs::create_dir(path)?;
        }
        // Also retry barriers for directories left by a failed creation.
        sync_parent_directory(parent)?;
    }
    Ok(())
}

fn save_quota(ledger: &Path, requester: &str, grant: &str, quota: &Quota) -> std::io::Result<()> {
    use std::io::Write as _;
    let path = quota_path(ledger, requester, grant);
    let parent = path.parent().unwrap_or(Path::new("."));
    durable_directory(parent)?;
    let temporary = path.with_extension("tmp");
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(&serde_json::to_vec(quota)?)?;
    ledger_sync_fault("quota")?;
    ledger_sync_fault("file")?;
    file.sync_all()?;
    std::fs::rename(temporary, &path)?;
    sync_parent_directory(parent)
}

/// Malformed or unreadable legacy evidence cannot prove headroom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LedgerUnreadable;

/// Stream legacy records once for a key before its first snapshot. Unknown
/// payload fields (including args/reason) are skipped without materializing them.
/// Live admission reads only the bounded snapshot, never the shared audit file.
///
/// One unit of usage is one `reserved` row: every attempt that claims the cap
/// writes exactly one before it is sent, and its settled `ok`/`failed` row carries
/// the same `attempt_id`, so the settled row adds nothing to the count. (A settled
/// row with no reservation of its own still counts, so a ledger written before
/// attempt ids existed cannot read as unused.) The settled row is what dates
/// the attempt: the most recent time comes from whichever row of an attempt is
/// latest, so the cooldown starts when the device answered, not when the cap
/// was claimed. A durable reservation spends the cap before SSH. A refusal
/// row by itself adds no usage.
///
/// The UTC date bounds the daily counter alone. The most recent attempt is
/// taken from the whole ledger, so a cooldown that began before midnight is
/// still honoured after it while the cap resets.
#[cfg(test)]
fn usage_from_reader(
    reader: impl std::io::Read,
    today: NaiveDate,
    requester: &str,
    grant: &str,
) -> Result<LedgerUsage, LedgerUnreadable> {
    replay_legacy(reader, today, requester, grant).map(|(usage, _)| usage)
}

fn replay_legacy(
    reader: impl std::io::Read,
    today: NaiveDate,
    requester: &str,
    grant: &str,
) -> Result<(LedgerUsage, bool), LedgerUnreadable> {
    #[derive(serde::Deserialize)]
    struct Row {
        ts: String,
        requester: String,
        grant: String,
        status: String,
        attempt_id: Option<String>,
    }
    let mut usage = LedgerUsage::default();
    let mut reserved_ids = HashSet::new();
    let mut settled_today = HashSet::new();
    let mut finished = HashSet::new();
    let mut anonymous_pending = false;
    let rows =
        serde_json::Deserializer::from_reader(std::io::BufReader::new(reader)).into_iter::<Row>();
    for row in rows {
        let row = row.map_err(|_| LedgerUnreadable)?;
        if row.requester != requester || row.grant != grant {
            continue;
        }
        let status = Some(row.status.as_str());
        let ts = DateTime::parse_from_rfc3339(&row.ts).map_err(|_| LedgerUnreadable)?;
        let id = row.attempt_id.as_deref();
        if matches!(status, Some("ok" | "failed" | "refused")) {
            if let Some(id) = id {
                finished.insert(id.to_string());
            }
        }
        let ts = ts.with_timezone(&Utc);
        match status {
            Some(RESERVATION_STATUS) => {
                if let Some(id) = id {
                    reserved_ids.insert(id.to_string());
                } else {
                    anonymous_pending = true;
                }
                if ts.date_naive() == today {
                    usage.used += 1;
                }
            }
            Some("ok") | Some("failed") => {
                if ts.date_naive() == today {
                    if let Some(id) = id {
                        settled_today.insert(id.to_string());
                    } else {
                        usage.used += 1;
                    }
                }
            }
            _ => continue,
        }
        usage.last = Some(usage.last.map_or(ts, |previous| previous.max(ts)));
    }
    // Count standalone settlements after reading all reservations, including
    // when a reservation appears later or was made on a previous UTC day.
    usage.used += settled_today.difference(&reserved_ids).count() as u64;
    let pending = anonymous_pending || reserved_ids.difference(&finished).next().is_some();
    Ok((usage, pending))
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

    /// Why nothing ran, and what to do about it.
    fn advice(self) -> &'static str {
        match self {
            Self::CouldNotConnect("wrong_host_key") => {
                "the machine that answered does not have the agreed host key, so Ocean did not \
                 log in. Nothing ran. Tell the person; do not retry."
            }
            Self::CouldNotConnect("key_refused") => {
                "the machine did not accept this device's key. Nothing ran. Tell the person; \
                 do not retry."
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
                "this action is still running or cooling down. Do not retry yet. If this \
                 outlasts the cooldown, tell the person: the last run may have been cut off."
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
enum Caller {
    Room(Arc<RoomAgentAdmission>),
    /// The person who runs this Ocean, through [`owner_action`].
    Owner,
}

/// Everything one caller's device actions are bound to.
struct DeviceToolBinding {
    state: AppState,
    caller: Caller,
    /// The device registry as it stood at admission: machines, keys and argv
    /// stay fixed for the turn, so an operator edit mid-turn cannot change
    /// what a running turn sends. The next turn reads the edit.
    registry: Arc<DeviceRegistry>,
    /// The device grants the binding held when the turn was admitted. It only
    /// decides which actions the tool offers; every call re-checks the live
    /// binding.
    grants: Vec<String>,
    state_dir: Option<PathBuf>,
    ssh_program: PathBuf,
}

impl DeviceToolBinding {
    /// Re-check the live binding against the admitted generation and digest,
    /// and this turn's own cancellation: an issued capability shares the
    /// turn's lifetime, so a cancelled turn holds no device authority even
    /// while the store still reports its binding current. The owner's key was
    /// checked by the route.
    fn authorize(&self, grant: &str) -> Result<(), Outcome> {
        let Caller::Room(admission) = &self.caller else {
            return Ok(());
        };
        if admission.operation_cancel.is_cancelled() {
            return Err(Outcome::Refused("authority_changed"));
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
        Ok(())
    }

    /// Decide and run one attempt, and record it exactly once. `Ok` is the
    /// answer of an action that was sent to its device; `Err` says why nothing
    /// ran.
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
    ) -> Result<Value, Outcome> {
        let (device, action) = (Label::parse(device), Label::parse(action));
        let known = device != Label::Unknown && action != Label::Unknown;
        let (requester, room) = match &self.caller {
            Caller::Room(admission) => (
                admission.agent_member_id.clone(),
                Some(admission.room.as_str().to_string()),
            ),
            Caller::Owner => (OWNER.to_string(), None),
        };
        let mut guard = AttemptGuard {
            binding: self,
            record: DeviceActionRecord {
                attempt_id: uuid::Uuid::new_v4().to_string(),
                requester,
                room,
                device: DeviceActionRecord::checked(device),
                action: DeviceActionRecord::checked(action),
                args: AuditArgs::summarize(args),
                reason: String::new(),
                result: String::new(),
                status: String::new(),
                duration_ms: 0,
            },
            started: Instant::now(),
            reservation: None,
            if_dropped: Some(Outcome::Refused("interrupted")),
        };
        let decided = if known {
            do_run(&mut guard, args, reason).await
        } else {
            Err(Outcome::Refused("invalid_target"))
        };
        let (outcome, answer) = match decided {
            Ok((outcome, answer)) => (outcome, Ok(answer)),
            Err(outcome) => (outcome, Err(outcome)),
        };
        guard.settle(outcome);
        answer
    }

    /// Ledger first, then the room line, then the wake. All best-effort: the
    /// decision was already made, and a closed room must not turn it into an
    /// error. The wake is published only after `with_rooms` has returned, so
    /// the allocating transaction has committed and the store guard is released.
    fn record(&self, record: &DeviceActionRecord, reservation: Option<&InFlightReservation>) {
        if let Some(state_dir) = &self.state_dir {
            record_ledger(&state_dir.join(LEDGER_FILE), record, reservation);
        }
        let Caller::Room(admission) = &self.caller else {
            return;
        };
        let line = record.room_line();
        let room = &admission.room;
        let committed = crate::persistent_rooms::with_rooms(&self.state, |store| {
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
    /// Held through settlement, including the ledger write in `Drop`.
    reservation: Option<InFlightReservation>,
    /// What became of the attempt if it is dropped now. `None` once settled.
    if_dropped: Option<Outcome>,
}

impl AttemptGuard<'_> {
    fn settle(&mut self, outcome: Outcome) {
        self.if_dropped = None;
        self.record.duration_ms = self.started.elapsed().as_millis() as u64;
        self.record.result = outcome.as_str().to_string();
        self.record.status = outcome.status().to_string();
        self.binding.record(&self.record, self.reservation.as_ref());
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
                    "description": "Why you are running this action, in one or two sentences on one line."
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

    fn writes_files(&self) -> bool {
        false
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or_default();
        self.binding
            .attempt(
                text("device"),
                text("action"),
                args.get("args").unwrap_or(&Value::Null),
                text("reason"),
            )
            .await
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
    device_tool(DeviceToolBinding {
        state,
        caller: Caller::Room(Arc::new(admission.clone())),
        registry: admission.device_registry.clone(),
        grants: admission.device_action_grants.clone(),
        state_dir: state_dir(),
        ssh_program: SSH.into(),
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
    owner_action_with(state, &device, &action, &headers, &body, state_dir(), ssh).await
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
    let registry = match DeviceRegistry::load(state.runtime.config_dir()) {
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
        .attempt(device, action, &request.args, &request.reason)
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
/// 1. the live binding is current and holds this exact grant;
/// 2. the registry declares the action (an undeclared grant grants nothing),
///    and the owner, who needs no grant, asks for a reading one;
/// 3. the reason, when the action requires one, is present and bounded;
/// 4. every argument passes its rule and the fixed argv is built;
/// 5. the device shows that it holds Ocean's key to the agreed actions. This
///    may take a while and runs no action, so nothing is reserved yet: a
///    reservation that Ocean dies on blocks a writing action for good;
/// 6. the day's cap, if configured, and the cooldown, if configured, are
///    checked and the reservation is written durably. The reservation stays
///    active per (requester, grant) until the attempt has been recorded;
/// 7. the authority is re-checked immediately before the side effect, and
///    once more against this turn's cancellation.
///
/// A device command failure is reported once; it is never retried.
async fn do_run(
    guard: &mut AttemptGuard<'_>,
    args: &Value,
    reason: &str,
) -> Result<(Outcome, Value), Outcome> {
    let binding = guard.binding;
    let grant = guard.record.grant();
    binding.authorize(&grant)?;
    let (requester, undeclared) = match &binding.caller {
        Caller::Room(admission) if admission.package.package_id == OWNER => {
            return Err(Outcome::Refused("package_name_not_allowed"));
        }
        Caller::Room(admission) => (
            admission.package.package_id.as_str(),
            Outcome::Refused("device_grant_required"),
        ),
        Caller::Owner => (OWNER, Outcome::Refused("device_action_unknown")),
    };
    let device = binding
        .registry
        .device(&guard.record.device)
        .ok_or(undeclared)?;
    let action = device.action(&guard.record.action).ok_or(undeclared)?;
    if action.writes() && matches!(binding.caller, Caller::Owner) {
        return Err(Outcome::Refused("owner_reads_only"));
    }
    let reason = reason.trim();
    if reason.chars().count() > MAX_REASON_CHARS {
        return Err(Outcome::Refused("reason_too_long"));
    }
    let supplied_reason = (!reason.is_empty()).then_some(reason);
    action.validate_reason(supplied_reason).map_err(|_| {
        Outcome::Refused(if supplied_reason.is_none() {
            "reason_required"
        } else {
            "invalid_reason"
        })
    })?;
    let argv = build_argv(action, args, requester)?;
    let state_dir = binding
        .state_dir
        .as_deref()
        .ok_or(Outcome::Refused("ledger_unwritable"))?;
    let ssh = Ssh {
        program: &binding.ssh_program,
        state_dir,
        device,
    };
    ssh.check_limits().await?;
    guard.reservation = Some(
        reserve(&state_dir.join(LEDGER_FILE), action, &guard.record).map_err(Outcome::Refused)?,
    );
    // A grant that was taken away during the check must not slip through.
    binding.authorize(&grant)?;
    // Attach validated reason only when dispatching, never to a reservation.
    guard.record.reason = reason.to_string();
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

    #[test]
    fn ledger_usage_counts_reservations_once_and_honours_the_cooldown() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 3).expect("date");
        let ledger = concat!(
            r#"{"ts":"2026-12-03T10:00:00Z","attempt_id":"a","requester":"gardener","grant":"device:greenhouse:heater","status":"reserved"}"#,
            "\n",
            r#"{"ts":"2026-12-03T10:00:04Z","attempt_id":"a","requester":"gardener","grant":"device:greenhouse:heater","status":"ok"}"#,
            "\n",
            // Another requester and another grant spend nothing of this one.
            r#"{"ts":"2026-12-03T10:01:00Z","attempt_id":"b","requester":"other","grant":"device:greenhouse:heater","status":"reserved"}"#,
            "\n",
            r#"{"ts":"2026-12-03T10:02:00Z","attempt_id":"c","requester":"gardener","grant":"device:greenhouse:status","status":"reserved"}"#,
            "\n",
            // A refusal never reached the device: it spends nothing.
            r#"{"ts":"2026-12-03T10:03:00Z","attempt_id":"d","requester":"gardener","grant":"device:greenhouse:heater","status":"refused","result":"cooldown_active"}"#,
            "\n",
            // Before midnight UTC the cap resets, but the cooldown clock keeps running.
            r#"{"ts":"2026-12-02T23:59:00Z","attempt_id":"e","requester":"gardener","grant":"device:greenhouse:heater","status":"reserved"}"#,
            "\n",
        );
        let usage = usage_from_reader(
            ledger.as_bytes(),
            today,
            "gardener",
            "device:greenhouse:heater",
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
            usage_from_reader(Broken, today, "gardener", "device:greenhouse:heater"),
            Err(LedgerUnreadable)
        );
        // A ledger no attempt ever reached proves headroom.
        assert_eq!(
            usage_from_reader("".as_bytes(), today, "gardener", "device:greenhouse:heater"),
            Ok(LedgerUsage::default())
        );
    }

    /// A reader over `(timestamp, attempt id, status)` rows for one requester and grant.
    fn usage_of_rows(rows: &[(&str, &str, &str)], today: NaiveDate) -> LedgerUsage {
        let ledger: String = rows
            .iter()
            .map(|(ts, id, status)| {
                format!(
                    r#"{{"ts":"{ts}","attempt_id":"{id}","requester":"gardener","grant":"device:greenhouse:heater","status":"{status}"}}"#
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        usage_from_reader(
            ledger.as_bytes(),
            today,
            "gardener",
            "device:greenhouse:heater",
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
            requester: "gardener".into(),
            room: Some("garden-room".into()),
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

    fn quota_of(ledger: &Path, record: &DeviceActionRecord) -> Quota {
        let today = Utc::now().date_naive();
        load_quota(ledger, today, &record.requester, &record.grant()).unwrap()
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

    #[test]
    fn cooled_action_refuses_another_room_until_the_live_attempt_settles() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ledger = tmp.path().join(LEDGER_FILE);
        let registry = registry();
        let action = registry
            .action_for_grant("device:greenhouse:heater")
            .unwrap();
        let mut first = record_of("reserved", "reserved");
        let active = reserve(&ledger, action, &first).expect("first reservation");

        // Move the reservation timestamp beyond the cooldown without waiting.
        let mut rows = ledger_lines(&ledger);
        rows[0]["ts"] = json!((Utc::now() - chrono::Duration::minutes(10)).to_rfc3339());
        std::fs::write(&ledger, format!("{}\n", rows[0])).expect("backdate the reservation");

        let mut second = record_of("reserved", "reserved");
        second.room = Some("another-room".into());
        assert!(matches!(
            reserve(&ledger, action, &second),
            Err("cooldown_active")
        ));

        first.status = "ok".into();
        first.result = "allowed".into();
        record_ledger(&ledger, &first, Some(&active));
        drop(active);
        assert!(matches!(
            reserve(&ledger, action, &second),
            Err("cooldown_active")
        ));
        let rows: Vec<_> = ledger_lines(&ledger)
            .into_iter()
            .map(|mut row| {
                row["ts"] = json!((Utc::now() - chrono::Duration::minutes(10)).to_rfc3339());
                format!("{row}\n")
            })
            .collect();
        std::fs::write(&ledger, rows.concat()).expect("backdate both rows");
        let mut quota = quota_of(&ledger, &first);
        quota.last = Some(Utc::now() - chrono::Duration::minutes(10));
        save_quota(&ledger, &first.requester, &first.grant(), &quota).unwrap();
        assert!(reserve(&ledger, action, &second).is_ok());
    }

    #[test]
    fn isolated_quota_reopens_after_refusal_flood_and_legacy_migration() {
        use std::io::Write as _;
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(LEDGER_FILE);
        let mut file = std::fs::File::create(&ledger).unwrap();
        let row = format!(
            "{}\n",
            json!({"ts":"2026-12-03T00:00:00Z",
            "requester":"flood", "grant":"device:other:heater", "status":"refused",
            "args":{"value":"x".repeat(500)}, "reason":"y".repeat(500)})
        );
        for _ in 0..20_001 {
            file.write_all(row.as_bytes()).unwrap();
        }
        assert!(file.metadata().unwrap().len() > 8 * 1024 * 1024);
        let original = std::fs::read(&ledger).unwrap();
        let registry = registry();
        let action = registry
            .action_for_grant("device:greenhouse:heater")
            .unwrap();
        for (requester, device) in [("unrelated", "other"), ("flood", "greenhouse")] {
            let mut record = record_of("ok", "allowed");
            record.requester = requester.into();
            record.device = device.into();
            let active = reserve(&ledger, action, &record).unwrap();
            record_ledger(&ledger, &record, Some(&active));
            drop(active);
            let quota = quota_of(&ledger, &record);
            assert_eq!((quota.used, quota.pending), (1, 0));
            assert!(matches!(
                reserve(&ledger, action, &record),
                Err("cooldown_active")
            ));
            let capped = Quota {
                used: action.daily_cap().unwrap(),
                ..quota
            };
            save_quota(&ledger, requester, &record.grant(), &capped).unwrap();
            assert!(matches!(
                reserve(&ledger, action, &record),
                Err("daily_cap_reached")
            ));
        }
        assert!(std::fs::read(&ledger).unwrap().starts_with(&original));
        let mut record = record_of("reserved", "reserved");
        record.requester = "legacy-unfinished".into();
        append_ledger(&ledger, &record).unwrap();
        assert!(matches!(
            reserve(&ledger, action, &record),
            Err("cooldown_active")
        ));
    }

    #[test]
    fn quota_failure_and_restart_never_age_an_unfinished_dispatch() {
        let registry = registry();
        let action = registry
            .action_for_grant("device:greenhouse:heater")
            .unwrap();
        for failure in ["unfinished", "file", "directory", "quota", "torn"] {
            let tmp = tempfile::tempdir().unwrap();
            let ledger = tmp.path().join(LEDGER_FILE);
            let mut record = record_of("ok", "allowed");
            record.requester = format!("restart-{failure}");
            let active = reserve(&ledger, action, &record).unwrap();
            if !matches!(failure, "unfinished" | "torn") {
                let _fault = SyncFaultGuard::arm(failure);
                record_ledger(&ledger, &record, Some(&active));
            }
            drop(active); // The same durable state a new daemon would see.
            let path = quota_path(&ledger, &record.requester, &record.grant());
            if failure == "torn" {
                std::fs::write(path, b"{broken").unwrap();
            } else {
                let mut quota = quota_of(&ledger, &record);
                quota.day = Utc::now().date_naive() - chrono::Duration::days(1);
                quota.last = Some(Utc::now() - chrono::Duration::days(1));
                save_quota(&ledger, &record.requester, &record.grant(), &quota).unwrap();
            }
            assert!(reserve(&ledger, action, &record).is_err(), "{failure}");
            let other = DeviceActionRecord {
                requester: "unaffected".into(),
                ..record
            };
            assert!(reserve(&ledger, action, &other).is_ok(), "{failure}");
        }
    }

    #[test]
    fn a_read_runs_again_after_a_crash_and_a_write_does_not() {
        let registry = registry();
        let [reads, writes] = ["status", "heater"].map(|action| {
            let grant = format!("device:greenhouse:{action}");
            registry.action_for_grant(&grant).unwrap()
        });
        for (name, before, after, blocked) in [
            ("read", reads, reads, false),
            ("write", writes, writes, true),
            ("marked as writing after the crash", reads, writes, false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let ledger = tmp.path().join(LEDGER_FILE);
            let mut record = record_of("ok", "allowed");
            record.requester = name.into();
            // Dropped without settling, as in a crash.
            drop(reserve(&ledger, before, &record).unwrap());
            let again = reserve(&ledger, after, &record);
            assert_eq!(again.is_err(), blocked, "{name}");
        }
    }

    #[test]
    fn a_person_can_clear_a_write_as_the_guide_says() {
        let registry = registry();
        let heater = registry
            .action_for_grant("device:greenhouse:heater")
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(LEDGER_FILE);
        let mut record = record_of("ok", "allowed");
        record.requester = "cleared-by-hand".into();
        drop(reserve(&ledger, heater, &record).unwrap());
        let again = || reserve(&ledger, heater, &record).err();
        assert_eq!(again(), Some("cooldown_active"));
        let counts = quota_path(&ledger, &record.requester, &record.grant());
        let text = std::fs::read_to_string(&counts).unwrap();
        std::fs::write(&counts, text.replace(r#""pending":1"#, r#""pending":0"#)).unwrap();
        assert_eq!(again(), None);
    }

    #[test]
    fn a_use_is_given_back_only_on_the_day_it_was_spent() {
        let registry = registry();
        let heater = registry
            .action_for_grant("device:greenhouse:heater")
            .unwrap();
        for (days_ago, used) in [(0, 0), (1, 1)] {
            let tmp = tempfile::tempdir().unwrap();
            let ledger = tmp.path().join(LEDGER_FILE);
            let mut record = record_of("refused", "could_not_connect");
            record.requester = format!("day-{days_ago}");
            let mut active = reserve(&ledger, heater, &record).unwrap();
            active.day -= chrono::Duration::days(days_ago);
            record_ledger(&ledger, &record, Some(&active));
            drop(active);
            let quota = quota_of(&ledger, &record);
            assert_eq!((quota.used, quota.pending, quota.last), (used, 0, None));
            assert!(reserve(&ledger, heater, &record).is_ok());
        }
    }

    /// Everything below runs actions with a script in place of ssh.
    #[cfg(unix)]
    mod with_a_fake_ssh {
        use super::super::super::{registry::DEVICES_FILE, ssh::fake::FakeSsh};
        use super::*;

        const AGENT: &str = "florist";

        /// One bound agent in one room, one device, and a state folder.
        struct Garden {
            state: AppState,
            room: RoomKey,
            admission: Arc<RoomAgentAdmission>,
            fake: FakeSsh,
            _permit: tokio::sync::OwnedSemaphorePermit,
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
                crate::persistent_rooms::with_rooms(&state, |store| {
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
                device_tool(DeviceToolBinding {
                    state: self.state.clone(),
                    caller: Caller::Room(self.admission.clone()),
                    registry: self.admission.device_registry.clone(),
                    grants: self.admission.device_action_grants.clone(),
                    state_dir,
                    ssh_program: self.fake.program(),
                })
                .expect("the binding holds a device grant, so the tool exists")
            }

            /// Run `heater` or `status` as the agent.
            async fn call(&self, action: &str) -> Result<Value, String> {
                call(&self.tool(Some(self.state_dir())), action).await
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

            /// The counts of the agent's `heater` or `status`, as stored.
            fn quota(&self, action: &str) -> Quota {
                let mut record = record_of("", "");
                record.requester = AGENT.into();
                record.action = action.into();
                quota_of(&self.state_dir().join(LEDGER_FILE), &record)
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
                crate::persistent_rooms::with_rooms(&self.state, |store| {
                    store.transcript(&self.room, None)
                })
                .expect("transcript")
                .into_iter()
                .map(|row| row.body)
                .filter(|body| body.starts_with("device action "))
                .collect()
            }
        }

        async fn call(tool: &SharedTool, action: &str) -> Result<Value, String> {
            let args = match action {
                "heater" => json!({"state": "on"}),
                _ => json!({}),
            };
            let call = json!({
                "device": "greenhouse",
                "action": action,
                "args": args,
                "reason": "frost tonight"
            });
            let answer = tool.execute("call-1", call).await?;
            let [ocean_protocol::Content::Text { text }] = answer.content.as_slice() else {
                panic!("one text: {:?}", answer.content);
            };
            Ok(serde_json::from_str(text).expect("one JSON object"))
        }

        #[tokio::test]
        async fn ledger_sync_failure_refuses_the_attempt_and_never_runs_the_device() {
            let garden = Garden::new(AGENT, FakeSsh::gated("")).await;
            let fault = SyncFaultGuard::arm("file");
            let refused = garden.call("heater").await.unwrap_err();
            drop(fault);
            assert!(refused.starts_with("ledger_unwritable:"), "{refused}");
            assert!(garden.actions().is_empty());
            let rows = garden.ledger();
            assert_eq!(rows.len(), 1, "quota failed before the audit reservation");
            assert_eq!(rows[0]["status"], "refused");
            assert_eq!(rows[0]["result"], "ledger_unwritable");
            assert_eq!(rows[0]["reason"], "", "no reason on refusal");
            assert_eq!(
                rows[0]["args"],
                json!({"kind": "object", "names": ["state"], "omitted": false})
            );
            let lines = garden.room_lines();
            assert_eq!(lines.len(), 1);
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
                crate::persistent_rooms::with_rooms(&garden.state, |store| {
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
            let quota = garden.quota("heater");
            assert_eq!((quota.used, quota.pending, quota.last), (0, 0, None));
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
            for _ in 0..2 {
                assert_eq!(
                    garden.call("status").await.unwrap()["result"],
                    "interrupted"
                );
            }
        }

        #[tokio::test]
        async fn a_dropped_call_is_recorded_as_what_it_may_have_done() {
            // `unfinished` is what a crash at the same moment would leave behind.
            for (script, action, unfinished, status, result, used) in [
                // Dropped while the action runs.
                (
                    r#"echo "$login" >&2
                    case "$command" in echo\ *) exit 1;; esac
                    : > "$folder/ready"; exec sleep 60"#,
                    "heater",
                    1,
                    "failed",
                    "not_known_whether_it_ran",
                    1,
                ),
                // Dropped while the limits are checked.
                (
                    r#"echo "$login" >&2; : > "$folder/ready"; exec sleep 60"#,
                    "heater",
                    0,
                    "refused",
                    "interrupted",
                    0,
                ),
                (
                    r#"echo "$login" >&2
                    case "$command" in echo\ *) exit 1;; esac
                    : > "$folder/ready"; exec sleep 60"#,
                    "status",
                    0,
                    "failed",
                    "interrupted",
                    1,
                ),
            ] {
                let garden = Garden::new(AGENT, FakeSsh::new(script)).await;
                let while_it_runs = async {
                    garden.fake.ready().await;
                    garden.quota(action).pending
                };
                let pending = tokio::select! {
                    ended = garden.call(action) => panic!("ended early: {ended:?}"),
                    pending = while_it_runs => pending,
                };
                assert_eq!(pending, unfinished, "{action} {result}");
                assert_eq!(garden.results(), [(status.to_string(), result.to_string())]);
                assert_eq!(garden.room_lines().len(), 1);
                let quota = garden.quota(action);
                assert_eq!((quota.used, quota.pending), (used, 0), "{action} {result}");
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
