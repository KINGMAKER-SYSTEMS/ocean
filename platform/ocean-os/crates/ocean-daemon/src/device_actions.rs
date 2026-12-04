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
//! append-only `device-actions.jsonl` under the Ocean state dir. A device
//! command failure is reported once and never retried: the command may have
//! taken effect, and a second run could double a write.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use ocean_core::{RoomMessageKind, RoomParticipantKind};
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde_json::{json, Value};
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
pub(crate) const LEDGER_FILE: &str = "device-actions.jsonl";
/// stdout and stderr kept for the model. Output is never persisted.
const MAX_OUTPUT_CHARS: usize = 4000;
/// Maximum string argument length retained in the ledger.
const MAX_LOGGED_ARG_CHARS: usize = 201;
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
    pub(crate) args: Value,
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

    fn line(&self) -> Value {
        json!({
            "ts": Utc::now().to_rfc3339(),
            "attempt_id": self.attempt_id,
            "requester": self.requester,
            "room": self.room,
            "device": self.device,
            "action": self.action,
            "grant": self.grant(),
            "args": self.args,
            "reason": self.reason,
            "result": self.result,
            "status": self.status,
            "duration_ms": self.duration_ms,
        })
    }

    /// The room history line. Fixed codes and the validated argv only: no
    /// device output and no free text reach the durable room row.
    fn room_line(&self, argv: Option<&[String]>) -> String {
        let mut line = format!(
            "device action {} {} {} ({}) {}",
            self.device, self.action, self.status, self.requester, self.result
        );
        if let Some(argv) = argv.filter(|_| self.status != "refused") {
            line.push_str(": ");
            line.push_str(&argv.join(" "));
        }
        line
    }
}

/// Today's usage of one action by one requester.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LedgerUsage {
    pub(crate) used: u64,
    pub(crate) last: Option<DateTime<Utc>>,
    pending: bool,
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

/// Check the day's cap and the cooldown and write the reservation in one
/// critical section per (requester, grant). The returned guard keeps the
/// reservation active across SSH without holding the mutex.
///
/// A quota snapshot or legacy import that cannot be read refuses: an unknown count proves
/// no headroom, and an unknown last attempt cannot be shown to have cooled.
/// The reservation row itself must land durably before ssh runs: a ledger
/// that cannot be written, or written and not yet on the storage the next
/// boot will read, proves no future reader a spent cap, so the attempt is
/// refused rather than run uncounted. Every append is flushed to stable
/// storage while the write lock is held, and a ledger created by this append
/// has its directory flushed too, so the new file's name survives as well.
fn reserve(
    ledger: Option<&Path>,
    action_spec: &DeviceActionSpec,
    record: &DeviceActionRecord,
) -> Result<InFlightReservation, &'static str> {
    let ledger = ledger.ok_or("ledger_unwritable")?;
    let grant = record.grant();
    let count = reservation_count(&record.requester, &grant);
    let mut in_flight = count.lock().unwrap_or_else(|poison| poison.into_inner());
    let path = quota_path(ledger, record);
    let mut quota =
        quota_load(ledger, record, Utc::now().date_naive()).map_err(|_| "ledger_unreadable")?;
    if action_spec.daily_cap().is_some() || action_spec.cooldown_minutes().is_some() {
        let usage = quota.usage;
        if let Some(cap) = action_spec.daily_cap() {
            if usage.used >= cap {
                return Err("daily_cap_reached");
            }
        }
        if let Some(minutes) = action_spec.cooldown_minutes() {
            if *in_flight > 0
                || usage.pending
                || path.with_extension("fence").exists()
                || usage.last.is_some_and(|last| {
                    Utc::now() < last + chrono::Duration::minutes(minutes as i64)
                })
            {
                return Err("cooldown_active");
            }
            quota_fence(&path).map_err(|_| "ledger_unwritable")?;
            quota.usage.pending = true;
            quota.attempt = Some(record.attempt_id.clone());
        }
    }
    // The reservation claims the cap now. It is never shown in the room.
    let mut reservation = record.clone();
    reservation.result = "reserved".into();
    reservation.status = RESERVATION_STATUS.into();
    quota.usage.used = quota.usage.used.checked_add(1).ok_or("ledger_unwritable")?;
    quota_write(&path, &quota).map_err(|_| "ledger_unwritable")?;
    append_ledger(ledger, &reservation).map_err(|_| "ledger_unwritable")?;
    *in_flight += 1;
    drop(in_flight);
    Ok(InFlightReservation(count))
}

/// Every append to the ledger, from any room, goes through this one lock so a
/// complete JSONL record is the only thing another writer or reader ever sees.
/// It is held for one whole append: the write, and the flush to stable storage
/// that follows it.
static LEDGER_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Append one attempt to the ledger, whole, in order and on stable storage.
/// Returns `Err` when the record could not be written or could not be made
/// durable; `reserve` turns that into a refusal before anything reaches the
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
fn record_ledger(path: Option<&Path>, record: &DeviceActionRecord) {
    if let Some(path) = path {
        let result = append_ledger(path, record).and_then(|_| {
            let _key = reservation_count(&record.requester, &record.grant());
            let _lock = _key.lock().unwrap_or_else(|p| p.into_inner());
            let target = quota_path(path, record);
            // Refusals without a reservation must never create quota state.
            if !target.exists() {
                return Ok(());
            }
            let mut quota = quota_load(path, record, Utc::now().date_naive())?;
            if record.status != "refused" {
                quota.usage.last =
                    Some(Utc::now().max(quota.usage.last.unwrap_or(DateTime::<Utc>::MIN_UTC)));
            }
            if quota.attempt.as_deref() != Some(&record.attempt_id) {
                // Uncooled attempts can overlap and have no exclusive fence, but
                // their settlements must date a cooldown enabled by a registry edit.
                return if record.status != "refused" {
                    quota_write(&target, &quota)
                } else {
                    Ok(())
                };
            }
            quota.usage.pending = false;
            quota.attempt = None;
            quota_write(&target, &quota)?;
            std::fs::remove_file(target.with_extension("fence"))?;
            sync_parent_directory(target.parent().unwrap())
        });
        if let Err(error) = result {
            tracing::warn!(path = %path.display(), %error, "device action ledger append failed");
        }
    }
}

/// A ledger scan that could not be completed because it stopped mid-read. Its count is unknown, so no cap can be proven and no
/// cooldown can be dated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LedgerUnreadable;

#[derive(serde::Serialize, serde::Deserialize)]
struct Quota {
    day: NaiveDate,
    usage: LedgerUsage,
    attempt: Option<String>,
}

fn quota_path(ledger: &Path, record: &DeviceActionRecord) -> PathBuf {
    use sha2::{Digest, Sha256};
    let key = serde_json::to_vec(&(record.requester.as_str(), record.grant())).unwrap();
    ledger
        .with_extension("quota")
        .join(format!("{:x}.json", Sha256::digest(key)))
}

fn quota_load(
    ledger: &Path,
    record: &DeviceActionRecord,
    day: NaiveDate,
) -> std::io::Result<Quota> {
    use std::io::Read as _;
    let path = quota_path(ledger, record);
    let mut quota = match std::fs::File::open(&path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(4097).read_to_end(&mut bytes)?;
            if bytes.len() > 4096 {
                return Err(std::io::Error::other("oversized quota"));
            }
            serde_json::from_slice::<Quota>(&bytes)?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let usage = ledger_usage(ledger, day, &record.requester, &record.grant())
                .map_err(|_| std::io::Error::other("legacy quota unreadable"))?;
            let quota = Quota {
                day,
                usage,
                attempt: None,
            };
            quota_write(&path, &quota)?;
            quota
        }
        Err(error) => return Err(error),
    };
    if quota.day != day {
        quota.day = day;
        quota.usage.used = 0;
    }
    Ok(quota)
}

// Sync every newly created ancestor entry, not just the final file's parent.
fn quota_directory(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        let parent = path
            .parent()
            .ok_or_else(|| std::io::Error::other("quota parent"))?;
        quota_directory(parent)?;
        std::fs::create_dir(path)?;
        sync_parent_directory(parent)?;
    }
    Ok(())
}

fn quota_fence(path: &Path) -> std::io::Result<()> {
    let fence = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path.with_extension("fence"))?;
    fence.sync_all()?;
    sync_parent_directory(path.parent().unwrap())
}

fn quota_write(path: &Path, quota: &Quota) -> std::io::Result<()> {
    use std::io::Write as _;
    quota_directory(path.parent().unwrap())?;
    let temporary = path.with_extension("tmp");
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(&serde_json::to_vec(quota)?)?;
    ledger_sync_fault("quota")?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)?;
    sync_parent_directory(path.parent().unwrap())
}

#[derive(serde::Deserialize)]
struct LegacyRow {
    ts: Option<String>,
    requester: Option<String>,
    grant: Option<String>,
    status: Option<String>,
    attempt_id: Option<String>,
}

/// A streaming line boundary without allocating the audit payload.
struct LegacyLine<'a, R>(&'a mut R, bool);
impl<R: std::io::BufRead> std::io::Read for LegacyLine<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.1 {
            return Ok(0);
        }
        let buf = self.0.fill_buf()?;
        let buf = &buf[..buf.len().min(out.len())];
        let n = buf
            .iter()
            .position(|b| *b == b'\n')
            .map_or(buf.len(), |n| n + 1);
        out[..n].copy_from_slice(&buf[..n]);
        self.1 = n > 0 && buf[n - 1] == b'\n';
        self.0.consume(n);
        Ok(n)
    }
}

/// Count today's attempts by `requester` on `grant`, and the time of the most
/// recent one. A missing file has no usage. A read failure leaves usage unknown.
fn ledger_usage(
    path: &Path,
    today: NaiveDate,
    requester: &str,
    grant: &str,
) -> Result<LedgerUsage, LedgerUnreadable> {
    let _lock = LEDGER_WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    match std::fs::File::open(path) {
        Ok(file) => usage_from_reader(file, today, requester, grant),
        // A ledger that has never been written proves headroom: nothing has
        // run. Any other open failure (permissions, a directory) proves
        // nothing, so it is unreadable.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(LedgerUsage::default()),
        Err(_) => Err(LedgerUnreadable),
    }
}

/// Stream legacy evidence once per key during migration, without payload allocation.
/// Live admission thereafter reads only the bounded per-key snapshot.
///
/// One unit of usage is one `reserved` row: every attempt that claims the cap
/// writes exactly one before ssh, and its settled `ok`/`failed` row carries the
/// same `attempt_id`, so the settled row adds nothing to the count. (A settled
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
pub(crate) fn usage_from_reader(
    reader: impl std::io::Read,
    today: NaiveDate,
    requester: &str,
    grant: &str,
) -> Result<LedgerUsage, LedgerUnreadable> {
    use std::io::BufRead as _;
    let mut reader = std::io::BufReader::new(reader);
    let mut usage = LedgerUsage::default();
    let mut reserved_ids = HashSet::new();
    let mut settled_today = HashSet::new();
    let mut completed_ids = HashSet::new();
    let mut anonymous_pending = false;
    // Deserialize directly from a single-line reader: unknown fields (including
    // arbitrary args/reason payloads) are skipped, never allocated as Values.
    loop {
        let buf = reader.fill_buf().map_err(|_| LedgerUnreadable)?;
        if buf.is_empty() {
            break;
        }
        let object = buf.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{');
        let mut line = LegacyLine(&mut reader, false);
        let parsed = serde_json::from_reader::<_, LegacyRow>(&mut line);
        std::io::copy(&mut line, &mut std::io::sink()).map_err(|_| LedgerUnreadable)?;
        let value = match parsed {
            Ok(value) => value,
            Err(error) if error.is_io() || object => return Err(LedgerUnreadable),
            Err(_) => continue,
        };
        let status = value.status.as_deref();
        let id = value.attempt_id.as_deref();
        if value.requester.as_deref() != Some(requester) || value.grant.as_deref() != Some(grant) {
            continue;
        }
        let Some(ts) = value
            .ts
            .as_deref()
            .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        else {
            continue;
        };
        let ts = ts.with_timezone(&Utc);
        if matches!(status, Some("ok" | "failed" | "refused")) {
            if let Some(id) = id {
                if status != Some("refused") || reserved_ids.contains(id) {
                    completed_ids.insert(id.to_owned());
                }
            }
        }
        match status {
            Some(RESERVATION_STATUS) => {
                let fresh = if let Some(id) = id {
                    reserved_ids.insert(id.to_string())
                } else {
                    anonymous_pending = true;
                    true
                };
                if fresh && ts.date_naive() == today {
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
    usage.pending = anonymous_pending || reserved_ids.difference(&completed_ids).next().is_some();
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
    ) -> Result<(Outcome, Option<String>, Option<Vec<String>>), Outcome> {
        let started = Instant::now();
        let (device, action) = (Label::parse(device), Label::parse(action));
        let record = DeviceActionRecord {
            attempt_id: uuid::Uuid::new_v4().to_string(),
            requester: self.admission.agent_member_id.clone(),
            room: self.admission.room.as_str().to_string(),
            device: DeviceActionRecord::checked(device.clone()),
            action: DeviceActionRecord::checked(action.clone()),
            args: self.bounded_args(args),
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
        let (outcome, output, argv) = match decided {
            Ok(run) => run,
            Err(outcome) => (outcome, None, None),
        };
        guard.settle(outcome, argv.as_deref());
        match outcome {
            Outcome::Refused(_) => Err(outcome),
            _ => Ok((outcome, output, argv)),
        }
    }

    /// The ledger keeps arguments, bounded, but never a reason that did not
    /// pass validation: free text that was refused is not worth keeping.
    fn bounded_args(&self, args: &Value) -> Value {
        match args {
            Value::Object(map) => Value::Object(
                map.iter()
                    .take(16)
                    .map(|(k, v)| {
                        let bounded = match v {
                            Value::String(s) => {
                                Value::String(s.chars().take(MAX_LOGGED_ARG_CHARS).collect())
                            }
                            other => other.clone(),
                        };
                        (k.clone(), bounded)
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// Ledger first, then the room line, then the wake. All best-effort: the
    /// decision was already made, and a closed room must not turn it into an
    /// error. The wake is published only after `with_rooms` has returned, so
    /// the allocating transaction has committed and the store guard is released.
    fn record(&self, record: &DeviceActionRecord, argv: Option<&[String]>) {
        record_ledger(self.ledger.as_deref(), record);
        let line = record.room_line(argv);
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
    fn settle(&mut self, outcome: Outcome, argv: Option<&[String]>) {
        let Some(mut record) = self.record.take() else {
            return;
        };
        record.duration_ms = self.started.elapsed().as_millis() as u64;
        record.result = outcome.as_str().to_string();
        record.status = outcome.status().to_string();
        self.binding.record(&record, argv);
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
        self.binding.record(&record, None);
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
        let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
        let device = text("device").unwrap_or_default();
        let action = text("action").unwrap_or_default();
        let reason = text("reason").unwrap_or_default();
        let args = args.get("args").cloned().unwrap_or(Value::Null);
        let outcome = self.binding.attempt(&device, &action, &args, &reason).await;
        match outcome {
            Ok((outcome, output, _)) => Ok(AgentToolResult::text(format!(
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
) -> Result<(Outcome, Option<String>, Option<Vec<String>>), Outcome> {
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
    record.reason = reason.to_string();
    let argv = build_argv(action_spec, args, &record.requester)?;
    *reservation =
        Some(reserve(binding.ledger.as_deref(), action_spec, record).map_err(Outcome::Refused)?);
    // A revocation during validation must not slip through.
    binding.authorize(&record.grant())?;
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
    Ok((outcome, output, Some(argv)))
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
            "not a record\n",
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

    #[test]
    fn quota_import_and_reopen_ignore_refusal_volume() {
        use std::io::Write as _;
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(LEDGER_FILE);
        let mut file = std::fs::File::create(&ledger).unwrap();
        let refused = json!({"status":"refused", "requester":"noise",
            "grant":"device:adb-rail:kill_switch", "reason":"x".repeat(450)});
        let noise = format!("{refused}\n").repeat(21_000);
        file.write_all(noise.as_bytes()).unwrap();
        assert!(file.metadata().unwrap().len() > 8 * 1024 * 1024);
        let today = Utc::now().date_naive();
        let midnight = today.and_hms_opt(0, 0, 0).unwrap().and_utc();
        let registry = DeviceRegistry::parse(REGISTRY).unwrap();
        let spec = registry
            .action_for_grant("device:adb-rail:kill_switch")
            .unwrap();
        for (requester, action) in [("other", "kill_switch"), ("noise", "status")] {
            let mut record = record_of("reserved", "reserved");
            record.requester = requester.into();
            record.action = action.into();
            // A paired reservation spanning midnight spends yesterday's cap only.
            for (seconds, status) in [(-1, "reserved"), (1, "ok")] {
                let ts = midnight + chrono::Duration::seconds(seconds);
                writeln!(file, "{}", json!({"ts":ts, "status":status, "attempt_id":"legacy",
                    "requester":requester, "grant":record.grant(), "args":{"large":"z".repeat(10000)}})).unwrap();
            }
            let imported = quota_load(&ledger, &record, today).unwrap();
            assert_eq!(imported.usage.used, 0);
            assert!(!imported.usage.pending);
            assert_eq!(imported.usage.last.unwrap().date_naive(), today);
            let guard = reserve(Some(&ledger), spec, &record).unwrap();
            record.status = "ok".into();
            record_ledger(Some(&ledger), &record);
            drop(guard);
            let mut cooled = quota_load(&ledger, &record, today).unwrap();
            assert_eq!(cooled.usage.used, 1);
            assert!(matches!(
                reserve(Some(&ledger), spec, &record),
                Err("cooldown_active")
            ));
            cooled.usage.last = Some(Utc::now() - chrono::Duration::minutes(10));
            quota_write(&quota_path(&ledger, &record), &cooled).unwrap();
            record.attempt_id = uuid::Uuid::new_v4().to_string();
            let guard = reserve(Some(&ledger), spec, &record).unwrap();
            record_ledger(Some(&ledger), &record);
            drop(guard);
            assert!(matches!(
                reserve(Some(&ledger), spec, &record),
                Err("daily_cap_reached")
            ));
            assert_eq!(
                quota_load(&ledger, &record, today.succ_opt().unwrap())
                    .unwrap()
                    .usage
                    .used,
                0
            );
        }
        assert!(std::fs::read_to_string(&ledger)
            .unwrap()
            .starts_with(&noise));
    }

    #[test]
    fn uncooled_actions_admit_overlapping_and_unfinished_reservations() {
        for (limits, expected) in [("", Ok(())), ("daily_cap = 2", Err("daily_cap_reached"))] {
            let tmp = tempfile::tempdir().unwrap();
            let ledger = tmp.path().join(LEDGER_FILE);
            let config = REGISTRY.replace(
                "daily_cap = 2\n        cooldown_minutes = 5\n        writes = true",
                limits,
            );
            let registry = DeviceRegistry::parse(&config).unwrap();
            let action = registry
                .action_for_grant("device:adb-rail:kill_switch")
                .unwrap();
            let reserve_one = || reserve(Some(&ledger), action, &record_of("reserved", "reserved"));
            let first = reserve_one().expect("first reservation");
            let second = reserve_one().expect("overlapping reservation");
            drop((first, second)); // Simulate restart without settling either attempt.
            assert_eq!(reserve_one().map(drop), expected);
        }
    }

    #[test]
    fn uncooled_settlements_date_a_newly_enabled_cooldown() {
        for limits in ["", "daily_cap = 3"] {
            for status in ["ok", "failed"] {
                let tmp = tempfile::tempdir().unwrap();
                let ledger = tmp.path().join(LEDGER_FILE);
                let config = REGISTRY.replace(
                    "daily_cap = 2\n        cooldown_minutes = 5\n        writes = true",
                    limits,
                );
                let registry = DeviceRegistry::parse(&config).unwrap();
                let action = registry
                    .action_for_grant("device:adb-rail:kill_switch")
                    .unwrap();
                let mut first = record_of(status, "allowed");
                let mut second = record_of(status, "allowed");
                first.requester = uuid::Uuid::new_v4().to_string();
                second.requester.clone_from(&first.requester);
                let active = reserve(Some(&ledger), action, &first).unwrap();
                let overlapping = reserve(Some(&ledger), action, &second).unwrap();
                let target = quota_path(&ledger, &first);
                assert!(!target.with_extension("fence").exists());
                for record in [&first, &second] {
                    let before = Utc::now();
                    record_ledger(Some(&ledger), record);
                    let reopened = quota_load(&ledger, record, before.date_naive()).unwrap();
                    assert!(reopened.usage.last.unwrap() >= before, "{limits}: {status}");
                    assert_eq!(reopened.usage.used, 2);
                    assert!(!reopened.usage.pending);
                    assert!(reopened.attempt.is_none());
                    assert!(!target.with_extension("fence").exists());
                }
                drop((active, overlapping));
                let cooled = DeviceRegistry::parse(&config.replace(
                    "reason_required = true",
                    "reason_required = true\n        cooldown_minutes = 5",
                ))
                .unwrap();
                assert!(matches!(
                    reserve(
                        Some(&ledger),
                        cooled.action_for_grant(&first.grant()).unwrap(),
                        &first
                    ),
                    Err("cooldown_active")
                ));
            }
        }
    }

    #[test]
    fn quota_failures_and_unfinished_dispatch_stay_fenced_after_reopen() {
        let registry = DeviceRegistry::parse(REGISTRY).unwrap();
        let spec = registry
            .action_for_grant("device:adb-rail:kill_switch")
            .unwrap();
        for failure in ["reservation", "unfinished", "quota", "file", "torn"] {
            let tmp = tempfile::tempdir().unwrap();
            let ledger = tmp.path().join(LEDGER_FILE);
            let mut record = record_of("reserved", "reserved");
            record.requester = "fault-fixture".into();
            quota_load(&ledger, &record, Utc::now().date_naive()).unwrap();
            if failure == "reservation" {
                let _fault = SyncFaultGuard::arm("quota");
                assert!(matches!(
                    reserve(Some(&ledger), spec, &record),
                    Err("ledger_unwritable")
                ));
            } else {
                drop(reserve(Some(&ledger), spec, &record).unwrap());
            }
            let target = quota_path(&ledger, &record);
            if !matches!(failure, "unfinished" | "reservation") {
                record.status = "failed".into();
                if failure == "torn" {
                    std::fs::write(&target, b"{").unwrap();
                } else {
                    let _fault = SyncFaultGuard::arm(failure);
                    record_ledger(Some(&ledger), &record);
                }
            }
            assert!(target.with_extension("fence").exists());
            if failure != "torn" {
                let mut quota = quota_load(&ledger, &record, Utc::now().date_naive()).unwrap();
                quota.usage.last = Some(Utc::now() - chrono::Duration::days(2));
                quota_write(&target, &quota).unwrap();
            }
            assert!(reserve(Some(&ledger), spec, &record).is_err(), "{failure}");
            record.requester = "unrelated".into();
            assert!(reserve(Some(&ledger), spec, &record).is_ok(), "{failure}");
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
            requester: "rt-ops".into(),
            room: "rt-hq".into(),
            device: "adb-rail".into(),
            action: "kill_switch".into(),
            args: json!({ "state": "on" }),
            reason: "drill".into(),
            result: result.into(),
            status: status.into(),
            duration_ms: 0,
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

    #[test]
    fn cooled_action_refuses_another_room_until_the_live_attempt_settles() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ledger = tmp.path().join(LEDGER_FILE);
        let registry = DeviceRegistry::parse(REGISTRY).unwrap();
        let action = registry
            .action_for_grant("device:adb-rail:kill_switch")
            .unwrap();
        let mut first = record_of("reserved", "reserved");
        first.requester = "overlap-fixture".into();
        let active = reserve(Some(&ledger), action, &first).expect("first reservation");

        // Move the reservation timestamp beyond the cooldown without waiting.
        let mut rows = ledger_lines(&ledger);
        rows[0]["ts"] = json!((Utc::now() - chrono::Duration::minutes(10)).to_rfc3339());
        std::fs::write(&ledger, format!("{}\n", rows[0])).expect("backdate the reservation");

        let mut second = record_of("reserved", "reserved");
        second.requester.clone_from(&first.requester);
        second.room = "another-room".into();
        assert!(matches!(
            reserve(Some(&ledger), action, &second),
            Err("cooldown_active")
        ));

        first.status = "ok".into();
        first.result = "allowed".into();
        record_ledger(Some(&ledger), &first);
        drop(active);
        assert!(matches!(
            reserve(Some(&ledger), action, &second),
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
        let mut quota = quota_load(&ledger, &second, Utc::now().date_naive()).unwrap();
        quota.usage.last = Some(Utc::now() - chrono::Duration::minutes(10));
        quota_write(&quota_path(&ledger, &second), &quota).unwrap();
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
        let ledger = tmp.path().join("ledger/device-actions.jsonl");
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
        assert_eq!(rows.len(), 2, "the reservation, then the refusal");
        assert_eq!(rows[1]["status"], "refused");
        assert_eq!(rows[1]["result"], "ledger_unwritable");
        assert!(room_rows
            .iter()
            .any(|line| line.contains("ledger_unwritable")));
        drop(fault);

        // A healthy ledger lets the same authorized action reach the runner.
        let tmp = tempfile::tempdir().expect("tempdir");
        let ledger = tmp.path().join("ledger/device-actions.jsonl");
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
