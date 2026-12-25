//! The owner's connected devices: a saved list, the one way onto it, and the
//! door they come through.
//!
//! The owner makes a one-time code. The device that sends it in gets a number
//! to show, and the owner types that number on the computer with a yes. From
//! then on the device's own secret lets it in, until it ends or is removed.
//!
//! A machine that Ocean may ask for something joins the same way (`machine.rs`).

mod alerts;
mod door;
mod joining;
mod list;
mod machine;
pub(crate) mod routes;
mod tailnet;
#[cfg(test)]
mod tests;
mod web;

use std::{
    collections::HashMap,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use ocean_core::{bounded_prose, DeviceChangeKind, EventEnvelope, OceanEvent};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use self::{
    alerts::{Internet, Push},
    joining::{Answer, Joining, Knock, Request},
    list::{Device, List, Machine, MAX_NAME_CHARS},
    machine::Pending,
};
pub(crate) use self::{door::Door, tailnet::Tailscale};
use crate::{bus::EventBus, room_agent_authority::ApiError};

/// The `client_type` of all that a device sends, whatever it says itself. So none
/// can pass as the terminal or as one of Ocean's own programs.
pub(crate) const DEVICE_CLIENT: &str = "surface-web";

/// How often a device with something open is looked up in the list again.
const LOOK_AGAIN: Duration = Duration::from_secs(10);

pub(crate) struct Devices {
    list: List,
    live: Mutex<Live>,
    events: EventBus,
    push: Box<dyn Push>,
    /// The program that reaches a machine.
    ssh: PathBuf,
    /// Wakes [`Self::removed_or_later`].
    removed: Notify,
}

/// What a restart forgets.
#[derive(Default)]
struct Live {
    joining: Joining,
    /// The machine that the owner has said yes to last.
    machine: Option<Pending>,
    /// One for each device that was here since the start.
    connections: HashMap<String, CancellationToken>,
    /// When a device last asked for a test alert.
    tests: HashMap<String, tokio::time::Instant>,
}

/// A connected device that makes a request.
#[derive(Clone, Debug)]
pub(crate) struct DeviceCaller {
    pub(crate) id: String,
    pub(crate) name: String,
    /// Without it the device may only read and answer.
    pub(crate) send: bool,
    /// Cancelled when the device is removed, to end what it still has open.
    pub(crate) connection: CancellationToken,
}

impl DeviceCaller {
    fn new(device: Device, connections: &mut HashMap<String, CancellationToken>) -> Self {
        let connection = connections.entry(device.id.clone()).or_default();
        Self {
            id: device.id,
            name: device.name,
            send: device.send,
            connection: connection.clone(),
        }
    }
}

/// What the owner sees.
struct Overview {
    devices: Vec<Device>,
    machines: Vec<Machine>,
    /// How far the machine is that the owner has said yes to.
    joining: Option<Value>,
    /// The device that waits for an answer.
    waiting: Option<Request>,
    /// Of the code that is open, with or without a device waiting.
    code_ends_at: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub(crate) struct NotConnected;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    Waiting,
    Connected {
        name: String,
        send: bool,
        /// The chat its code opens.
        open: Option<Uuid>,
    },
    Refused,
    /// The request ended, or Ocean restarted: a new code is needed.
    Unknown,
}

impl Devices {
    pub(crate) fn new(state_dir: &Path, events: EventBus) -> Self {
        Self {
            list: List::new(state_dir),
            live: Mutex::default(),
            events,
            push: Box::new(Internet),
            ssh: crate::device_actions::SSH.into(),
            removed: Notify::new(),
        }
    }

    /// Use the code up for the device that sent it, which then waits for the
    /// owner's yes. Its secret is good for nothing but [`Self::standing`] until
    /// then.
    pub(crate) fn knock(
        &self,
        code: &str,
        sign_in: &str,
        address: IpAddr,
        label: &str,
    ) -> Result<Knock, ApiError> {
        let label = bounded_prose(label, MAX_NAME_CHARS);
        let label = match label.trim() {
            "" => "Phone",
            label => label,
        };
        let mut live = self.live();
        let knock = live
            .joining
            .knock(code, sign_in, address, label, Instant::now())?;
        self.announce(DeviceChangeKind::Waiting, label, sign_in);
        Ok(knock)
    }

    /// The answer to a device that asks whether it is in yet.
    pub(crate) fn standing(&self, secret: &str, sign_in: &str) -> Standing {
        let live = &mut *self.live();
        let asked = live.joining.request_of(secret, Instant::now());
        let asked =
            asked.filter(|(request, _)| request.sign_in == sign_in && request.machine.is_none());
        if let Ok(caller) = self.caller(&mut live.connections, secret, sign_in) {
            return Standing::Connected {
                name: caller.name,
                send: caller.send,
                open: asked.and_then(|(_, open)| open),
            };
        }
        match asked.map(|(request, _)| request.answer) {
            Some(None) => Standing::Waiting,
            Some(Some(Answer::Refused)) => Standing::Refused,
            Some(Some(Answer::Connected)) | None => Standing::Unknown,
        }
    }

    /// The connected device that has this secret and uses this sign-in.
    pub(crate) fn check(&self, secret: &str, sign_in: &str) -> Result<DeviceCaller, NotConnected> {
        self.caller(&mut self.live().connections, secret, sign_in)
    }

    fn caller(
        &self,
        connections: &mut HashMap<String, CancellationToken>,
        secret: &str,
        sign_in: &str,
    ) -> Result<DeviceCaller, NotConnected> {
        let device = self.list.check(secret, sign_in, Utc::now());
        Ok(DeviceCaller::new(device.ok_or(NotConnected)?, connections))
    }

    /// The device with this id, for work of its own that goes on by itself.
    pub(crate) fn connected(&self, id: &str) -> Option<DeviceCaller> {
        let mut live = self.live();
        let device = self.listed(id)?;
        Some(DeviceCaller::new(device, &mut live.connections))
    }

    pub(crate) fn is_connected(&self, id: &str) -> bool {
        self.listed(id).is_some()
    }

    fn listed(&self, id: &str) -> Option<Device> {
        let devices = self.list.connected(Utc::now()).ok()?;
        devices.into_iter().find(|device| device.id == id)
    }

    /// Waits until the device is removed or its time is over. The token tells at
    /// once what happens here; the list also tells what another Ocean did.
    pub(crate) async fn gone(&self, caller: &DeviceCaller) {
        loop {
            tokio::select! {
                () = caller.connection.cancelled() => return,
                () = tokio::time::sleep(LOOK_AGAIN) => {
                    if !self.is_connected(&caller.id) {
                        return;
                    }
                }
            }
        }
    }

    /// Returns when a device was removed here, and otherwise when it is time to look in
    /// the list again. For one caller.
    pub(crate) async fn removed_or_later(&self) {
        tokio::select! {
            () = self.removed.notified() => {}
            () = tokio::time::sleep(LOOK_AGAIN) => {}
        }
    }

    /// The chat that a code opens, for a device that is connected already.
    fn opens(&self, code: &str) -> Option<Uuid> {
        self.live().joining.opens(code, Instant::now())
    }

    fn make_code(&self, open: Option<Uuid>) -> Result<(String, DateTime<Utc>), ApiError> {
        self.new_code(|joining, now| joining.start(open, now))
    }

    fn make_machine_code(&self) -> Result<(String, DateTime<Utc>), ApiError> {
        self.new_code(Joining::start_machine)
    }

    fn new_code(
        &self,
        start: impl FnOnce(&mut Joining, Instant) -> String,
    ) -> Result<(String, DateTime<Utc>), ApiError> {
        let mut live = self.live();
        // A yes could not be saved in a list that cannot be read.
        self.list.connected(Utc::now())?;
        let now = Instant::now();
        let code = start(&mut live.joining, now);
        live.machine = None;
        let ends_at = live.joining.ends_at(now).expect("a new code is open");
        Ok((code, ends_at))
    }

    fn cancel_code(&self, ends_at: DateTime<Utc>) {
        let mut live = self.live();
        live.joining.cancel(ends_at, Instant::now());
        live.machine
            .take_if(|machine| machine.open_code() == Some(ends_at));
    }

    fn overview(&self) -> Result<Overview, ApiError> {
        let (mut live, now) = (self.live(), Instant::now());
        Ok(Overview {
            devices: self.list.connected(Utc::now())?,
            machines: self.list.machines()?,
            waiting: live.joining.waiting(now).cloned(),
            code_ends_at: live
                .joining
                .ends_at(now)
                .or_else(|| live.pending(now)?.open_code()),
            joining: live.pending(now).map(|machine| machine.shown()),
        })
    }

    fn connect(&self, id: &str, number: u8, name: &str, send: bool) -> Result<Device, ApiError> {
        let name = owner_name(name)?;
        let mut live = self.live();
        let request = live.joining.unanswered(id, Instant::now())?;
        if request.machine.is_some() {
            return Err(ApiError::bad_request("invalid_request"));
        }
        let device = live.joining.accept(id, number, Instant::now(), |request| {
            self.list.add(request, name, send, Utc::now())
        })?;
        self.announce(DeviceChangeKind::Connected, &device.name, &device.sign_in);
        Ok(device)
    }

    fn refuse(&self, id: &str) -> Result<(), ApiError> {
        self.live().joining.refuse(id, Instant::now())
    }

    fn update(&self, id: &str, name: Option<&str>, send: Option<bool>) -> Result<Device, ApiError> {
        let name = name.map(owner_name).transpose()?;
        self.list.update(id, name, send, Utc::now())
    }

    fn remove(&self, id: &str) -> Result<(), ApiError> {
        let mut live = self.live();
        let removed = self.list.remove(id, Utc::now());
        if let Some(connection) = live.connections.remove(id) {
            connection.cancel();
        }
        self.removed.notify_one();
        let device = removed?;
        self.announce(DeviceChangeKind::Removed, &device.name, &device.sign_in);
        Ok(())
    }

    /// Tell every open terminal and web page. Nothing writes this to a file.
    fn announce(&self, what: DeviceChangeKind, name: &str, sign_in: &str) {
        self.events
            .emit(EventEnvelope::new(OceanEvent::DeviceChange {
                what,
                name: name.to_string(),
                sign_in: sign_in.to_string(),
            }));
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

fn owner_name(name: &str) -> Result<&str, ApiError> {
    let name = name.trim();
    let length = name.chars().count();
    if length == 0 || length > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(ApiError::bad_request("invalid_name")
            .saying("Give the device a name of 1 to 40 characters."));
    }
    Ok(name)
}

fn sha256(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret))
}
