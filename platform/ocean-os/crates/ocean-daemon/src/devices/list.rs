//! The saved list: `devices/devices.json` in Ocean's state folder.
//!
//! The file is read for every question and never kept in memory. So a change
//! counts at once, also one made by another Ocean that this user runs.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::{
    alerts::Key,
    joining::{Asking, Request},
    sha256,
};
use crate::{room_agent_authority::ApiError, room_operator::constant_time_eq};

/// The layout of the file. One with a higher number is left alone.
const VERSION: u64 = 1;
const PHONE: &str = "phone";
const MACHINE: &str = "machine";
const MAX_DEVICES: usize = 32;
pub(super) const MAX_NAME_CHARS: usize = 40;

/// A device ends this long after it joined, or after `IDLE` without use.
pub(super) const LIFE: TimeDelta = TimeDelta::days(90);
const IDLE: TimeDelta = TimeDelta::days(30);
/// `last_seen_at` may be this old, so that not every request writes the file.
const SEEN_STEP: TimeDelta = TimeDelta::hours(1);

pub(super) struct List {
    folder: PathBuf,
}

/// What the file says. Whatever this Ocean does not know is saved again as it
/// was: devices of another kind and other fields.
struct Saved {
    phones: Vec<Device>,
    machines: Vec<Machine>,
    others: Vec<Value>,
    rest: Map<String, Value>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Device {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) kind: String,
    /// May send messages and start work, beyond reading and answering.
    pub(super) send: bool,
    secret_sha256: String,
    pub(super) sign_in: String,
    pub(super) created_at: DateTime<Utc>,
    pub(super) last_seen_at: DateTime<Utc>,
    pub(super) ends_at: DateTime<Utc>,
    /// Where the browser takes alerts, if they are on. It is as good as a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) alerts: Option<String>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// A machine that Ocean may ask for agreed actions. It has no end of its own.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Machine {
    pub(super) id: String,
    /// Its name in grants and in `devices.toml` too.
    pub(super) name: String,
    kind: String,
    pub(super) host: String,
    pub(super) user: String,
    pub(super) port: u16,
    pub(super) host_key: String,
    /// Whether the key starts a program that is not Ocean's gate.
    #[serde(default)]
    pub(super) own_gate: bool,
    /// Of the secret it joined with, by which it can still ask how that ended.
    pub(super) secret_sha256: String,
    /// The person or the tags it was signed in as.
    pub(super) sign_in: String,
    pub(super) created_at: DateTime<Utc>,
    /// The last time it ran an action, as exact as [`Device::last_seen_at`].
    pub(super) last_seen_at: DateTime<Utc>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl Machine {
    /// The machine that `request` asks for, under the name that the owner gave it.
    pub(super) fn new(request: &Request, asking: &Asking, name: &str, now: DateTime<Utc>) -> Self {
        Self {
            id: request.id.clone(),
            name: name.to_string(),
            kind: MACHINE.to_string(),
            host: asking.address.to_string(),
            user: asking.user.clone(),
            port: asking.port,
            host_key: asking.host_key.clone(),
            own_gate: asking.own_gate,
            secret_sha256: request.secret_sha256.clone(),
            sign_in: request.sign_in.clone(),
            created_at: now,
            last_seen_at: now,
            rest: Map::new(),
        }
    }

    /// One account has one key, so joining again replaces the entry.
    pub(super) fn same_account(&self, other: &Self) -> bool {
        self.host == other.host && self.user == other.user
    }
}

impl Device {
    fn ended(&self, now: DateTime<Utc>) -> bool {
        now >= self.ends_at || now - self.last_seen_at >= IDLE
    }
}

impl Saved {
    fn from_file(file: Value) -> serde_json::Result<Self> {
        let mut rest: Map<String, Value> = serde_json::from_value(file)?;
        let devices = rest.remove("devices").unwrap_or_default();
        let devices: Vec<Value> = serde_json::from_value(devices)?;
        let of = |kind: &'static str| move |device: &Value| device["kind"] == kind;
        let (phones, others) = devices.into_iter().partition(of(PHONE));
        let (machines, others) = Vec::into_iter(others).partition(of(MACHINE));
        Ok(Self {
            phones: serde_json::from_value(Value::Array(phones))?,
            machines: serde_json::from_value(Value::Array(machines))?,
            others,
            rest,
        })
    }

    fn into_file(self) -> serde_json::Result<Value> {
        let phones = self.phones.iter().map(serde_json::to_value);
        let machines = self.machines.iter().map(serde_json::to_value);
        let devices = phones.chain(machines);
        let devices = devices.chain(self.others.into_iter().map(Ok));
        let devices: Vec<Value> = devices.collect::<Result<_, _>>()?;
        let mut file = self.rest;
        file.insert("devices".to_string(), devices.into());
        Ok(file.into())
    }

    fn phone(&mut self, id: &str) -> Result<&mut Device, ApiError> {
        self.phones
            .iter_mut()
            .find(|device| device.id == id)
            .ok_or_else(unknown)
    }

    fn check_room(&self) -> Result<(), ApiError> {
        if self.phones.len() + self.machines.len() + self.others.len() < MAX_DEVICES {
            return Ok(());
        }
        Err(ApiError::conflict("too_many_devices")
            .saying("Ocean connects at most 32 devices. Remove one first."))
    }

    fn forget_alerts(&mut self, endpoint: &str) {
        for device in &mut self.phones {
            if device.alerts.as_deref() == Some(endpoint) {
                device.alerts = None;
            }
        }
    }

    /// `name` for the device `id`; if another device has it, `name 2` and so on.
    fn free_name(&self, name: &str, id: &str) -> String {
        let mut free = name.to_string();
        let mut number = 2;
        while self
            .phones
            .iter()
            .any(|device| device.id != id && device.name == free)
        {
            let end = format!(" {number}");
            let start = name.chars().take(MAX_NAME_CHARS - end.len());
            free = start.chain(end.chars()).collect();
            number += 1;
        }
        free
    }
}

impl List {
    pub(super) fn new(state_dir: &Path) -> Self {
        Self {
            folder: state_dir.join("devices"),
        }
    }

    pub(super) fn connected(&self, now: DateTime<Utc>) -> Result<Vec<Device>, ApiError> {
        let mut phones = self.read()?.phones;
        phones.retain(|device| !device.ended(now));
        Ok(phones)
    }

    /// The connected device that has this secret and uses this sign-in.
    pub(super) fn check(&self, secret: &str, sign_in: &str, now: DateTime<Utc>) -> Option<Device> {
        let hash = sha256(secret);
        let mut device = self.connected(now).ok()?.into_iter().find(|device| {
            constant_time_eq(device.secret_sha256.as_bytes(), hash.as_bytes())
                && device.sign_in == sign_in
        })?;
        if now - device.last_seen_at >= SEEN_STEP {
            device.last_seen_at = now;
            // Only this date is lost if it cannot be saved.
            let _ = self.change(now, |saved| {
                saved.phone(&device.id)?.last_seen_at = now;
                Ok(())
            });
        }
        Some(device)
    }

    pub(super) fn add(
        &self,
        request: &Request,
        name: &str,
        send: bool,
        now: DateTime<Utc>,
    ) -> Result<Device, ApiError> {
        self.change(now, |saved| {
            // The same yes can come again after a save that failed at its end.
            saved.phones.retain(|device| device.id != request.id);
            saved.check_room()?;
            let device = Device {
                id: request.id.clone(),
                name: saved.free_name(name, &request.id),
                kind: PHONE.to_string(),
                send,
                secret_sha256: request.secret_sha256.clone(),
                sign_in: request.sign_in.clone(),
                created_at: now,
                last_seen_at: now,
                ends_at: now + LIFE,
                alerts: None,
                rest: Map::new(),
            };
            saved.phones.push(device.clone());
            Ok(device)
        })
    }

    pub(super) fn update(
        &self,
        id: &str,
        name: Option<&str>,
        send: Option<bool>,
        now: DateTime<Utc>,
    ) -> Result<Device, ApiError> {
        self.change(now, |saved| {
            let name = name.map(|name| saved.free_name(name, id));
            let device = saved.phone(id)?;
            if let Some(name) = name {
                device.name = name;
            }
            if let Some(send) = send {
                device.send = send;
            }
            Ok(device.clone())
        })
    }

    pub(super) fn remove(&self, id: &str, now: DateTime<Utc>) -> Result<Device, ApiError> {
        self.change(now, |saved| {
            let device = saved.phone(id)?.clone();
            saved.phones.retain(|kept| kept.id != id);
            Ok(device)
        })
    }

    pub(super) fn machines(&self) -> Result<Vec<Machine>, ApiError> {
        Ok(self.read()?.machines)
    }

    /// Of everything but the phones, also of a kind that this Ocean does not know.
    pub(super) fn ids(&self) -> Result<Vec<String>, ApiError> {
        let saved = self.read()?;
        let others = saved.others.iter().filter_map(|other| other["id"].as_str());
        let others = others.map(String::from);
        let machines = saved.machines.into_iter().map(|machine| machine.id);
        Ok(machines.chain(others).collect())
    }

    /// Returns the entries that this one replaces.
    pub(super) fn add_machine(
        &self,
        machine: &Machine,
        now: DateTime<Utc>,
    ) -> Result<Vec<Machine>, ApiError> {
        self.change(now, |saved| {
            let machines = std::mem::take(&mut saved.machines);
            let (replaced, kept) = machines
                .into_iter()
                .partition(|other| machine.same_account(other));
            saved.machines = kept;
            saved.check_room()?;
            saved.machines.push(machine.clone());
            Ok(replaced)
        })
    }

    pub(super) fn remove_machine(&self, id: &str, now: DateTime<Utc>) -> Result<(), ApiError> {
        self.change(now, |saved| {
            let before = saved.machines.len();
            saved.machines.retain(|machine| machine.id != id);
            if saved.machines.len() == before {
                return Err(unknown());
            }
            Ok(())
        })
    }

    /// The machine with this id has just run an action.
    pub(super) fn machine_used(&self, id: &str, now: DateTime<Utc>) {
        let stale = |machine: &Machine| machine.id == id && now - machine.last_seen_at >= SEEN_STEP;
        if self.machines().is_ok_and(|all| all.iter().any(stale)) {
            // Only this date is lost if it cannot be saved.
            let _ = self.change(now, |saved| {
                for machine in saved.machines.iter_mut().filter(|machine| stale(machine)) {
                    machine.last_seen_at = now;
                }
                Ok(())
            });
        }
    }

    /// A device that joined twice has two entries and one browser, which must not
    /// get every alert twice.
    pub(super) fn set_alerts(
        &self,
        id: &str,
        endpoint: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<(), ApiError> {
        self.change(now, |saved| {
            if let Some(endpoint) = &endpoint {
                saved.forget_alerts(endpoint);
            }
            saved.phone(id)?.alerts = endpoint;
            Ok(())
        })
    }

    pub(super) fn forget_alerts(&self, endpoint: &str, now: DateTime<Utc>) -> Result<(), ApiError> {
        self.change(now, |saved| {
            saved.forget_alerts(endpoint);
            Ok(())
        })
    }

    /// The key for alerts, made on first use. One that cannot be read stays: a new
    /// key would end the alerts of every device without a word.
    pub(super) fn alert_key(&self) -> Option<Key> {
        let path = self.folder.join("alert-key.pk8");
        let read = || {
            let _lock = self.lock()?;
            match std::fs::read(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let key = Key::make();
                    write_private(&path, &key)?;
                    Ok(key)
                }
                read => read,
            }
        };
        let key = read().ok().and_then(|saved| Key::read(&saved));
        if key.is_none() {
            tracing::warn!(path = %path.display(), "the key for alerts cannot be read");
        }
        key
    }

    /// Read, change and save as one step, without the devices that have ended.
    /// The lock keeps another Ocean from saving in between: that could bring a
    /// removed device back.
    fn change<T>(
        &self,
        now: DateTime<Utc>,
        change: impl FnOnce(&mut Saved) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let not_saved = |error: io::Error| {
            tracing::warn!(path = %self.path().display(), %error, "the device list was not saved");
            ApiError::internal("device_list_not_saved")
                .saying("Ocean could not save this. Look at Ocean's log, then try again.")
        };
        let _lock = self.lock().map_err(not_saved)?;
        let mut saved = self.read()?;
        saved.phones.retain(|device| !device.ended(now));
        let changed = change(&mut saved)?;
        self.save(saved).map_err(not_saved)?;
        Ok(changed)
    }

    /// No file is an empty list. A file that this Ocean cannot read whole is
    /// refused: then nobody is connected, and nothing is written over it.
    fn read(&self) -> Result<Saved, ApiError> {
        let file = match std::fs::read(self.path()) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                json!({ "version": VERSION, "devices": [] })
            }
            Err(_) => Value::Null,
        };
        let version = file["version"].as_u64();
        let (code, message) = if version > Some(VERSION) {
            (
                "device_list_from_newer_ocean",
                "A newer Ocean wrote the list of devices, so this one connects none. Update \
                 Ocean.",
            )
        } else {
            match Saved::from_file(file) {
                Ok(saved) if version == Some(VERSION) => return Ok(saved),
                _ => (
                    "device_list_unreadable",
                    "Ocean cannot read its list of devices, so none is connected. Its log names \
                     the file.",
                ),
            }
        };
        tracing::warn!(path = %self.path().display(), code, "no device is connected");
        Err(ApiError::service_unavailable(code).saying(message))
    }

    fn save(&self, saved: Saved) -> io::Result<()> {
        write_private(
            &self.path(),
            &serde_json::to_vec_pretty(&saved.into_file()?)?,
        )
    }

    /// Held until the returned file is dropped.
    fn lock(&self) -> io::Result<File> {
        std::fs::create_dir_all(&self.folder)?;
        #[cfg(unix)]
        std::fs::set_permissions(
            &self.folder,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        let lock = private_file().open(self.folder.join("devices.lock"))?;
        fs2::FileExt::lock_exclusive(&lock)?;
        Ok(lock)
    }

    /// `devices` in the state folder. The keys of the machines are there too.
    pub(super) fn folder(&self) -> &Path {
        &self.folder
    }

    fn path(&self) -> PathBuf {
        self.folder.join("devices.json")
    }
}

fn unknown() -> ApiError {
    ApiError::not_found("unknown_device").saying("This device is no longer in the list.")
}

/// Replace the file at `path` as one step, readable by its owner only.
pub(super) fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = private_file().truncate(true).open(&temporary)?;
    file.write_all(contents)?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)?;
    // Without this a power cut could bring the old file back.
    #[cfg(unix)]
    if let Some(folder) = path.parent() {
        File::open(folder)?.sync_all()?;
    }
    Ok(())
}

/// A file that only its owner can read.
fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.create(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}
