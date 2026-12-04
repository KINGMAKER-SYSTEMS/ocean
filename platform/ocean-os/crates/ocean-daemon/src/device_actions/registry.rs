//! Device action registry (#526): the daemon-owned `devices.toml` contract and
//! the pure argv/argument validation half of the device-action path.
//!
//! A room agent never sends free-form shell to a device. It names a declared
//! action, and the daemon builds one fixed argv from the registry: the template's
//! fixed words plus typed `{slot}` placeholders filled from validated arguments.
//! This file owns loading and validating that contract; `room_agent_authority.rs`
//! matches `device:<device>:<action>` grants against it before Room tool admission.
//!
//! The file lives in the daemon's Ocean config directory beside `member.toml`
//! and `rooms.db`. A missing, unreadable or invalid file is an EMPTY registry:
//! nothing is repaired or partially loaded, and with no registry no device grant
//! exists, so no room agent holds device authority.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// File name of the device registry inside the Ocean config directory.
pub(super) const DEVICES_FILE: &str = "devices.toml";

const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_DEVICES: usize = 64;
const MAX_ACTIONS_PER_DEVICE: usize = 128;
const MAX_ARGV_WORDS: usize = 64;
const MAX_ARGS_PER_ACTION: usize = 32;
const MAX_FIXED_WORD_CHARS: usize = 1024;
const MAX_PATTERN_CHARS: usize = 512;
const MAX_REASON_CHARS: usize = 1_000;
const MAX_ARG_CHARS: usize = 4_096;
const MAX_DAILY_CAP: u64 = 10_000;
const MAX_COOLDOWN_MINUTES: u64 = 60 * 24 * 366;

/// Namespace of a device-action grant: `device:<device>:<action>`.
pub(super) const DEVICE_GRANT_PREFIX: &str = "device:";

/// One validated entry of the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceActionSpec {
    device: String,
    action: String,
    /// Fixed words and typed slots in argv order. Exactly one `--requester`
    /// word is present, immediately before one `Requester` slot, so the host
    /// always injects who is asking.
    template: Vec<ArgvWord>,
    args: Vec<ArgSpec>,
    reason_required: bool,
    writes: bool,
    daily_cap: Option<u64>,
    cooldown_minutes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ArgvWord {
    Fixed(String),
    Slot(usize),
    /// The reserved `--requester` slot. Its value comes from the binding, never
    /// from the model.
    Requester,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ArgKind {
    /// Any string up to the length limit with no control characters.
    Text,
    /// The whole value must match this pattern (compared by its source text).
    Pattern { source: String },
    /// Exactly one of the listed values.
    Enum(Vec<String>),
    /// A decimal integer inside the inclusive range.
    Int { min: i64, max: i64 },
}

impl ArgKind {
    fn compile(source: &str) -> Result<Self, RegistryError> {
        regex::Regex::new(&bounded_pattern(source)?).map_err(|_| RegistryError::Invalid)?;
        Ok(Self::Pattern {
            source: source.to_string(),
        })
    }

    fn matches(&self, value: &str) -> Result<bool, RegistryError> {
        match self {
            Self::Text => Ok(true),
            Self::Pattern { source } => regex::Regex::new(&bounded_pattern(source)?)
                .map(|pattern| pattern.is_match(value))
                .map_err(|_| RegistryError::Invalid),
            Self::Enum(values) => Ok(values.iter().any(|allowed| allowed == value)),
            Self::Int { min, max } => Ok(value
                .parse::<i64>()
                .is_ok_and(|parsed| parsed >= *min && parsed <= *max)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ArgSpec {
    name: String,
    kind: ArgKind,
    max_chars: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Device {
    /// Tailscale ssh host alias Ocean dials (`ssh -o BatchMode=yes <alias>`).
    pub(super) ssh_alias: String,
    /// Absolute path to this device's own dedicated, restricted ssh key.
    pub(super) identity_file: String,
    actions: Vec<DeviceActionSpec>,
}

/// A whole `devices.toml`, already validated. Devices are kept in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DeviceRegistry {
    devices: BTreeMap<String, Device>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegistryError {
    /// The file is absent: an empty registry, not a misconfiguration.
    Missing,
    /// Present, but not a valid registry. Nothing is loaded.
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ArgError {
    UnknownArg,
    MissingArg,
    Empty,
    TooLong,
    Control,
    NotAllowed,
}

impl DeviceRegistry {
    /// Load `devices.toml` from the daemon's config directory.
    pub(crate) fn load(config_dir: &Path) -> Result<Self, RegistryError> {
        let path = config_dir.join(DEVICES_FILE);
        let bytes = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(_) => return Ok(Self::default()),
        };
        if !bytes.is_file() || bytes.len() > MAX_FILE_BYTES {
            return Err(RegistryError::Invalid);
        }
        let raw = std::fs::read_to_string(&path).map_err(|_| RegistryError::Invalid)?;
        Self::parse(&raw)
    }

    /// Parse and validate registry text. Every rule below fails the WHOLE file:
    /// a registry is one operator-authored unit, and a half-loaded one would
    /// silently grant less than the operator wrote or more than they checked.
    pub(super) fn parse(raw: &str) -> Result<Self, RegistryError> {
        if raw.len() as u64 > MAX_FILE_BYTES {
            return Err(RegistryError::Invalid);
        }
        let file: RegistryFile = toml::from_str(raw).map_err(|_| RegistryError::Invalid)?;
        let mut devices = BTreeMap::new();
        if file.devices.len() > MAX_DEVICES {
            return Err(RegistryError::Invalid);
        }
        for (device_id, table) in file.devices {
            let device_id = valid_name(&device_id).ok_or(RegistryError::Invalid)?;
            if table.actions.is_empty() || table.actions.len() > MAX_ACTIONS_PER_DEVICE {
                return Err(RegistryError::Invalid);
            }
            let identity_file = table.identity_file.trim().to_string();
            if !is_absolute_path(&identity_file) {
                return Err(RegistryError::Invalid);
            }
            let mut actions = Vec::with_capacity(table.actions.len());
            let mut seen = BTreeSet::new();
            for action in table.actions {
                let spec = DeviceActionSpec::build(device_id.clone(), action)?;
                if !seen.insert(spec.action.clone()) {
                    return Err(RegistryError::Invalid);
                }
                actions.push(spec);
            }
            devices.insert(
                device_id,
                Device {
                    ssh_alias: valid_name(&table.ssh_alias).ok_or(RegistryError::Invalid)?,
                    identity_file,
                    actions,
                },
            );
        }
        Ok(Self { devices })
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// The one device named by `device_id`, if the registry declares it.
    pub(super) fn device(&self, device_id: &str) -> Option<&Device> {
        self.devices.get(device_id)
    }

    /// Every grant string the registry can back, in `device:<device>:<action>`
    /// form. A grant outside this set names something that does not exist.
    #[cfg(test)]
    fn grant_ids(&self) -> Vec<String> {
        self.devices
            .values()
            .flat_map(|device| device.actions.iter().map(|a| a.grant_id()))
            .collect()
    }

    /// The action a `device:<device>:<action>` grant names, if the registry
    /// declares exactly it.
    pub(crate) fn action_for_grant(&self, grant: &str) -> Option<&DeviceActionSpec> {
        let (device, action) = split_grant(grant)?;
        self.devices.get(device)?.action(action)
    }
}

impl Device {
    /// The one action named `action` on this device.
    pub(super) fn action(&self, action: &str) -> Option<&DeviceActionSpec> {
        self.actions.iter().find(|spec| spec.action == action)
    }
}

impl DeviceActionSpec {
    fn build(device_id: String, action: ActionFile) -> Result<Self, RegistryError> {
        let action_name = valid_name(&action.name).ok_or(RegistryError::Invalid)?;
        if action.argv.len() > MAX_ARGV_WORDS
            || !action.argv.first().is_some_and(|word| is_fixed_word(word))
        {
            return Err(RegistryError::Invalid);
        }
        let mut declared: Vec<ArgSpec> = Vec::with_capacity(action.args.len());
        if action.args.len() > MAX_ARGS_PER_ACTION {
            return Err(RegistryError::Invalid);
        }
        let mut names = BTreeSet::new();
        for arg in action.args {
            let name = valid_name(&arg.name).ok_or(RegistryError::Invalid)?;
            if !names.insert(name.clone()) {
                return Err(RegistryError::Invalid);
            }
            let max_chars = match arg.max_chars {
                Some(max) if max > 0 && max <= MAX_ARG_CHARS => max,
                None => MAX_ARG_CHARS,
                // An out-of-range limit is a mistake, not a clamp request.
                Some(_) => return Err(RegistryError::Invalid),
            };
            let kind = match (arg.pattern, arg.one_of, arg.min, arg.max) {
                (Some(pattern), None, None, None) => ArgKind::compile(&pattern)?,
                (None, Some(values), None, None) => {
                    if values.is_empty() || values.len() > 64 {
                        return Err(RegistryError::Invalid);
                    }
                    let mut seen_values = BTreeSet::new();
                    for value in &values {
                        let value = valid_enum_value(value).ok_or(RegistryError::Invalid)?;
                        if !seen_values.insert(value.clone()) {
                            return Err(RegistryError::Invalid);
                        }
                    }
                    ArgKind::Enum(values)
                }
                (None, None, Some(min), Some(max)) if min <= max => ArgKind::Int { min, max },
                _ => return Err(RegistryError::Invalid),
            };
            declared.push(ArgSpec {
                name,
                kind,
                max_chars,
            });
        }
        let mut template = Vec::with_capacity(action.argv.len());
        let mut used_slots = BTreeSet::new();
        // `requester` may be declared as an ordinary argument name only in a
        // malformed registry: the name is the host's.
        if declared.iter().any(|spec| spec.name == "requester") {
            return Err(RegistryError::Invalid);
        }
        let mut requester_words = 0;
        let mut words = action.argv.iter().enumerate();
        while let Some((index, word)) = words.next() {
            if word == "--requester" {
                // Reserved for the host, exactly once: the flag is immediately
                // followed by the `{requester}` slot, and the pair is consumed
                // together so the slot is never read as an ordinary argument.
                requester_words += 1;
                if requester_words > 1
                    || action.argv.get(index + 1).map(String::as_str) != Some("{requester}")
                {
                    return Err(RegistryError::Invalid);
                }
                template.push(ArgvWord::Fixed("--requester".into()));
                template.push(ArgvWord::Requester);
                words.next();
            } else if let Some(name) = word
                .strip_prefix('{')
                .and_then(|rest| rest.strip_suffix('}'))
            {
                if name == "requester" {
                    // A requester slot that did not follow its flag.
                    return Err(RegistryError::Invalid);
                }
                let position = declared
                    .iter()
                    .position(|spec| spec.name == name)
                    .ok_or(RegistryError::Invalid)?;
                if !used_slots.insert(position) {
                    return Err(RegistryError::Invalid);
                }
                template.push(ArgvWord::Slot(position));
            } else if is_fixed_word(word) {
                template.push(ArgvWord::Fixed(word.clone()));
            } else {
                return Err(RegistryError::Invalid);
            }
        }
        if requester_words != 1 || used_slots.len() != declared.len() {
            return Err(RegistryError::Invalid);
        }
        if action
            .daily_cap
            .is_some_and(|cap| cap == 0 || cap > MAX_DAILY_CAP)
            || action
                .cooldown_minutes
                .is_some_and(|minutes| minutes == 0 || minutes > MAX_COOLDOWN_MINUTES)
        {
            return Err(RegistryError::Invalid);
        }
        if action.writes && (action.daily_cap.is_none() || action.cooldown_minutes.is_none()) {
            // Every writing path is bounded by the registry, never by trust in
            // the model. Read-only actions need neither.
            return Err(RegistryError::Invalid);
        }
        Ok(Self {
            action: action_name,
            device: device_id,
            template,
            args: declared,
            reason_required: action.reason_required,
            writes: action.writes,
            daily_cap: action.daily_cap,
            cooldown_minutes: action.cooldown_minutes,
        })
    }

    pub(super) fn device(&self) -> &str {
        &self.device
    }

    pub(super) fn action(&self) -> &str {
        &self.action
    }

    /// `device:<device>:<action>`, the exact grant string a binding must hold.
    #[cfg(test)]
    fn grant_id(&self) -> String {
        grant_id(&self.device, &self.action)
    }

    pub(super) fn argument_descriptions(&self) -> impl Iterator<Item = String> + '_ {
        self.args.iter().map(|arg| {
            let rule = match &arg.kind {
                ArgKind::Text => "text".to_owned(),
                ArgKind::Pattern { source } => format!("text matching /{source}/"),
                ArgKind::Enum(values) => format!("one of {}", values.join("|")),
                ArgKind::Int { min, max } => format!("an integer {min}..={max}"),
            };
            format!("{} = {rule} (up to {} characters)", arg.name, arg.max_chars)
        })
    }

    pub(super) fn reason_required(&self) -> bool {
        self.reason_required
    }

    pub(super) fn writes(&self) -> bool {
        self.writes
    }

    pub(super) fn daily_cap(&self) -> Option<u64> {
        self.daily_cap
    }

    pub(super) fn cooldown_minutes(&self) -> Option<u64> {
        self.cooldown_minutes
    }

    pub(super) fn validate_reason(&self, reason: Option<&str>) -> Result<(), ArgError> {
        let Some(reason) = reason else {
            // A silent action still accepts an optional reason; a declared
            // reason-required action refuses its absence.
            return if self.reason_required {
                Err(ArgError::MissingArg)
            } else {
                Ok(())
            };
        };
        if reason.trim().is_empty() {
            return Err(ArgError::Empty);
        }
        if reason.chars().count() > MAX_REASON_CHARS {
            return Err(ArgError::TooLong);
        }
        if reason.chars().any(char::is_control) {
            return Err(ArgError::Control);
        }
        Ok(())
    }

    /// Build the exact fixed argv for one invocation.
    ///
    /// `args` carries only the declared slots; `requester` comes from the
    /// binding and is never read from `args`. Every declared argument must be
    /// present and valid, no undeclared argument may ride along, and no value
    /// may smuggle shell syntax into a fixed word, because nothing here is ever
    /// passed to a shell: the result is one argv the host executes directly.
    pub(super) fn build_argv(
        &self,
        args: &BTreeMap<String, String>,
        requester: &str,
    ) -> Result<Vec<String>, ArgError> {
        for name in args.keys() {
            if !self.args.iter().any(|spec| &spec.name == name) {
                return Err(ArgError::UnknownArg);
            }
        }
        for spec in &self.args {
            let value = args.get(&spec.name).ok_or(ArgError::MissingArg)?;
            spec.validate(value)?;
        }
        if requester.trim().is_empty() || !is_requester(requester) {
            return Err(ArgError::NotAllowed);
        }
        let mut argv = Vec::with_capacity(self.template.len());
        for word in &self.template {
            match word {
                ArgvWord::Fixed(word) => argv.push(word.clone()),
                ArgvWord::Slot(position) => {
                    let spec = &self.args[*position];
                    argv.push(args[&spec.name].clone());
                }
                ArgvWord::Requester => argv.push(requester.to_string()),
            }
        }
        Ok(argv)
    }
}

impl ArgSpec {
    fn validate(&self, value: &str) -> Result<(), ArgError> {
        if value.is_empty() {
            return Err(ArgError::Empty);
        }
        if value.chars().count() > self.max_chars {
            return Err(ArgError::TooLong);
        }
        if value.chars().any(char::is_control) {
            return Err(ArgError::Control);
        }
        if value.starts_with('-') {
            return Err(ArgError::NotAllowed);
        }
        match self.kind.matches(value) {
            Ok(true) => Ok(()),
            // A pattern that fails to compile here was already refused at
            // parse time, so this arm is unreachable for any loaded registry;
            // an argument still never passes on it.
            Ok(false) | Err(_) => Err(ArgError::NotAllowed),
        }
    }
}

#[cfg(test)]
fn grant_id(device: &str, action: &str) -> String {
    format!("{DEVICE_GRANT_PREFIX}{device}:{action}")
}

/// Split `device:<device>:<action>` into its exact two parts. Anything else —
/// a different prefix, an empty segment, or a third colon — is not a grant.
pub(crate) fn split_grant(grant: &str) -> Option<(&str, &str)> {
    let rest = grant.strip_prefix(DEVICE_GRANT_PREFIX)?;
    let (device, action) = rest.split_once(':')?;
    if valid_name(device).is_none() || valid_name(action).is_none() {
        return None;
    }
    Some((device, action))
}

/// Device, action, and argument names are plain identifiers: they appear in
/// grants, logs and tool schemas, and must not be able to carry a `:` (which
/// would change how a grant splits), whitespace, or shell-active characters.
fn valid_name(value: &str) -> Option<String> {
    if value.is_empty() || value.len() > 64 || value != value.trim() {
        return None;
    }
    value
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        .then(|| value.to_string())
}

fn valid_enum_value(value: &str) -> Option<String> {
    if value.is_empty() || value.len() > 128 || value != value.trim() {
        return None;
    }
    value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '@' | '='))
        .then(|| value.to_string())
}

fn is_requester(value: &str) -> bool {
    // The agent member id is minted by `validate_member_id` on this daemon; a
    // token of the same shape is the only thing that may reach the device.
    !value.is_empty()
        && value.len() <= 256
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn is_absolute_path(value: &str) -> bool {
    value.starts_with('/') && !value.contains("..") && !value.chars().any(char::is_control)
}

/// A fixed argv word may carry anything a remote gate script can receive as
/// ONE argument, except a control character or an argument that would be read
/// as a shell operator by a sloppy consumer. It is never interpreted here.
fn is_fixed_word(word: &str) -> bool {
    !word.is_empty()
        && word.chars().count() <= MAX_FIXED_WORD_CHARS
        && !word.chars().any(char::is_control)
        && !word.contains('{')
        && !word.contains('}')
}

/// Patterns are anchored by the registry, never by the operator: a bare
/// `^foo` or `foo$` written by hand would otherwise turn a whole-match contract
/// into a partial one.
fn bounded_pattern(pattern: &str) -> Result<String, RegistryError> {
    if pattern.is_empty() || pattern.len() > MAX_PATTERN_CHARS || pattern != pattern.trim() {
        return Err(RegistryError::Invalid);
    }
    if pattern.starts_with('^') || pattern.ends_with('$') {
        return Err(RegistryError::Invalid);
    }
    Ok(format!("^(?:{pattern})$"))
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryFile {
    #[serde(default)]
    devices: BTreeMap<String, DeviceTable>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceTable {
    ssh_alias: String,
    identity_file: String,
    #[serde(default)]
    actions: Vec<ActionFile>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionFile {
    name: String,
    argv: Vec<String>,
    #[serde(default)]
    reason_required: bool,
    #[serde(default)]
    writes: bool,
    #[serde(default, rename = "arg")]
    args: Vec<ArgFile>,
    daily_cap: Option<u64>,
    cooldown_minutes: Option<u64>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ArgFile {
    name: String,
    pattern: Option<String>,
    one_of: Option<Vec<String>>,
    min: Option<i64>,
    max: Option<i64>,
    max_chars: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_in_device_example_loads_through_production_registry() {
        let config = tempfile::tempdir().expect("temporary config directory");
        std::fs::write(
            config.path().join(DEVICES_FILE),
            include_str!("../../../../docs/devices.toml.example"),
        )
        .unwrap();
        let registry = DeviceRegistry::load(config.path()).expect("example registry loads");
        assert_eq!(registry.devices.len(), 1);
        let examples = [
            ("comfyui_restart", vec![], true),
            ("render_submit", vec![("prompt", "example image")], true),
            ("render_status", vec![("job", "deadbeef")], false),
            ("status", vec![], false),
            ("kill_switch", vec![("state", "on")], true),
            ("phone_pause", vec![("phone", "1")], true),
            ("phone_resume", vec![("phone", "1")], true),
            (
                "request_post",
                vec![("request", "deadbeef"), ("force", "false")],
                true,
            ),
        ];
        assert_eq!(registry.grant_ids().len(), examples.len());
        for ((name, values, writes), command) in examples.into_iter().zip([
            "restart",
            "submit",
            "render-status",
            "status",
            "kill-switch",
            "phone-pause",
            "phone-resume",
            "request-post",
        ]) {
            let grant = format!("device:example_device:{name}");
            let action = registry.action_for_grant(&grant).expect("declared action");
            let argv = action.build_argv(&args(&values), "agent-example").unwrap();
            let mut expected = vec![
                "/nonexistent/ocean-example/device-gate".to_owned(),
                command.to_owned(),
                "--requester".to_owned(),
                "agent-example".to_owned(),
            ];
            for (arg, value) in &values {
                expected.extend([format!("--{arg}"), value.to_string()]);
            }
            assert_eq!(argv, expected, "fixed argv for {name}");
            assert_eq!(action.writes(), writes);
            assert_eq!(action.reason_required(), writes);
            if writes {
                assert!(action.validate_reason(None).is_err());
                assert_eq!(action.daily_cap(), Some(2));
                assert_eq!(action.cooldown_minutes(), Some(60));
            }
        }
        let long_prompt = "x".repeat(501);
        for (name, invalid) in [
            ("render_submit", vec![("prompt", "")]),
            ("render_submit", vec![("prompt", long_prompt.as_str())]),
            ("render_status", vec![("job", "deadbeef0")]),
            ("render_status", vec![("job", "DEADBEEF")]),
            ("kill_switch", vec![("state", "unknown")]),
            ("phone_pause", vec![("phone", "0")]),
            ("phone_pause", vec![("phone", "5")]),
            ("phone_resume", vec![("phone", "0")]),
            ("phone_resume", vec![("phone", "5")]),
            (
                "request_post",
                vec![("request", "invalid"), ("force", "false")],
            ),
        ] {
            let action = registry
                .action_for_grant(&format!("device:example_device:{name}"))
                .unwrap();
            assert!(action.build_argv(&args(&invalid), "agent-example").is_err());
        }
        let post = registry
            .action_for_grant("device:example_device:request_post")
            .unwrap();
        assert!(post
            .build_argv(&args(&[("request", "deadbeef")]), "agent-example")
            .is_err());
        assert!(post
            .build_argv(
                &args(&[("request", "deadbeef"), ("force", "yes")]),
                "agent-example"
            )
            .is_err());
    }

    #[test]
    fn command_word_cannot_come_from_a_tool_argument() {
        let registry = r#"
[devices.studio]
ssh_alias = "studio"
identity_file = "/keys/studio"
[[devices.studio.actions]]
name = "status"
argv = ["{command}", "--requester", "{requester}"]
[[devices.studio.actions.arg]]
name = "command"
one_of = ["status"]
"#;
        assert_eq!(DeviceRegistry::parse(registry), Err(RegistryError::Invalid));
    }

    const REGISTRY: &str = r#"
[devices.rt-studio]
ssh_alias = "rt-studio"
identity_file = "/Users/john/.ssh/ocean_rt-studio"

[[devices.rt-studio.actions]]
name = "render_submit"
argv = ["scripts/agent_render.py", "submit", "--requester", "{requester}", "--prompt", "{prompt}"]
reason_required = true
writes = true
daily_cap = 20
cooldown_minutes = 5

    [[devices.rt-studio.actions.arg]]
    name = "prompt"
    max_chars = 2000
    pattern = ".+"

[[devices.rt-studio.actions]]
name = "render_status"
argv = ["scripts/agent_render.py", "status", "--requester", "{requester}", "--job", "{job}"]

    [[devices.rt-studio.actions.arg]]
    name = "job"
    pattern = "[a-f0-9]{8}-[a-f0-9]{4}"

[devices.adb-rail]
ssh_alias = "adb-rail"
identity_file = "/Users/john/.ssh/ocean_adb-rail"

[[devices.adb-rail.actions]]
name = "kill_switch"
argv = ["ocean-gate.sh", "kill-switch", "--requester", "{requester}", "--state", "{state}"]
reason_required = true
writes = true
daily_cap = 20
cooldown_minutes = 5

    [[devices.adb-rail.actions.arg]]
    name = "state"
    one_of = ["on", "off"]

[[devices.adb-rail.actions]]
name = "phone_pause"
argv = ["rail", "operator", "phone", "--requester", "{requester}", "pause", "--phone", "{phone}"]

    [[devices.adb-rail.actions.arg]]
    name = "phone"
    min = 1
    max = 4
"#;

    fn registry() -> DeviceRegistry {
        DeviceRegistry::parse(REGISTRY).expect("fixture registry parses")
    }

    fn args(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn loads_the_fixture_with_distinct_devices_aliases_and_identities() {
        let registry = registry();
        assert_eq!(registry.devices.len(), 2);
        let studio = registry.device("rt-studio").expect("studio");
        let rail = registry.device("adb-rail").expect("rail");
        assert_eq!(studio.ssh_alias, "rt-studio");
        assert_eq!(studio.identity_file, "/Users/john/.ssh/ocean_rt-studio");
        assert_eq!(rail.ssh_alias, "adb-rail");
        assert_eq!(rail.identity_file, "/Users/john/.ssh/ocean_adb-rail");
        assert_ne!(studio.identity_file, rail.identity_file);
        assert_eq!(
            registry.grant_ids(),
            vec![
                "device:adb-rail:kill_switch",
                "device:adb-rail:phone_pause",
                "device:rt-studio:render_submit",
                "device:rt-studio:render_status",
            ]
        );
    }

    #[test]
    fn build_argv_keeps_fixed_words_and_fills_typed_whole_word_slots() {
        let registry = registry();
        let render = registry
            .action_for_grant("device:rt-studio:render_submit")
            .unwrap();
        let argv = render
            .build_argv(&args(&[("prompt", "a sunset over the bay")]), "rt-ops")
            .unwrap();
        assert_eq!(
            argv,
            vec![
                "scripts/agent_render.py",
                "submit",
                "--requester",
                "rt-ops",
                "--prompt",
                "a sunset over the bay",
            ]
        );
        let status = registry
            .action_for_grant("device:rt-studio:render_status")
            .unwrap();
        assert_eq!(
            status
                .build_argv(&args(&[("job", "0f1e2d3c-4b5a")]), "rt-ops")
                .unwrap(),
            vec![
                "scripts/agent_render.py",
                "status",
                "--requester",
                "rt-ops",
                "--job",
                "0f1e2d3c-4b5a",
            ]
        );
        let pause = registry
            .action_for_grant("device:adb-rail:phone_pause")
            .unwrap();
        assert_eq!(
            pause
                .build_argv(&args(&[("phone", "2")]), "rt-ops")
                .unwrap(),
            vec![
                "rail",
                "operator",
                "phone",
                "--requester",
                "rt-ops",
                "pause",
                "--phone",
                "2"
            ]
        );
        // Fixed words are data: a slot value never changes the word count.
        assert_eq!(argv.len(), render.template.len());
    }

    #[test]
    fn requester_is_reserved_for_the_host_and_never_taken_from_the_model() {
        let registry = registry();
        let render = registry
            .action_for_grant("device:rt-studio:render_submit")
            .unwrap();
        // The model passing its own requester is an undeclared argument.
        let error = render
            .build_argv(&args(&[("prompt", "x"), ("requester", "john")]), "rt-ops")
            .unwrap_err();
        assert_eq!(error, ArgError::UnknownArg);
        // Even when the host caller is handed a different requester, the argv
        // carries exactly what the binding said, and a malformed one is refused.
        let argv = render
            .build_argv(&args(&[("prompt", "x")]), "someone-else")
            .unwrap();
        assert_eq!(argv[3], "someone-else");
        assert_eq!(
            render
                .build_argv(&args(&[("prompt", "x")]), "")
                .unwrap_err(),
            ArgError::NotAllowed
        );
        assert_eq!(
            render
                .build_argv(&args(&[("prompt", "x")]), "rt ops; rm -rf /")
                .unwrap_err(),
            ArgError::NotAllowed
        );
        // `requester` cannot be declared as an ordinary argument...
        let declared = REGISTRY.replace(
            "    name = \"prompt\"\n    max_chars = 2000",
            "    name = \"prompt\"\n    max_chars = 2000\n\n    [[devices.rt-studio.actions.arg]]\n    name = \"requester\"",
        );
        assert_eq!(
            DeviceRegistry::parse(&declared).unwrap_err(),
            RegistryError::Invalid
        );
        // ...and the slot without its flag is refused.
        let orphan = REGISTRY.replace(
            "\"--requester\", \"{requester}\"",
            "\"--who\", \"{requester}\"",
        );
        assert_eq!(
            DeviceRegistry::parse(&orphan).unwrap_err(),
            RegistryError::Invalid
        );
        let flag_without_slot = REGISTRY.replace(
            "\"--requester\", \"{requester}\", \"--prompt\"",
            "\"--requester\", \"--prompt\"",
        );
        assert_eq!(
            DeviceRegistry::parse(&flag_without_slot).unwrap_err(),
            RegistryError::Invalid
        );
        let twice = REGISTRY.replace(
            "\"--job\", \"{job}\"]",
            "\"--job\", \"{job}\", \"--requester\", \"{requester}\"]",
        );
        assert_eq!(
            DeviceRegistry::parse(&twice).unwrap_err(),
            RegistryError::Invalid
        );
    }

    #[test]
    fn invalid_arguments_fail_before_any_execution() {
        let registry = registry();
        let render = registry
            .action_for_grant("device:rt-studio:render_submit")
            .unwrap();
        let status = registry
            .action_for_grant("device:rt-studio:render_status")
            .unwrap();
        let pause = registry
            .action_for_grant("device:adb-rail:phone_pause")
            .unwrap();
        let kill = registry
            .action_for_grant("device:adb-rail:kill_switch")
            .unwrap();
        // Missing a declared argument.
        assert_eq!(
            render.build_argv(&args(&[]), "rt-ops").unwrap_err(),
            ArgError::MissingArg
        );
        // An undeclared argument never rides along.
        assert_eq!(
            render
                .build_argv(&args(&[("prompt", "x"), ("force", "1")]), "rt-ops")
                .unwrap_err(),
            ArgError::UnknownArg
        );
        // Flag-shaped input is denied for every argument type, independently of
        // the registry's regex/enum contract; quoted SSH argv remains data, but
        // downstream gate parsers may still interpret a leading dash as an option.
        for (action, arg_name) in [(render, "prompt"), (status, "job")] {
            for value in ["--force", "-x"] {
                assert_eq!(
                    action
                        .build_argv(&args(&[(arg_name, value)]), "rt-ops")
                        .unwrap_err(),
                    ArgError::NotAllowed,
                    "{value}"
                );
            }
        }
        assert_eq!(
            kill.build_argv(&args(&[("state", "-x")]), "rt-ops")
                .unwrap_err(),
            ArgError::NotAllowed
        );
        // Normal text, enums and patterns still validate and construct argv.
        assert_eq!(
            render
                .build_argv(&args(&[("prompt", "normal text")]), "rt-ops")
                .unwrap()[5],
            "normal text"
        );
        assert_eq!(
            kill.build_argv(&args(&[("state", "on")]), "rt-ops")
                .unwrap()[5],
            "on"
        );
        assert_eq!(
            status
                .build_argv(&args(&[("job", "0f1e2d3c-4b5a")]), "rt-ops")
                .unwrap()[5],
            "0f1e2d3c-4b5a"
        );
        // Pattern is a whole match: a valid prefix with trailing junk fails.
        assert_eq!(
            status
                .build_argv(&args(&[("job", "0f1e2d3c-4b5a; rm -rf /")]), "rt-ops")
                .unwrap_err(),
            ArgError::NotAllowed
        );
        assert_eq!(
            status
                .build_argv(&args(&[("job", "Zf1e2d3c-4b5a")]), "rt-ops")
                .unwrap_err(),
            ArgError::NotAllowed
        );
        // Enum.
        assert_eq!(
            kill.build_argv(&args(&[("state", "snooze")]), "rt-ops")
                .unwrap_err(),
            ArgError::NotAllowed
        );
        // Integer range.
        assert_eq!(
            pause
                .build_argv(&args(&[("phone", "9")]), "rt-ops")
                .unwrap_err(),
            ArgError::NotAllowed
        );
        assert_eq!(
            pause
                .build_argv(&args(&[("phone", "two")]), "rt-ops")
                .unwrap_err(),
            ArgError::NotAllowed
        );
        assert_eq!(
            pause
                .build_argv(&args(&[("phone", "0")]), "rt-ops")
                .unwrap_err(),
            ArgError::NotAllowed
        );
        // Length limit, emptiness and control characters.
        let long = "x".repeat(2001);
        assert_eq!(
            render
                .build_argv(&args(&[("prompt", &long)]), "rt-ops")
                .unwrap_err(),
            ArgError::TooLong
        );
        assert_eq!(
            render
                .build_argv(&args(&[("prompt", "")]), "rt-ops")
                .unwrap_err(),
            ArgError::Empty
        );
        assert_eq!(
            render
                .build_argv(&args(&[("prompt", "line\nbreak")]), "rt-ops")
                .unwrap_err(),
            ArgError::Control
        );
    }

    #[test]
    fn reason_is_required_only_when_declared() {
        let registry = registry();
        let render = registry
            .action_for_grant("device:rt-studio:render_submit")
            .unwrap();
        let status = registry
            .action_for_grant("device:rt-studio:render_status")
            .unwrap();
        assert!(render.reason_required());
        assert!(render.writes());
        assert_eq!(
            render.validate_reason(None).unwrap_err(),
            ArgError::MissingArg
        );
        assert_eq!(
            render.validate_reason(Some("  ")).unwrap_err(),
            ArgError::Empty
        );
        assert_eq!(
            render
                .validate_reason(Some("quarterly render for Q4"))
                .unwrap(),
            ()
        );
        assert_eq!(
            render
                .validate_reason(Some(&"r".repeat(MAX_REASON_CHARS + 1)))
                .unwrap_err(),
            ArgError::TooLong
        );
        assert!(!status.reason_required());
        assert!(!status.writes());
        assert_eq!(status.validate_reason(None).unwrap(), ());
    }

    #[test]
    fn caps_and_cooldowns_are_validated_not_clamped() {
        let registry = registry();
        let render = registry
            .action_for_grant("device:rt-studio:render_submit")
            .unwrap();
        assert_eq!(render.daily_cap(), Some(20));
        assert_eq!(render.cooldown_minutes(), Some(5));
        let status = registry
            .action_for_grant("device:rt-studio:render_status")
            .unwrap();
        assert_eq!(status.daily_cap(), None);
        assert_eq!(status.cooldown_minutes(), None);
        for (field, bad) in [
            ("daily_cap = 20", "daily_cap = 0"),
            ("daily_cap = 20", "daily_cap = 10001"),
            ("cooldown_minutes = 5", "cooldown_minutes = 0"),
            ("cooldown_minutes = 5", "cooldown_minutes = 99999999"),
        ] {
            let invalid = REGISTRY.replace(field, bad);
            assert_ne!(invalid, REGISTRY, "fixture replacement {bad} did not apply");
            assert_eq!(
                DeviceRegistry::parse(&invalid).unwrap_err(),
                RegistryError::Invalid,
                "{bad}"
            );
        }
        // A write action without a cap or cooldown is refused: every writing
        // path is bounded by the registry, not by trust in the model.
        let uncapped = REGISTRY.replace("daily_cap = 20\n", "");
        assert_eq!(
            DeviceRegistry::parse(&uncapped).unwrap_err(),
            RegistryError::Invalid
        );
        let uncooled = REGISTRY.replace("cooldown_minutes = 5\n", "");
        assert_eq!(
            DeviceRegistry::parse(&uncooled).unwrap_err(),
            RegistryError::Invalid
        );
        // Read-only actions need neither.
        assert!(DeviceRegistry::parse(REGISTRY).is_ok());
    }

    #[test]
    fn invalid_registries_are_refused_whole() {
        for (name, raw) in [
            ("not toml", "devices = ["),
            ("unknown top-level key", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\nextra = 1\n"),
            ("unknown action key", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\"]\nextra = 1\n"),
            ("unknown arg key", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\nother = 1\n"),
            ("duplicate action", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\"]\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"d\", \"--requester\", \"{requester}\"]\n"),
            ("device id with colon", "[devices.\"a:b\"]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n"),
            ("device id with space", "[devices.\"a b\"]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n"),
            ("uppercase device id", "[devices.Studio]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n"),
            ("relative identity", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"keys/id\"\n"),
            ("tilde identity", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"~/keys/id\"\n"),
            ("traversing identity", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k/../etc/passwd\"\n"),
            ("empty identity", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"\"\n"),
            ("bad alias", "[devices.x]\nssh_alias = \"ssh host\"\nidentity_file = \"/k\"\n"),
            ("alias with option prefix", "[devices.x]\nssh_alias = \"-oProxyCommand=x\"\nidentity_file = \"/k\"\n"),
            ("empty alias", "[devices.x]\nssh_alias = \"\"\nidentity_file = \"/k\"\n"),
            ("missing alias", "[devices.x]\nidentity_file = \"/k\"\n"),
            ("no actions", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n"),
            ("empty argv", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = []\n"),
            ("no requester", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\"]\n"),
            ("unbraced fixed word", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{odd]\n"),
            ("brace fragment", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"a{b}c\"]\n"),
            ("undeclared slot", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{missing}\"]\n"),
            ("declared but unused arg", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\n"),
            ("slot used twice", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\n"),
            ("duplicate arg name", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\n[[devices.x.actions.arg]]\nname = \"q\"\n"),
            ("arg with two kinds", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\npattern = \"a\"\none_of = [\"a\"]\n"),
            ("arg with no kind", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\n"),
            ("int without max", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\nmin = 1\n"),
            ("inverted range", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\nmin = 5\nmax = 1\n"),
            ("empty enum", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\none_of = []\n"),
            ("duplicate enum value", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\none_of = [\"on\", \"on\"]\n"),
            ("enum value with space", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\none_of = [\"a b\"]\n"),
            ("hand-anchored pattern start", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\npattern = \"^a+\"\n"),
            ("hand-anchored pattern end", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\npattern = \"a+$\"\n"),
            ("invalid regex", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\npattern = \"(unclosed\"\n"),
            ("zero max_chars", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\nmax_chars = 0\n"),
            ("oversize max_chars", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\", \"--requester\", \"{requester}\", \"{q}\"]\n[[devices.x.actions.arg]]\nname = \"q\"\nmax_chars = 999999\n"),
            ("uppercase action", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"DoIt\"\nargv = [\"c\", \"--requester\", \"{requester}\"]\n"),
            ("action with colon", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a:b\"\nargv = [\"c\", \"--requester\", \"{requester}\"]\n"),
            ("fixed word with control character", "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [\"c\\n\", \"--requester\", \"{requester}\"]\n"),
            ("negative daily cap", REGISTRY.replace("daily_cap = 20", "daily_cap = -1").as_str()),
            ("fractional cooldown", REGISTRY.replace("cooldown_minutes = 5", "cooldown_minutes = 1.5").as_str()),
            ("array root", "[[devices]]\n"),
        ] {
            assert_eq!(DeviceRegistry::parse(raw).unwrap_err(), RegistryError::Invalid, "{name}");
        }
    }

    #[test]
    fn oversized_registries_are_refused() {
        let one = "[devices.d{N}]\nssh_alias = \"host{N}\"\nidentity_file = \"/keys/k{N}\"\n";
        let mut many = String::new();
        for n in 0..=MAX_DEVICES {
            many.push_str(&one.replace("{N}", &n.to_string()));
        }
        assert_eq!(
            DeviceRegistry::parse(&many).unwrap_err(),
            RegistryError::Invalid
        );
        let mut long = String::from("[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n");
        for n in 0..=MAX_ACTIONS_PER_DEVICE {
            long.push_str(&format!(
                "[[devices.x.actions]]\nname = \"a{n}\"\nargv = [\"c\", \"--requester\", \"{{requester}}\"]\n"
            ));
        }
        assert_eq!(
            DeviceRegistry::parse(&long).unwrap_err(),
            RegistryError::Invalid
        );
        let mut words = String::new();
        for n in 0..=MAX_ARGV_WORDS {
            words.push_str(&format!("\"w{n}\", "));
        }
        let many_words = format!(
            "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [{words}\"--requester\", \"{{requester}}\"]\n"
        );
        assert_eq!(
            DeviceRegistry::parse(&many_words).unwrap_err(),
            RegistryError::Invalid
        );
        let mut many_args = String::from(
            "[devices.x]\nssh_alias = \"x\"\nidentity_file = \"/k\"\n[[devices.x.actions]]\nname = \"a\"\nargv = [",
        );
        for n in 0..=MAX_ARGS_PER_ACTION {
            many_args.push_str(&format!("\"{{a{n}}}\", "));
        }
        many_args.push_str("\"--requester\", \"{requester}\"]\n");
        for n in 0..=MAX_ARGS_PER_ACTION {
            many_args.push_str(&format!("[[devices.x.actions.arg]]\nname = \"a{n}\"\n"));
        }
        assert_eq!(
            DeviceRegistry::parse(&many_args).unwrap_err(),
            RegistryError::Invalid
        );
        assert_eq!(
            DeviceRegistry::parse(&"x".repeat(MAX_FILE_BYTES as usize + 1)).unwrap_err(),
            RegistryError::Invalid
        );
    }

    #[test]
    fn grants_split_exactly_and_unknown_actions_stay_unknown() {
        let registry = registry();
        assert!(!registry.is_empty());
        assert_eq!(
            split_grant("device:adb-rail:kill_switch"),
            Some(("adb-rail", "kill_switch"))
        );
        for not_a_grant in [
            "",
            "device:",
            "device:a:",
            "device:a",
            "device::b",
            "device:a:b:c",
            "device:A:b",
            "device:a b:c",
            "devices:a:b",
            "subprocess:a",
            "device:rt-studio:missing",
            "device:no-such-device:kill_switch",
        ] {
            assert!(
                registry.action_for_grant(not_a_grant).is_none(),
                "{not_a_grant:?}"
            );
        }
        // The registry exposes no device or action an operator did not declare.
        assert!(registry.device("no-such-device").is_none());
        assert!(registry
            .device("rt-studio")
            .unwrap()
            .action("kill_switch")
            .is_none());
    }

    #[test]
    fn loading_a_missing_or_invalid_file_defaults_to_no_device_authority() {
        let tmp = tempfile::tempdir().unwrap();
        // No file at all.
        let missing = DeviceRegistry::load(tmp.path()).expect("absent file is an empty registry");
        assert!(missing.is_empty());
        assert!(missing.grant_ids().is_empty());
        assert!(missing
            .action_for_grant("device:rt-studio:render_submit")
            .is_none());
        // A directory where the file should be.
        std::fs::create_dir(tmp.path().join(DEVICES_FILE)).unwrap();
        assert_eq!(
            DeviceRegistry::load(tmp.path()).unwrap_err(),
            RegistryError::Invalid
        );
        std::fs::remove_dir(tmp.path().join(DEVICES_FILE)).unwrap();
        // Invalid content.
        std::fs::write(
            tmp.path().join(DEVICES_FILE),
            "[devices.x]\nssh_alias = \"x\"\n",
        )
        .unwrap();
        assert_eq!(
            DeviceRegistry::load(tmp.path()).unwrap_err(),
            RegistryError::Invalid
        );
        // Valid content loads exactly what the file says.
        std::fs::write(tmp.path().join(DEVICES_FILE), REGISTRY).unwrap();
        let loaded = DeviceRegistry::load(tmp.path()).unwrap();
        assert_eq!(loaded, registry());
        // An oversize file is refused without being parsed.
        let big = format!("{}\n#", REGISTRY,);
        std::fs::write(tmp.path().join(DEVICES_FILE), big).unwrap();
        let file = tmp.path().join(DEVICES_FILE);
        let sized = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
        sized.set_len(MAX_FILE_BYTES + 1).unwrap();
        drop(sized);
        assert_eq!(
            DeviceRegistry::load(tmp.path()).unwrap_err(),
            RegistryError::Invalid
        );
    }
}
