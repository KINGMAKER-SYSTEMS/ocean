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

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use ocean_core::{RoomMessageKind, RoomParticipantKind};
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::room_agent_authority::RoomAgentAdmission;
use crate::AppState;

/// The one reserved tool name. Ambient providers can never claim it.
pub(crate) const DEVICE_ACTION_TOOL: &str = "device_action";
/// Prefix of every device grant on the room capability grant lane.
pub(crate) const DEVICE_GRANT_PREFIX: &str = "device:";
/// Registry file inside the Ocean config dir.
pub(crate) const REGISTRY_FILE: &str = "devices.toml";
/// Append-only attempt ledger inside the Ocean state dir.
pub(crate) const LEDGER_FILE: &str = "device-actions.jsonl";
/// One ssh attempt, including the remote command's own runtime.
const SSH_TIMEOUT: Duration = Duration::from_secs(90);
/// stdout and stderr kept for the model. Output is never persisted.
const MAX_OUTPUT_CHARS: usize = 4000;
/// Upper bound of every string argument, whatever its rule.
const MAX_STRING_ARG_CHARS: usize = 200;
/// Upper bound of the reason the model gives.
const MAX_REASON_CHARS: usize = 500;
/// A ledger past either bound cannot be scanned to its end: it proves no
/// headroom, so a capped action and a cooled action both refuse.
const MAX_LEDGER_SCAN_BYTES: u64 = 8 * 1024 * 1024;
const MAX_LEDGER_SCAN_LINES: u64 = 20_000;
/// The `status` of a reservation row: written before ssh so a concurrent
/// attempt in another room sees the cap already spent.
const RESERVATION_STATUS: &str = "reserved";
/// Serializes the cap/cooldown check and its reservation per (requester,
/// grant) across every room of this daemon.
static RESERVATION_LOCKS: LazyLock<Mutex<HashMap<(String, String), Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// One argument slot's validation rule. Exactly one rule is set.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ArgRule {
    /// One of a fixed set of plain words.
    Enum(Vec<String>),
    /// Inclusive integer range.
    IntRange { min: i64, max: i64 },
    /// Must match this pattern whole and stay within [`MAX_STRING_ARG_CHARS`].
    Regex { pattern: String },
    /// Control-free text up to `max_length` characters.
    Text { max_length: usize },
}

impl ArgRule {
    fn matches(&self, value: &str) -> bool {
        if value.chars().count() > MAX_STRING_ARG_CHARS {
            return false;
        }
        match self {
            Self::Enum(values) => values.iter().any(|allowed| allowed == value),
            Self::IntRange { min, max } => value
                .parse::<i64>()
                .is_ok_and(|parsed| parsed >= *min && parsed <= *max),
            Self::Regex { pattern } => regex::Regex::new(&format!("^(?:{pattern})$"))
                .map(|re| re.is_match(value))
                .unwrap_or(false),
            Self::Text { max_length } => {
                value.chars().count() <= *max_length && !value.chars().any(char::is_control)
            }
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Enum(values) => format!("one of {}", values.join("|")),
            Self::IntRange { min, max } => format!("an integer {min}..={max}"),
            Self::Regex { pattern } => format!("text matching /{pattern}/"),
            Self::Text { max_length } => format!("text up to {max_length} characters"),
        }
    }

    /// The JSON Schema fragment the tool's parameter description shows.
    fn schema(&self) -> Value {
        match self {
            Self::Enum(values) => json!({ "type": "string", "enum": values }),
            Self::IntRange { .. } => {
                json!({ "type": "string", "description": self.describe() })
            }
            Self::Regex { pattern } => json!({ "type": "string", "pattern": pattern }),
            Self::Text { max_length } => json!({ "type": "string", "maxLength": max_length }),
        }
    }
}

/// One declared action on one device.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DeviceActionSpec {
    pub(crate) device: String,
    pub(crate) name: String,
    /// Fixed words, with whole-word `{slot}` placeholders for typed arguments.
    pub(crate) argv: Vec<String>,
    pub(crate) args: BTreeMap<String, ArgRule>,
    pub(crate) reason_required: bool,
    pub(crate) daily_cap: Option<u32>,
    pub(crate) cooldown_minutes: Option<u32>,
    pub(crate) writes: bool,
}

impl DeviceActionSpec {
    /// The grant that authorizes this action, on the room grant lane.
    pub(crate) fn grant(&self) -> String {
        format!("{DEVICE_GRANT_PREFIX}{}:{}", self.device, self.name)
    }

    /// Build the fixed argv from validated arguments.
    pub(crate) fn build_argv(&self, args: &Value) -> Result<Vec<String>, String> {
        let mut slots = BTreeMap::new();
        if !args.is_null() {
            let map = args
                .as_object()
                .ok_or_else(|| "`args` must be an object of named arguments".to_string())?;
            for (key, value) in map {
                let rule = self
                    .args
                    .get(key)
                    .ok_or_else(|| format!("`args.{key}` is not an argument of this action"))?;
                let text = value
                    .as_str()
                    .ok_or_else(|| format!("`args.{key}` must be a string"))?;
                if !rule.matches(text) {
                    return Err(format!(
                        "`args.{key}` is invalid: expected {}",
                        rule.describe()
                    ));
                }
                slots.insert(key.clone(), text.to_string());
            }
        }
        let missing: Vec<&str> = self
            .args
            .keys()
            .filter(|name| !slots.contains_key(*name))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Err(format!("`args` is missing: {}", missing.join(", ")));
        }
        self.argv
            .iter()
            .map(|word| match placeholder(word) {
                Some(slot) => slots
                    .get(slot)
                    .cloned()
                    .ok_or_else(|| format!("argv references undeclared argument `{slot}`")),
                None => Ok(word.clone()),
            })
            .collect()
    }
}

/// One device: an ssh alias and its dedicated key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Device {
    /// Registry name. The model and every log use this, never the alias.
    pub(crate) name: String,
    pub(crate) alias: String,
    pub(crate) identity_file: String,
    pub(crate) actions: Vec<DeviceActionSpec>,
}

/// The parsed registry: every device and action the operator declared.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DeviceRegistry {
    pub(crate) devices: Vec<Device>,
}

#[derive(Deserialize)]
struct RegistryFile {
    #[serde(default, rename = "device")]
    devices: Vec<DeviceFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceFile {
    name: String,
    ssh_alias: String,
    identity_file: String,
    #[serde(default, rename = "action")]
    actions: Vec<ActionFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionFile {
    name: String,
    argv: Vec<String>,
    #[serde(default, rename = "arg")]
    args: Vec<ArgFile>,
    #[serde(default)]
    reason_required: bool,
    #[serde(default)]
    daily_cap: Option<u32>,
    #[serde(default)]
    cooldown_minutes: Option<u32>,
    #[serde(default)]
    writes: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArgFile {
    name: String,
    #[serde(default, rename = "enum")]
    values: Option<Vec<String>>,
    #[serde(default)]
    min: Option<i64>,
    #[serde(default)]
    max: Option<i64>,
    #[serde(default)]
    regex: Option<String>,
    #[serde(default)]
    max_length: Option<usize>,
}

impl DeviceRegistry {
    /// Parse the registry. One invalid entry refuses the whole file: a device
    /// path that cannot be understood must be closed, never half-open.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let file: RegistryFile =
            toml::from_str(text).map_err(|error| format!("devices.toml is invalid: {error}"))?;
        let mut devices: Vec<Device> = Vec::new();
        for device in file.devices {
            let device_name = device.name.as_str();
            if !is_slug(device_name) || devices.iter().any(|d| d.name == device.name) {
                return Err(format!(
                    "device `{device_name}` needs a unique [a-z0-9_-] name"
                ));
            }
            for (field, value) in [
                ("ssh_alias", &device.ssh_alias),
                ("identity_file", &device.identity_file),
            ] {
                if value.trim().is_empty()
                    || value.len() > 256
                    || value.chars().any(|c| c.is_control())
                {
                    return Err(format!("device `{device_name}` needs a plain {field}"));
                }
            }
            if device.actions.is_empty() {
                return Err(format!("device `{device_name}` declares no action"));
            }
            let mut actions: Vec<DeviceActionSpec> = Vec::new();
            for action in device.actions {
                let action_name = action.name.as_str();
                if !is_slug(action_name) || actions.iter().any(|a| a.name == action.name) {
                    return Err(format!(
                        "action `{action_name}` on `{device_name}` needs a unique [a-z0-9_-] name"
                    ));
                }
                // The remote gate owns the command; an action with no fixed
                // word would hand the model a free-form shell.
                if action.argv.is_empty() {
                    return Err(format!(
                        "action `{device_name}.{action_name}` needs a fixed argv"
                    ));
                }
                if action.argv.iter().any(|word| {
                    word.is_empty() || word.len() > 256 || word.chars().any(|c| c.is_control())
                }) {
                    return Err(format!(
                        "action `{device_name}.{action_name}` has an invalid argv word"
                    ));
                }
                let mut args = BTreeMap::new();
                for mut arg in action.args {
                    if !is_slug(&arg.name) || args.contains_key(&arg.name) {
                        return Err(format!(
                            "argument `{}` on `{device_name}.{action_name}` needs a unique [a-z0-9_-] name",
                            arg.name
                        ));
                    }
                    let rule = arg.take_rule(device_name, action_name)?;
                    args.insert(arg.name, rule);
                }
                for word in &action.argv {
                    let undeclared = placeholder(word).filter(|slot| !args.contains_key(*slot));
                    if let Some(slot) = undeclared {
                        return Err(format!(
                            "argv of `{device_name}.{action_name}` references undeclared argument `{slot}`"
                        ));
                    }
                }
                actions.push(DeviceActionSpec {
                    device: device.name.clone(),
                    name: action.name,
                    argv: action.argv,
                    args,
                    reason_required: action.reason_required,
                    daily_cap: action.daily_cap,
                    cooldown_minutes: action.cooldown_minutes,
                    writes: action.writes,
                });
            }
            devices.push(Device {
                name: device.name,
                alias: device.ssh_alias,
                identity_file: device.identity_file,
                actions,
            });
        }
        Ok(Self { devices })
    }

    /// Load the registry from the Ocean config dir. Absent, unreadable or
    /// invalid all yield an empty registry and no device path.
    pub(crate) fn load(config_dir: &Path) -> Self {
        let path = config_dir.join(REGISTRY_FILE);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        match Self::parse(&text) {
            Ok(registry) => registry,
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "device registry refused; no device action is available");
                Self::default()
            }
        }
    }

    fn find(&self, device: &str, action: &str) -> Option<(&Device, &DeviceActionSpec)> {
        let device_spec = self.devices.iter().find(|d| d.name == device)?;
        let action_spec = device_spec.actions.iter().find(|a| a.name == action)?;
        Some((device_spec, action_spec))
    }

    /// Every `(device, action)` a grant in `grants` names.
    fn granted<'a>(&'a self, grants: &[String]) -> Vec<(&'a Device, &'a DeviceActionSpec)> {
        self.devices
            .iter()
            .flat_map(|device| device.actions.iter().map(move |action| (device, action)))
            .filter(|(_, action)| grants.iter().any(|grant| grant == &action.grant()))
            .collect()
    }
}

impl ArgFile {
    /// Exactly one rule, validated against the registry's own ceilings. Takes
    /// the rule fields and leaves `name` with the caller.
    fn take_rule(&mut self, device: &str, action: &str) -> Result<ArgRule, String> {
        let name = self.name.as_str();
        let set = [
            self.values.is_some(),
            self.min.is_some() || self.max.is_some(),
            self.regex.is_some(),
            self.max_length.is_some(),
        ];
        if set.iter().filter(|on| **on).count() != 1 {
            return Err(format!(
                "argument `{name}` on `{device}.{action}` needs exactly one of enum, min/max, regex, max_length"
            ));
        }
        if let Some(values) = self.values.take() {
            if values.is_empty() || values.iter().any(|v| !is_safe_word(v)) {
                return Err(format!(
                    "enum values on `{device}.{action}` must be short plain words"
                ));
            }
            return Ok(ArgRule::Enum(values));
        }
        if self.min.is_some() || self.max.is_some() {
            let (Some(min), Some(max)) = (self.min.take(), self.max.take()) else {
                return Err(format!(
                    "argument `{name}` on `{device}.{action}` needs both min and max"
                ));
            };
            if min > max {
                return Err(format!(
                    "argument `{name}` on `{device}.{action}` has min above max"
                ));
            }
            return Ok(ArgRule::IntRange { min, max });
        }
        if let Some(pattern) = self.regex.take() {
            if pattern.len() > 200 || regex::Regex::new(&pattern).is_err() {
                return Err(format!(
                    "regex on `{device}.{action}` must be a valid pattern of at most 200 characters"
                ));
            }
            return Ok(ArgRule::Regex { pattern });
        }
        let max_length = self.max_length.unwrap_or_default();
        if max_length == 0 || max_length > MAX_STRING_ARG_CHARS {
            return Err(format!(
                "max_length on `{device}.{action}` must be 1..={MAX_STRING_ARG_CHARS}"
            ));
        }
        Ok(ArgRule::Text { max_length })
    }
}

/// Every grant the registry can grant: one per declared action.
pub(crate) fn registry_grants(registry: &DeviceRegistry) -> Vec<String> {
    registry
        .devices
        .iter()
        .flat_map(|device| device.actions.iter().map(DeviceActionSpec::grant))
        .collect()
}

/// Whether `grant` names a declared action.
pub(crate) fn is_registry_grant(registry: &DeviceRegistry, grant: &str) -> bool {
    registry
        .devices
        .iter()
        .flat_map(|device| &device.actions)
        .any(|action| action.grant() == grant)
}

fn is_slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Enum members: no whitespace or shell metacharacters. Words are passed as
/// separate argv entries already, so this is belt to the device gate's braces.
fn is_safe_word(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// The `{slot}` a whole argv word names, if it is one.
fn placeholder(word: &str) -> Option<&str> {
    word.strip_prefix('{')
        .and_then(|w| w.strip_suffix('}'))
        .filter(|slot| is_slug(slot))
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
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct LedgerUsage {
    pub(crate) used: u64,
    pub(crate) last: Option<DateTime<Utc>>,
}

/// Where the ledger lives: `$XDG_STATE_HOME/ocean`, else `~/.local/state/ocean`.
/// The home is the one the config resolver selects: on Windows an absolute
/// `USERPROFILE` stands in when `HOME` is absent or not absolute. `None` is no
/// home at all: there is then nowhere a reservation could be written, so a
/// capped or cooled action refuses rather than run uncounted.
pub(crate) fn ledger_path() -> Option<PathBuf> {
    ledger_path_with(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("USERPROFILE").as_deref(),
    )
}

/// [`ledger_path`](fn@ledger_path) over explicit values, in the same precedence
/// order, so tests inject values instead of racing the process environment.
fn ledger_path_with(
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    profile: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(xdg) = xdg.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("ocean").join(LEDGER_FILE));
    }
    ledger_home_with(home, profile).map(|home| {
        PathBuf::from(home)
            .join(".local/state")
            .join("ocean")
            .join(LEDGER_FILE)
    })
}

/// The ledger's home directory, selected as `ocean_providers` selects the
/// config home: a non-empty `HOME`, and on Windows the first absolute of `HOME`
/// and `USERPROFILE`. An empty value is unset.
fn ledger_home_with(
    home: Option<&std::ffi::OsStr>,
    profile: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        [home, profile]
            .into_iter()
            .flatten()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .find(|path| path.is_absolute())
    }
    #[cfg(not(windows))]
    {
        let _ = profile;
        home.filter(|v| !v.is_empty()).map(PathBuf::from)
    }
}

/// The per-(requester, grant) lock that serializes the cap/cooldown check and
/// its reservation across every room of this daemon.
fn reservation_lock(requester: &str, grant: &str) -> Arc<Mutex<()>> {
    RESERVATION_LOCKS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .entry((requester.to_string(), grant.to_string()))
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Check the day's cap and the cooldown and write the reservation, as one
/// critical section per (requester, grant). Synchronous on purpose: the lock
/// is taken and released inside this function, so it is never held across the
/// ssh await. Two turns on the same grant cannot both read the same headroom:
/// the second waits for the first's reservation row, then sees that row. A
/// refusal writes no reservation; the caller records the refusal as usual.
///
/// A ledger that cannot be read to its end refuses: an unknown count proves
/// no headroom, and an unknown last attempt cannot be shown to have cooled.
/// So does a ledger with nowhere to live: when no state directory resolves
/// there is no file whose count could be trusted and nowhere the reservation
/// could land, so the action would run every time and never spend its cap.
/// The reservation row itself must land durably before ssh runs: a ledger
/// that cannot be written, or written and not yet on the storage the next
/// boot will read, proves no future reader a spent cap, so the attempt is
/// refused rather than run uncounted. Every append is flushed to stable
/// storage while the write lock is held, and a ledger created by this append
/// has every new directory of its path flushed too, so the new file's name,
/// and each new directory's name, survive as well.
fn reserve(
    ledger: Option<&Path>,
    action_spec: &DeviceActionSpec,
    requester: &str,
    grant: &str,
    record: &DeviceActionRecord,
) -> Result<(), &'static str> {
    let lock = reservation_lock(requester, grant);
    let _serialized = lock.lock().unwrap_or_else(|poison| poison.into_inner());
    let today = Utc::now().date_naive();
    if action_spec.daily_cap.is_some() || action_spec.cooldown_minutes.is_some() {
        // No resolved path is no ledger: there is no count to trust and no
        // reservation to write, so nothing reaches the device.
        let Some(ledger) = ledger else {
            return Err("ledger_unwritable");
        };
        let used = ledger_usage(Some(ledger), today, requester, grant)
            .map_err(|_| "ledger_unreadable")?
            .unwrap_or_default();
        if let Some(cap) = action_spec.daily_cap {
            if used.used >= u64::from(cap) {
                return Err("daily_cap_reached");
            }
        }
        if let Some(minutes) = action_spec.cooldown_minutes {
            if let Some(last) = used.last {
                let cooled = last + chrono::Duration::minutes(i64::from(minutes));
                if Utc::now() < cooled {
                    return Err("cooldown_active");
                }
            }
        }
    }
    // The reservation claims the cap now. It is never shown in the room.
    let mut reservation = record.clone();
    reservation.result = "reserved".into();
    reservation.status = RESERVATION_STATUS.into();
    append_ledger(ledger, &reservation).map_err(|_| "ledger_unwritable")
}

/// Every append to the ledger, from any room, goes through this one lock so a
/// complete JSONL record is the only thing another writer or reader ever sees.
/// It is held for one whole append: the write, and the flush to stable storage
/// that follows it.
static LEDGER_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Append one attempt to the ledger, whole, in order and on stable storage.
/// `None` is nowhere to write: it is `Err`, because a caller that reports a
/// record it never wrote proves a later reader nothing. `reserve` turns that
/// into a refusal before anything reaches the device, and every other caller
/// treats the outcome already decided as final and logs the miss. The record
/// and its newline are one buffer under one lock, written with one
/// `write_all`, so two concurrent attempts can never interleave into a line
/// that no reader can parse. `sync_all` then forces the appended bytes to the
/// device, and when this append created the ledger, every directory this
/// append created on its way down is synced too, deepest first: syncing the
/// ledger's own parent makes the new file's name durable, and syncing each
/// new directory's parent makes that directory's name durable in turn. A
/// chain that stopped one link short would lose the whole new directory, and
/// with it the reservation, after a power loss right after ssh performed the
/// action. A sync failure is reported: an unconfirmed reservation is no
/// reservation.
fn append_ledger(path: Option<&Path>, record: &DeviceActionRecord) -> std::io::Result<()> {
    use std::io::Write as _;
    let Some(path) = path else {
        return Err(std::io::Error::other(
            "no state directory resolves, so there is no device action ledger",
        ));
    };
    let mut line = record.line().to_string().into_bytes();
    line.push(b'\n');
    let _serialized = LEDGER_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let parent = path.parent().unwrap_or(Path::new("."));
    let new_directories = create_ledger_dir_all(parent)?;
    let created = !new_directories.is_empty() || !path.exists();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(&line)?;
    ledger_sync_fault("file")?;
    file.sync_all()?;
    if created {
        // The ledger's name inside its parent first, then each new
        // directory's name inside its own parent, deepest first.
        sync_directory_entry(parent)?;
        sync_new_directories(&new_directories)?;
    }
    Ok(())
}

/// Create `directory` and every missing ancestor. Returns the directories
/// that did not exist before, deepest first, so the caller can make each new
/// name durable; an empty list means the path was already entirely in place.
fn create_ledger_dir_all(directory: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut missing: Vec<PathBuf> = Vec::new();
    for ancestor in directory.ancestors() {
        if ancestor.as_os_str().is_empty() || ancestor.exists() {
            break;
        }
        missing.push(ancestor.to_path_buf());
    }
    if missing.is_empty() {
        return Ok(missing);
    }
    std::fs::create_dir_all(directory)?;
    Ok(missing)
}

/// Make every directory in `created` durable, deepest first. A directory's own
/// name lives in its parent, so a new directory is durable once its parent is
/// synced: syncing each created directory's parent in order, deepest first,
/// persists the whole new chain down from the first ancestor that already
/// existed. (Syncing the ledger's own parent, which the caller does first,
/// persists the ledger's name inside the deepest new directory.) Stopping one
/// link short would leave a new directory name unconfirmed, and with it the
/// reservation, after a power loss right after ssh performed the action.
fn sync_new_directories(created: &[PathBuf]) -> std::io::Result<()> {
    for directory in created {
        let Some(parent) = directory
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        else {
            continue;
        };
        sync_directory_entry(parent)?;
    }
    Ok(())
}

/// Flush a directory entry to stable storage. On Unix, opening the directory
/// read-only and calling `sync_all` makes the new entry's name durable; on
/// platforms without that guarantee the entry is already as durable as the
/// platform makes it. The fault hook is consulted on every platform, so the
/// two barriers stay testable where the directory sync itself is a no-op.
#[cfg(unix)]
fn sync_directory_entry(directory: &Path) -> std::io::Result<()> {
    ledger_sync_fault("directory")?;
    std::fs::File::open(directory)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory_entry(_directory: &Path) -> std::io::Result<()> {
    ledger_sync_fault("directory")
}

// Test-only fault injection for the two durability barriers, so a test can
// prove a sync failure refuses the attempt before ssh, and a count of every
// directory barrier reached, so a test can prove each new ancestor directory
// was made durable. Both are no-ops in production. The cell is thread-local
// on purpose: the hooks run on whichever thread is inside `append_ledger`,
// which in the daemon is the caller's thread, since nothing here spawns.
#[cfg(test)]
thread_local! {
    static LEDGER_SYNC_FAULT: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
    static LEDGER_DIRECTORY_SYNCS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn ledger_sync_fault(barrier: &'static str) -> std::io::Result<()> {
    if barrier == "directory" {
        LEDGER_DIRECTORY_SYNCS.with(|syncs| syncs.set(syncs.get() + 1));
    }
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
    if let Err(error) = append_ledger(path, record) {
        tracing::warn!(path = %path.map(|p| p.display().to_string()).unwrap_or_default(), %error, "device action ledger append failed");
    }
}

/// A ledger scan that could not be completed: the file is past a scan bound
/// or stopped mid-read. Its count is unknown, so no cap can be proven and no
/// cooldown can be dated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LedgerUnreadable;

/// Count today's attempts by `requester` on `grant`, and the time of the most
/// recent one. `Ok(None)` is a ledger no attempt of this requester and grant
/// has ever reached; `Err` is a ledger that could not be read to its end.
fn ledger_usage(
    path: Option<&Path>,
    today: NaiveDate,
    requester: &str,
    grant: &str,
) -> Result<Option<LedgerUsage>, LedgerUnreadable> {
    let Some(path) = path else {
        return Ok(None);
    };
    match std::fs::File::open(path) {
        Ok(file) => usage_from_reader(file, today, requester, grant).map(Some),
        // A ledger that has never been written proves headroom: nothing has
        // run. Any other open failure (permissions, a directory) proves
        // nothing, so it is unreadable.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(LedgerUnreadable),
    }
}

/// Read the ledger line by line, bounded in bytes and lines. Past either bound
/// the read is incomplete and the scan fails: a ledger too large to read
/// cannot prove headroom for a cap or date a cooldown, so both refuse.
///
/// One unit of usage is one `reserved` row: every attempt that claims the cap
/// writes exactly one before ssh, and its settled `ok`/`failed` row carries the
/// same `attempt_id`, so the settled row adds nothing to the count. (A settled
/// row with no reservation of its own still counts, so a ledger written before
/// attempt ids existed cannot read as unused.) The settled row is what dates
/// the attempt: the most recent time comes from whichever row of an attempt is
/// latest, so the cooldown starts when the device answered, not when the cap
/// was claimed. Only an attempt that reached the device spends the cap or
/// starts the cooldown; a refusal before ssh touched nothing.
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
    let mut reserved_ids: Vec<String> = Vec::new();
    let mut line = String::new();
    let (mut bytes, mut lines) = (0u64, 0u64);
    loop {
        line.clear();
        let read = match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(n) => n as u64,
            // A crash mid-append leaves a partial final line, which is not a
            // record. Any other read failure (or invalid UTF-8) means the rest
            // of the ledger is unknown: the count is unknown, so refuse.
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(LedgerUnreadable),
        };
        bytes += read;
        lines += 1;
        if bytes > MAX_LEDGER_SCAN_BYTES || lines > MAX_LEDGER_SCAN_LINES {
            tracing::warn!(
                "device action ledger is too large to scan; refusing capped and cooled actions"
            );
            return Err(LedgerUnreadable);
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            // Not a record (a blank or torn line). It proves nothing either way.
            continue;
        };
        let field = |name: &str| value.get(name).and_then(Value::as_str);
        let status = field("status");
        if field("requester") != Some(requester) || field("grant") != Some(grant) {
            continue;
        }
        let Some(ts) = field("ts").and_then(|ts| DateTime::parse_from_rfc3339(ts).ok()) else {
            continue;
        };
        let ts = ts.with_timezone(&Utc);
        match status {
            Some(RESERVATION_STATUS) => {
                if let Some(id) = field("attempt_id") {
                    reserved_ids.push(id.to_string());
                }
                if ts.date_naive() == today {
                    usage.used += 1;
                }
                usage.last = Some(usage.last.map_or(ts, |previous| previous.max(ts)));
            }
            Some("ok") | Some("failed") => {
                // The latest attempt is dated by when the device answered, not
                // by when the cap was claimed: a cooldown that started at the
                // reservation would have been running while ssh was still busy,
                // so an action that runs longer than its cooldown could start
                // again the moment it finished. The settled row always moves
                // the timestamp, before the count deduplication below.
                usage.last = Some(usage.last.map_or(ts, |previous| previous.max(ts)));
                // The settled half of a reserved attempt adds nothing to the
                // day's count: its reservation already spent it.
                let settled_id = field("attempt_id");
                if settled_id.is_some_and(|id| reserved_ids.iter().any(|r| r == id)) {
                    continue;
                }
                if ts.date_naive() == today {
                    usage.used += 1;
                }
            }
            _ => {}
        }
    }
    Ok(usage)
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

/// What one ssh attempt produced.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DeviceRun {
    pub(crate) exit_code: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl DeviceRun {
    /// `stdout` then stderr kept for the model, each bounded on its own. A
    /// stderr with no final newline, or one cut by the bound, is still
    /// reported: a warning the device printed is not dropped for its shape.
    fn output(&self) -> String {
        let mut out = truncate(&self.stdout);
        let stderr = truncate(&self.stderr);
        if !stderr.is_empty() {
            out.push_str("\nstderr: ");
            out.push_str(stderr.trim_end_matches('\n'));
            out.push('\n');
        }
        out
    }
}

/// Runs the fixed argv on a device. Production is [`SshRunner`]; tests stub it.
#[async_trait]
pub(crate) trait DeviceRunner: Send + Sync {
    async fn run(
        &self,
        alias: &str,
        identity_file: &str,
        argv: &[String],
    ) -> Result<DeviceRun, String>;
}

/// `ssh -i <key> -o BatchMode=yes -o ConnectTimeout=10 -- <alias> <argv>`.
///
/// The one `--` ends ssh's own options, so no remote word can be parsed as
/// one. ssh takes a destination and then a remote command; it has no second
/// delimiter, so a remote word `--` would reach the device verbatim.
///
/// ssh joins the remote words into one string that the remote login shell
/// re-splits, so separate local arguments do not preserve a validated boundary:
/// `a lighthouse` would arrive as two arguments. Every word is therefore
/// POSIX shell-quoted into exactly one remote word. The device-side
/// forced-command gate receives the validated argv back, word for word.
pub(crate) fn ssh_command(
    alias: &str,
    identity_file: &str,
    argv: &[String],
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("ssh");
    command
        .arg("-i")
        .arg(identity_file)
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("ConnectTimeout=10")
        .arg("--")
        .arg(alias)
        .arg(remote_command(argv));
    command
}

/// Quote one word so a POSIX shell reads it back as exactly this word: wrap
/// it in single quotes and splice each embedded `'` as `'\''`. An empty word
/// becomes `''`. Nothing else is interpreted.
fn shell_word(word: &str) -> String {
    let mut quoted = String::with_capacity(word.len() + 2);
    quoted.push('\'');
    for (index, part) in word.split('\'').enumerate() {
        if index > 0 {
            quoted.push_str("'\\''");
        }
        quoted.push_str(part);
    }
    quoted.push('\'');
    quoted
}

/// The one remote string ssh hands to the device's login shell.
pub(crate) fn remote_command(argv: &[String]) -> String {
    argv.iter()
        .map(|word| shell_word(word))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Most stdout, and most stderr, one attempt keeps in memory. A noisy device
/// command is drained past this bound and discarded, never buffered whole in
/// the shared daemon; the model sees at most [`MAX_OUTPUT_CHARS`] of each.
const MAX_CAPTURED_STREAM_BYTES: usize = 64 * 1024;

struct SshRunner;

#[async_trait]
impl DeviceRunner for SshRunner {
    async fn run(
        &self,
        alias: &str,
        identity_file: &str,
        argv: &[String],
    ) -> Result<DeviceRun, String> {
        let mut command = ssh_command(alias, identity_file, argv);
        command.stdin(std::process::Stdio::null());
        command.kill_on_drop(true);
        let child = command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|_| "could not start".to_string())?;
        let drain = drain_child(child);
        Ok(tokio::time::timeout(SSH_TIMEOUT, drain)
            .await
            .map_err(|_| "timed out".to_string())?
            .map_err(|_| "could not start".to_string())?)
    }
}

/// Drain one ssh child's stdout and stderr concurrently, each keeping at most
/// [`MAX_CAPTURED_STREAM_BYTES`] and discarding the rest, then reap its exit
/// status. Bounded on both pipes at once so neither can stall the other, and
/// so a command that floods output cannot grow the daemon's memory until the
/// timeout. `kill_on_drop` ends the child if this future is dropped.
async fn drain_child(mut child: tokio::process::Child) -> std::io::Result<DeviceRun> {
    use tokio::io::AsyncReadExt;

    /// Keep the first `limit` bytes of one pipe and drain the rest, so a
    /// flooding command cannot stall its sibling pipe or grow memory. Generic
    /// over either pipe: `ChildStdout` and `ChildStderr` are distinct types.
    async fn read_bounded<P: tokio::io::AsyncRead + Unpin>(
        pipe: Option<P>,
        limit: usize,
    ) -> Vec<u8> {
        let mut kept = Vec::new();
        let Some(mut pipe) = pipe else {
            return kept;
        };
        let mut buffer = [0u8; 8192];
        loop {
            let read = match pipe.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            let room = limit.saturating_sub(kept.len());
            kept.extend_from_slice(&buffer[..read.min(room)]);
        }
        kept
    }

    // Both pipes are taken out before either read is polled, then drained
    // concurrently so neither can stall the other; a missing one is empty.
    let (stdout, stderr) = tokio::join!(
        read_bounded(child.stdout.take(), MAX_CAPTURED_STREAM_BYTES),
        read_bounded(child.stderr.take(), MAX_CAPTURED_STREAM_BYTES),
    );
    let status = child.wait().await?;
    Ok(DeviceRun {
        exit_code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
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
                "this action ran recently and is cooling down. Do not retry yet."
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
pub(crate) struct DeviceToolBinding {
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
    pub(crate) runner: Arc<dyn DeviceRunner>,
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
            .room_capability_grants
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
            argv: None,
            reserved: false,
        };
        let decided: Result<(Outcome, Option<String>, Option<Vec<String>>), Outcome> =
            if device == Label::Unknown || action == Label::Unknown {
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
                let decided = match do_run(
                    self,
                    &DeviceActionRecord::checked(device.clone()),
                    &DeviceActionRecord::checked(action.clone()),
                    args,
                    reason,
                    record,
                    &mut guard.reserved,
                )
                .await
                {
                    Ok(run) => Ok(run),
                    Err(outcome) => Err(outcome),
                };
                decided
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
                                Value::String(s.chars().take(MAX_STRING_ARG_CHARS + 1).collect())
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
    argv: Option<Vec<String>>,
    /// Set once the reservation row was written: the cap was claimed, so an
    /// interrupted attempt counts like a failed run that reached the device.
    reserved: bool,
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
        if !self.reserved {
            record.result = "interrupted".into();
            record.status = "refused".into();
        } else {
            record.result = Outcome::Interrupted.as_str().into();
            record.status = Outcome::Interrupted.status().into();
        }
        self.binding.record(&record, self.argv.as_deref());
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
            .registry
            .granted(&self.binding.grants)
            .iter()
            .any(|(_, action)| action.writes)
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
pub(crate) fn device_tool(binding: DeviceToolBinding) -> Option<SharedTool> {
    let granted = binding.registry.granted(&binding.grants);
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
/// 5. the day's cap and the cooldown, read from the ledger and reserved
///    atomically per (requester, grant) before anything is awaited; a ledger
///    that cannot be read to its end, or whose reservation cannot be written
///    to stable storage, refuses here, so neither a cap nor a cooldown is ever
///    skipped for want of a count. The reservation lock is released as soon as
///    the reservation row is durable and is never held across the await in
///    step 6;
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
    reserved: &mut bool,
) -> Result<(Outcome, Option<String>, Option<Vec<String>>), Outcome> {
    let requester = binding.authorize(&record.grant())?;
    let Some((device_spec, action_spec)) = binding.registry.find(device, action) else {
        return Err(Outcome::Refused("device_grant_required"));
    };
    // The requester is the binding's agent member id, and nothing else: the
    // model has no field that reaches this value.
    record.requester = requester.requester.clone();
    let reason = reason.trim();
    if action_spec.reason_required && reason.is_empty() {
        return Err(Outcome::Refused("reason_required"));
    }
    if reason.chars().count() > MAX_REASON_CHARS {
        return Err(Outcome::Refused("reason_too_long"));
    }
    record.reason = reason.to_string();
    let argv = action_spec
        .build_argv(args)
        .map_err(|_| Outcome::Refused("invalid_argument"))?;
    // Reserve the day's cap and the cooldown under one lock keyed by
    // (requester, grant), across every room, and write the reservation to the
    // ledger, flushed to stable storage, before ssh is awaited. The lock
    // covers exactly the check-and-reserve and is released before this
    // function awaits, so no turn holds it while ssh runs.
    if action_spec.daily_cap.is_some() || action_spec.cooldown_minutes.is_some() {
        reserve(
            binding.ledger.as_deref(),
            action_spec,
            &requester.requester,
            &record.grant(),
            record,
        )
        .map_err(Outcome::Refused)?;
    }
    *reserved = true;
    // A revocation during validation must not slip through.
    binding.authorize(&record.grant())?;
    let run = binding
        .runner
        .run(&device_spec.alias, &device_spec.identity_file, &argv)
        .await;
    let (outcome, output) = match run {
        Ok(run) if run.exit_code == 0 => (Outcome::Allowed, Some(run.output())),
        Ok(run) => (
            Outcome::DeviceFailed,
            Some(format!(
                "exit code {}\n{}{}",
                run.exit_code,
                truncate(&run.stdout),
                truncate(&run.stderr)
            )),
        ),
        Err(_) => (Outcome::TransportFailed, None),
    };
    Ok((outcome, output, Some(argv)))
}

/// The catalog the model reads: granted actions, their arguments, caps, and
/// whether a reason is required.
fn describe(granted: &[(&Device, &DeviceActionSpec)]) -> String {
    let mut lines = String::from(
        "Run one fixed, operator-declared command on a device this room has granted you. \
         You never write the command: choose `device` and `action` below and pass the declared \
         arguments in `args`. Every call is logged under your agent id; a failure is reported once \
         and is never retried. Granted actions:",
    );
    for (device, action) in granted {
        lines.push_str(&format!(
            "\n- {}.{} ({}):",
            device.name,
            action.name,
            if action.writes { "write" } else { "read" }
        ));
        for (name, rule) in &action.args {
            lines.push_str(&format!(" {name} = {};", rule.describe()));
        }
        if action.reason_required {
            lines.push_str(" requires `reason`;");
        }
        if let Some(cap) = action.daily_cap {
            lines.push_str(&format!(" at most {cap} per day;"));
        }
        if let Some(minutes) = action.cooldown_minutes {
            lines.push_str(&format!(" {minutes} minute cooldown;"));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::{RoomKey, RoomParticipant};
    use ocean_store::RoomStore as _;

    #[test]
    fn shell_word_round_trips_through_a_posix_shell() {
        assert_eq!(shell_word(""), "''");
        assert_eq!(shell_word("status"), "'status'");
        // An embedded quote closes, splices a literal `'`, and reopens.
        assert_eq!(shell_word("it's"), "'it'\\''s'");
        // Every character that a shell would otherwise read is inert.
        assert_eq!(shell_word("a b;$(id)`x`\\\"y\""), "'a b;$(id)`x`\\\"y\"'");
        assert_eq!(shell_word("a'b'c"), "'a'\\''b'\\''c'");
    }

    #[test]
    fn remote_command_is_one_shell_word_per_validated_argument() {
        let argv = ["rail", "operator", "phone", "pause", "It's ring \"1\""].map(String::from);
        assert_eq!(
            remote_command(&argv),
            "'rail' 'operator' 'phone' 'pause' 'It'\\''s ring \"1\"'"
        );
        assert_eq!(remote_command(&[]), "");
    }

    #[test]
    fn remote_command_round_trips_word_for_word() {
        // What the device's login shell hands back must equal the validated
        // argv, so a `bash -c` over the quoted string is a faithful check. The
        // words are read back by index, not by splitting on newlines: a word
        // that itself contains a newline, or the empty word, would otherwise
        // be miscounted by the reader, not by the quoting.
        let words = [
            "a lighthouse",
            "--",
            "'",
            "",
            "$(reboot)",
            "line\nbreak",
            "\\'; rm -rf /",
        ];
        let argv: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        let script = format!(
            "for w in {}; do printf '%s\\0' \"$w\"; done",
            remote_command(&argv)
        );
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(&script)
            .output()
            .expect("bash");
        let got: Vec<String> = output
            .stdout
            .split(|byte| *byte == 0)
            .map(|word| String::from_utf8_lossy(word).into_owned())
            .collect();
        let got = &got[..got.len().saturating_sub(1)];
        assert_eq!(got, words);
    }

    fn registry() -> DeviceRegistry {
        DeviceRegistry::parse(
            r#"
            [[device]]
            name = "adb-rail"
            ssh_alias = "adb-rail"
            identity_file = "/keys/ocean-adb-rail"

            [[device.action]]
            name = "kill_switch"
            argv = ["rail", "operator", "kill-switch", "{state}"]
            reason_required = true
            daily_cap = 2
            cooldown_minutes = 5
            writes = true
            [[device.action.arg]]
            name = "state"
            enum = ["on", "off"]

            [[device.action]]
            name = "status"
            argv = ["rail", "operator", "status", "--json"]

            [[device.action]]
            name = "phone"
            argv = ["rail", "operator", "phone", "{phone}", "pause"]
            [[device.action.arg]]
            name = "phone"
            regex = "[a-z0-9-]{1,16}"
            "#,
        )
        .expect("registry")
    }

    #[test]
    fn bad_argument_is_refused_before_any_argv_exists() {
        let registry = registry();
        let (_, kill_switch) = registry.find("adb-rail", "kill_switch").expect("declared");
        // Not in the enum.
        assert!(kill_switch.build_argv(&json!({ "state": "half" })).is_err());
        // Unknown argument, non-string argument, missing argument.
        assert!(kill_switch
            .build_argv(&json!({ "state": "on", "extra": "x" }))
            .is_err());
        assert!(kill_switch.build_argv(&json!({ "state": 1 })).is_err());
        assert!(kill_switch.build_argv(&json!({})).is_err());
        assert!(kill_switch.build_argv(&json!("on")).is_err());
        let (_, phone) = registry.find("adb-rail", "phone").expect("declared");
        // Outside the regex, so it cannot become a shell word.
        assert!(phone.build_argv(&json!({ "phone": "a b;reboot" })).is_err());
    }

    #[test]
    fn granted_action_runs_with_the_exact_fixed_argv() {
        let registry = registry();
        let (_, kill_switch) = registry.find("adb-rail", "kill_switch").expect("declared");
        assert_eq!(
            kill_switch
                .build_argv(&json!({ "state": "off" }))
                .expect("valid"),
            ["rail", "operator", "kill-switch", "off"]
        );
        let (_, status) = registry.find("adb-rail", "status").expect("declared");
        assert_eq!(
            status.build_argv(&Value::Null).expect("valid"),
            ["rail", "operator", "status", "--json"]
        );
        assert_eq!(kill_switch.grant(), "device:adb-rail:kill_switch");
        assert!(!status.writes && kill_switch.writes);
    }

    #[test]
    fn registry_refuses_anything_that_could_become_a_free_form_shell() {
        let base = r#"
            [[device]]
            name = "{name}"
            ssh_alias = "host"
            identity_file = "/keys/k"
            [[device.action]]
            name = "{action}"
            argv = [{argv}]
            "#;
        let parse = |name: &str, action: &str, argv: &str| {
            DeviceRegistry::parse(
                &base
                    .replace("{name}", name)
                    .replace("{action}", action)
                    .replace("{argv}", argv),
            )
        };
        assert!(parse("adb-rail", "status", r#""rail""#).is_ok());
        // An action with no fixed word, an undeclared slot, a non-slug name.
        assert!(parse("adb-rail", "status", "").is_err());
        assert!(parse("adb-rail", "status", r#""{state}""#).is_err());
        assert!(parse("ADB", "status", r#""rail""#).is_err());
        assert!(parse("adb-rail", "do it", r#""rail""#).is_err());
        assert!(parse("adb rail", "status", r#""rail""#).is_err());
        // Two rules on one argument.
        assert!(parse(
            "adb-rail",
            "status",
            r#""rail", "{state}"
              [[device.action.arg]]
              name = "state"
              enum = ["on"]
              regex = "on""#
        )
        .is_err());
    }

    #[test]
    fn payments_are_not_a_grant_the_registry_can_declare() {
        // Grants exist only per declared action; nothing else is a registry grant.
        let registry = registry();
        assert!(is_registry_grant(&registry, "device:adb-rail:status"));
        for grant in [
            "payments",
            "device:adb-rail:reboot",
            "device:adb-rail",
            "device::",
        ] {
            assert!(!is_registry_grant(&registry, grant), "{grant}");
        }
        assert_eq!(
            registry_grants(&registry),
            [
                "device:adb-rail:kill_switch",
                "device:adb-rail:status",
                "device:adb-rail:phone"
            ]
        );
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

    /// A reader over a ledger of `(timestamp, status)` rows for one requester
    /// and grant, all with distinct attempt ids.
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
    fn settled_row_dates_the_attempt_and_only_its_own_reservation_is_free() {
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
        // Out-of-order rows still take the latest time. The count is
        // order-dependent on purpose, and only ever errs toward spending the
        // cap: a settled row written before its reservation is read counts on
        // its own (a ledger from before attempt ids existed reads the same
        // way), and the reservation behind it counts again. One attempt, two
        // units: the safe side to be wrong on. It is dated once.
        let usage = usage_of_rows(
            &[
                ("2026-12-03T10:00:04Z", "a", "ok"),
                ("2026-12-03T10:00:00Z", "a", "reserved"),
            ],
            today,
        );
        assert_eq!(usage.used, 2, "an orphaned settled row counts on its own");
        assert_eq!(
            usage.last.map(|t| t.to_rfc3339()),
            Some("2026-12-03T10:00:04+00:00".to_string())
        );
        // The same two rows in the order the ledger is written: once.
        let usage = usage_of_rows(
            &[
                ("2026-12-03T10:00:00Z", "a", "reserved"),
                ("2026-12-03T10:00:04Z", "a", "ok"),
            ],
            today,
        );
        assert_eq!(
            usage.used, 1,
            "a settled row adds nothing to its reservation"
        );
        assert_eq!(
            usage.last,
            usage_of_rows(&[("2026-12-03T10:00:04Z", "a", "ok")], today).last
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
        // A refusal touches neither the count nor the timestamp; only the
        // `ok` row before it is counted.
        let usage = usage_of_rows(
            &[
                ("2026-12-03T10:00:04Z", "a", "ok"),
                ("2026-12-03T10:05:00Z", "b", "refused"),
            ],
            today,
        );
        assert_eq!(
            usage.used, 1,
            "the unreserved ok row counts; the refusal does not"
        );
        assert_eq!(
            usage.last.map(|t| t.to_rfc3339()),
            Some("2026-12-03T10:00:04+00:00".to_string())
        );
    }

    // ---- Reservation durability ------------------------------------------

    /// Arms one durability barrier to fail once, and disarms it on drop so a
    /// panicked test cannot leak the fault into its neighbours.
    struct SyncFaultGuard(&'static str);

    impl SyncFaultGuard {
        fn arm(barrier: &'static str) -> Self {
            LEDGER_SYNC_FAULT.with(|fault| {
                assert!(fault.get().is_none(), "one armed fault at a time");
                fault.set(Some(barrier));
            });
            Self(barrier)
        }

        /// Directory barriers reached since the last read, then reset.
        fn directory_syncs() -> u32 {
            LEDGER_DIRECTORY_SYNCS.with(|syncs| syncs.replace(0))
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
        assert_eq!(SyncFaultGuard::directory_syncs(), 0);
        append_ledger(Some(path), &record_of("reserved", "reserved")).expect("created");
        // Two new directories (`state`, then `ocean`) and the new ledger: the
        // ledger's name inside `ocean`, `ocean`'s inside `state`, and
        // `state`'s inside the tempdir, so the whole chain survives a power
        // loss right after a capped action.
        assert_eq!(SyncFaultGuard::directory_syncs(), 3);
        append_ledger(Some(path), &record_of("ok", "allowed")).expect("appended");
        // An existing ledger syncs its bytes only: no directory is new.
        assert_eq!(SyncFaultGuard::directory_syncs(), 0);
        let rows = ledger_lines(&ledger);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["status"], "ok");
    }

    #[test]
    fn create_ledger_dir_all_reports_each_missing_ancestor_deepest_first() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let deep = tmp.path().join("a/b/c");
        assert!(create_ledger_dir_all(&deep).expect("created").is_empty() == false);
        assert_eq!(
            create_ledger_dir_all(&deep).expect("existing"),
            Vec::<PathBuf>::new(),
            "an existing path creates nothing"
        );
        // Only the missing tail is reported, deepest first.
        let tail = deep.join("d/e");
        let created = create_ledger_dir_all(&tail).expect("created");
        assert_eq!(
            created,
            [tail.clone(), tail.parent().unwrap().to_path_buf()]
        );
        assert!(tail.is_dir());
    }

    #[test]
    fn no_ledger_path_is_an_error_not_a_silent_success() {
        // Nothing resolves: no record is written, and the caller is told so.
        let error = append_ledger(None, &record_of("reserved", "reserved"))
            .expect_err("nowhere to write is not an appended record");
        assert!(error.to_string().contains("no state directory"), "{error}");
    }

    #[test]
    fn ledger_path_follows_the_config_resolver_precedence() {
        use std::ffi::OsStr;
        let xdg = PathBuf::from("/xdg").join("ocean").join(LEDGER_FILE);
        assert_eq!(
            ledger_path_with(Some(OsStr::new("/xdg")), Some(OsStr::new("/home")), None),
            Some(xdg.clone())
        );
        // An empty XDG value is unset.
        assert_eq!(
            ledger_path_with(Some(OsStr::new("")), Some(OsStr::new("/home")), None),
            Some(PathBuf::from("/home/.local/state/ocean").join(LEDGER_FILE))
        );
        // Neither set: no ledger.
        assert_eq!(ledger_path_with(None, None, None), None);
        assert_eq!(ledger_path_with(Some(OsStr::new("")), None, None), None);
        // An empty HOME is unset, on every platform.
        assert_eq!(ledger_path_with(None, Some(OsStr::new("")), None), None);
        // A non-absolute HOME: on Windows an absolute USERPROFILE stands in,
        // as the config resolver does; on Unix HOME is taken as given, as it
        // always has been.
        let profile = ledger_path_with(
            None,
            Some(OsStr::new("relative")),
            Some(OsStr::new("/users/me")),
        );
        if cfg!(windows) {
            assert_eq!(
                profile,
                Some(PathBuf::from("/users/me/.local/state/ocean").join(LEDGER_FILE))
            );
            // Windows: HOME wins when absolute, USERPROFILE when HOME is absent.
            assert_eq!(
                ledger_path_with(
                    Some(OsStr::new("")),
                    Some(OsStr::new("/home")),
                    Some(OsStr::new("/users/me"))
                ),
                Some(PathBuf::from("/home/.local/state/ocean").join(LEDGER_FILE))
            );
            assert_eq!(
                ledger_path_with(None, None, Some(OsStr::new("/users/me"))),
                Some(PathBuf::from("/users/me/.local/state/ocean").join(LEDGER_FILE))
            );
        } else {
            // Unix: USERPROFILE is not a selection input at all.
            assert_eq!(
                profile,
                Some(PathBuf::from("relative/.local/state/ocean").join(LEDGER_FILE))
            );
            assert_eq!(
                ledger_path_with(None, None, Some(OsStr::new("/users/me"))),
                None
            );
        }
    }

    #[test]
    fn a_failed_sync_refuses_the_reservation_before_anything_reaches_the_device() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let parent = tmp.path().join("state/ocean");
        let fresh = parent.join(LEDGER_FILE);
        // A ledger this append creates: the directory barrier fails.
        let _fault = SyncFaultGuard::arm("directory");
        let error = append_ledger(Some(fresh.as_path()), &record_of("reserved", "reserved"))
            .expect_err("an unconfirmed name is not a reservation");
        assert!(error.to_string().contains("directory"), "{error}");
        // The record was written and flushed; only its name is unconfirmed.
        assert_eq!(ledger_lines(&fresh).len(), 1);
        drop(_fault);

        // An existing ledger: the file barrier fails.
        let _fault = SyncFaultGuard::arm("file");
        let error = append_ledger(Some(fresh.as_path()), &record_of("reserved", "reserved"))
            .expect_err("an unconfirmed write is not a reservation");
        assert!(error.to_string().contains("file"), "{error}");
        assert_eq!(ledger_lines(&fresh).len(), 2);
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
            _identity_file: &str,
            argv: &[String],
        ) -> Result<DeviceRun, String> {
            self.runs.lock().unwrap().push(argv.to_vec());
            Ok(DeviceRun {
                exit_code: 0,
                stdout: "{}".into(),
                stderr: String::new(),
            })
        }
    }

    /// One admitted device tool over a real bound agent, with `grants` held by
    /// the binding and its ledger at `ledger`. Returns the executed result, the
    /// recording runner and the room's device-action lines as they stand once
    /// the execution has settled: read after `execute` returns, so the audit
    /// row this attempt appends is in them.
    async fn admitted_tool(
        tmp: &tempfile::TempDir,
        grants: &[&str],
        ledger: &Path,
    ) -> (
        Result<ocean_runtime::AgentToolResult, String>,
        Arc<RecordingRunner>,
        Vec<String>,
    ) {
        let (result, runner, state, room) = admitted_tool_executed(tmp, grants, ledger).await;
        (result, runner, recorded_device_lines(&state, &room))
    }

    /// The device-action audit lines a room's transcript holds.
    fn recorded_device_lines(state: &AppState, room: &RoomKey) -> Vec<String> {
        // `transcript` is the `RoomStore` trait method, so the trait is in
        // scope here and is what resolves the call.
        crate::persistent_rooms::with_rooms(state, |store| {
            use ocean_store::RoomStore as _;
            store.transcript(room, None)
        })
        .expect("transcript")
        .into_iter()
        .filter(|row| row.body.starts_with("device action "))
        .map(|row| row.body)
        .collect()
    }

    /// [`admitted_tool`] without the transcript read, handing back the room's
    /// state and key so a caller can read the audit lines itself or run more
    /// than one attempt against the same room.
    async fn admitted_tool_executed(
        tmp: &tempfile::TempDir,
        grants: &[&str],
        ledger: &Path,
    ) -> (
        Result<ocean_runtime::AgentToolResult, String>,
        Arc<RecordingRunner>,
        AppState,
        RoomKey,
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
            &format!("[agent]\ncapabilities = [{capabilities}]\n"),
            None,
        );
        std::env::set_var("OCEAN_AGENTS_DIR", &agents);
        // The registry the daemon reads at admission.
        std::fs::write(
            state.runtime.config_dir().join(REGISTRY_FILE),
            r#"
            [[device]]
            name = "adb-rail"
            ssh_alias = "adb-rail"
            identity_file = "/keys/ocean-adb-rail"

            [[device.action]]
            name = "kill_switch"
            argv = ["rail", "operator", "kill-switch", "{state}"]
            reason_required = true
            daily_cap = 2
            cooldown_minutes = 5
            writes = true
            [[device.action.arg]]
            name = "state"
            enum = ["on", "off"]
            "#,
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
            // The tool takes a clone; the fixture hands the original back so
            // the caller can read the room's audit lines once the attempt has
            // settled.
            state: state.clone(),
            admission: Arc::new(admission),
            registry: Arc::new(registry()),
            grants: grants.iter().map(|grant| grant.to_string()).collect(),
            ledger: Some(ledger.to_path_buf()),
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
        (result, runner, state, room)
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
        let _fault = SyncFaultGuard::arm("directory");
        let (result, runner, room_rows) = admitted_tool(&tmp, &grants, &ledger).await;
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
        // The refusal this attempt appended reached the bound room too: no
        // argv on a refused line, only the fixed code.
        assert_eq!(
            room_rows,
            ["device action adb-rail kill_switch refused (builder) ledger_unwritable"],
            "the room's audit line for this attempt"
        );
        drop(_fault);

        // The refusal this attempt appended reached the ledger the usual way:
        // the one-shot fault is spent, so this write is durable.
        assert_eq!(ledger_lines(&ledger).len(), 2, "still reservation, refusal");

        // The failed sync left the reservation row in the ledger. It was
        // written and flushed before its directory sync was refused, so the
        // next reader sees a spent unit of the cap and a cooldown that has
        // only just begun. `daily_cap = 2`, so one unit is left, but the
        // fixture's `cooldown_minutes = 5` is still running from that
        // reservation: the retry is refused for the cooldown, before ssh, and
        // appends its own refusal.
        let _restore = TestEnvRestore::capture(&[
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
        ]);
        let tmp = tempfile::tempdir().expect("tempdir");
        let (result, runner, room_rows) = admitted_tool(&tmp, &grants, &ledger).await;
        let refused = result.expect_err("a reservation still inside its cooldown refuses");
        assert!(
            refused.starts_with("cooldown_active:"),
            "wrong refusal: {refused}"
        );
        assert!(runner.runs.lock().unwrap().is_empty(), "ssh never ran");
        assert_eq!(
            room_rows,
            ["device action adb-rail kill_switch refused (builder) cooldown_active"],
            "the room's audit line for the refused retry"
        );
        let rows = ledger_lines(&ledger);
        assert_eq!(rows.len(), 3, "reservation, refusal, refusal");
        assert_eq!(rows[2]["status"], "refused");
        assert_eq!(rows[2]["result"], "cooldown_active");
        assert_eq!(
            rows[2]["requester"], "builder",
            "the refusal is logged under the binding's member id"
        );
        // A refusal that never reached ssh writes no reservation of its own,
        // so the cap still shows one unit spent by the interrupted attempt.
        assert_eq!(
            rows.iter()
                .filter(|row| row["status"] == RESERVATION_STATUS)
                .count(),
            1,
            "only the first attempt reserved"
        );

        // With the retained reservation aged past the cooldown, the healthy
        // ledger admits the retry: the same requester and grant, one unit of
        // the cap left, and this run spends it.
        age_ledger_rows(&ledger, chrono::Duration::minutes(10));
        let _restore = TestEnvRestore::capture(&[
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
        ]);
        let tmp = tempfile::tempdir().expect("tempdir");
        let (result, runner, room_rows) = admitted_tool(&tmp, &grants, &ledger).await;
        assert!(result.is_ok(), "the retry with a healthy ledger runs");
        assert_eq!(runner.runs.lock().unwrap().len(), 1);
        assert_eq!(
            runner.runs.lock().unwrap()[0],
            ["rail", "operator", "kill-switch", "on"]
        );
        assert_eq!(
            room_rows,
            ["device action adb-rail kill_switch ok (builder) allowed: rail operator kill-switch on"],
            "the allowed run is recorded with the argv it sent"
        );
        let rows = ledger_lines(&ledger);
        assert_eq!(
            rows.len(),
            5,
            "reservation, refusal, refusal, reservation, ok"
        );
        assert_eq!(rows[4]["status"], "ok");
        assert_eq!(rows[4]["result"], "allowed");
        assert_eq!(rows[4]["requester"], "builder", "the binding's member id");

        // Two reservations dated today: the cap is now spent, whatever the
        // clock says about the cooldown. The rows are aged again first, so the
        // fresh `ok` row cannot refuse this attempt for the cooldown instead;
        // the aged dates stay inside today, so the day's count is unchanged.
        age_ledger_rows(&ledger, chrono::Duration::minutes(10));
        let _restore = TestEnvRestore::capture(&[
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
        ]);
        let tmp = tempfile::tempdir().expect("tempdir");
        let (result, runner, _room_rows) = admitted_tool(&tmp, &grants, &ledger).await;
        let refused = result.expect_err("the cap is spent");
        assert!(
            refused.starts_with("daily_cap_reached:"),
            "wrong refusal: {refused}"
        );
        assert!(runner.runs.lock().unwrap().is_empty(), "ssh never ran");
    }

    /// Move every `ts` in the ledger back by `age`, in place. The daemon has
    /// no injectable clock: the ledger is the only time the cooldown reads,
    /// so a test ages the rows it wrote instead of waiting out the cooldown.
    fn age_ledger_rows(path: &Path, age: chrono::Duration) {
        let aged = ledger_lines(path)
            .into_iter()
            .map(|mut row| {
                let ts = row["ts"]
                    .as_str()
                    .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
                    .expect("every ledger row carries a whole rfc3339 `ts`")
                    - age;
                row["ts"] = Value::String(ts.to_rfc3339());
                row
            })
            .map(|row| format!("{}\n", row.to_string()))
            .collect::<String>();
        std::fs::write(path, aged).expect("age the ledger");
    }
}
