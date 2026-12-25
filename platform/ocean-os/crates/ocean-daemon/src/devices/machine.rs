//! A machine that Ocean may ask for agreed actions: how it joins and how it goes.
//!
//! It sends in a code of its own kind and shows a number, as a phone does. After
//! the owner's yes Ocean makes a key for it. The script on the machine
//! (`machine/join.sh`) asks there, adds one line to `authorized_keys`, and says so.
//! Ocean then tries the key, and only a machine that shows its limits gets into the
//! list. In every other case the key is deleted, here as well as there.

pub(super) mod routes;
#[cfg(all(test, unix))]
mod tests;

use std::{
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use ocean_core::{bounded_prose, DeviceChangeKind};
use ocean_spawn::{command, Group, Purpose};
use serde_json::{json, Value};

use super::{
    joining::{Answer, Asking, Knock, Request, LIFETIME},
    list::{Machine, MAX_NAME_CHARS},
    sha256,
    tailnet::Peer,
    Devices, Live,
};
use crate::{
    device_actions::{valid_name, DeviceRegistry, Joined},
    room_agent_authority::ApiError,
    room_operator::constant_time_eq,
};

/// Not looked up by name, so nothing else can take its place.
const KEYGEN: &str = "/usr/bin/ssh-keygen";

/// Another Ocean of this user may still connect the machine of a key that is younger:
/// the y may take one lifetime of a code, and the test another.
const LONGEST_JOINING: Duration = LIFETIME.saturating_mul(3);

/// The machine that the owner said yes to, until the next code is made.
pub(super) struct Pending {
    machine: Machine,
    step: Step,
    ends: Instant,
    /// Tells the code it joined with from any other.
    code_ends_at: DateTime<Utc>,
}

enum Step {
    /// The person there reads what will be added.
    Adding {
        key: Key,
        from: Vec<IpAddr>,
        /// The id of the line that this one replaces.
        replaces: Option<String>,
    },
    /// The line is in place, and Ocean tries it.
    Checking(Key),
    Connected,
    Failed(ApiError),
}

impl Pending {
    fn is_of(&self, secret: &str, address: IpAddr) -> bool {
        is_of(&self.machine, secret, address)
    }

    /// The end of its code, for as long as the owner can still stop this.
    pub(super) fn open_code(&self) -> Option<DateTime<Utc>> {
        let open = matches!(self.step, Step::Adding { .. } | Step::Checking(_));
        open.then_some(self.code_ends_at)
    }

    /// What the owner sees of it.
    pub(super) fn shown(&self) -> Value {
        let (state, message) = match &self.step {
            Step::Adding { .. } => ("adding", None),
            Step::Checking(_) => ("checking", None),
            Step::Connected => ("connected", None),
            Step::Failed(error) => ("failed", Some(sentence(error))),
        };
        json!({
            "id": self.machine.id,
            "name": self.machine.name,
            "state": state,
            "message": message,
        })
    }
}

impl Live {
    pub(super) fn pending(&mut self, now: Instant) -> Option<&mut Pending> {
        self.machine.take_if(|machine| machine.ends <= now);
        self.machine.as_mut()
    }

    /// The machine with this secret that has used the code up.
    fn asking(&mut self, secret: &str, address: IpAddr) -> Option<&Request> {
        let (request, _) = self.joining.request_of(secret, Instant::now())?;
        let machine = request.machine.as_ref()?;
        (machine.address == address).then_some(request)
    }

    fn pending_of(&mut self, secret: &str, address: IpAddr) -> Option<&mut Pending> {
        let pending = self.pending(Instant::now());
        pending.filter(|pending| pending.is_of(secret, address))
    }
}

impl Devices {
    /// Whether there is a code that this address may try.
    pub(super) fn may_knock(&self, address: IpAddr) -> Result<(), ApiError> {
        let now = Instant::now();
        let open = self.live().joining.open_to(address, now).map(drop);
        open.map_err(routes::told)
    }

    /// Somebody who may not connect a machine at all has tried.
    pub(super) fn count_wrong(&self, address: IpAddr) {
        self.live().joining.count_wrong(address);
    }

    /// Use a machine's code up. [`Devices::knock`] is the same for a phone.
    fn knock_machine(&self, code: &str, peer: &Peer, asking: Asking) -> Result<Knock, ApiError> {
        if asking.user == "root" {
            return Err(ApiError::bad_request("no_root")
                .saying("Ocean does not use root. Run this as another account."));
        }
        let place = candidate(&asking, self.keys().join("key"));
        if !place.is_usable() {
            return Err(ApiError::bad_request("invalid_request"));
        }
        let sign_in = match &peer.person {
            Some(person) => person.clone(),
            None => peer.tags.join(", "),
        };
        let address = asking.address;
        let label = bounded_prose(&peer.name, 253);
        let mut live = self.live();
        let knock = live.joining.knock_as(
            code,
            &sign_in,
            address,
            &label,
            Some(asking),
            Instant::now(),
        )?;
        self.announce(DeviceChangeKind::Waiting, &label, &sign_in);
        Ok(knock)
    }

    /// The name the owner is offered: the one it has, or what the network calls it.
    pub(super) fn name_for(&self, asking: &Asking, label: &str) -> String {
        let known = self.list.machines().unwrap_or_default();
        let known = known.into_iter().find(|machine| {
            machine.host == asking.address.to_string() && machine.user == asking.user
        });
        known.map_or_else(|| plain_name(label), |machine| machine.name)
    }

    /// Take the owner's yes and make the key. `config_dir` has the `devices.toml`
    /// that the name has to fit to, and `from` is where Ocean calls from.
    pub(super) async fn accept_machine(
        &self,
        id: &str,
        number: u8,
        name: &str,
        from: Vec<IpAddr>,
        config_dir: &Path,
    ) -> Result<(), ApiError> {
        let asks = |live: &mut Live| {
            let request = live.joining.unanswered(id, Instant::now())?;
            let asking = request.machine.clone();
            asking.ok_or(ApiError::bad_request("invalid_request"))
        };
        let name = name.trim();
        if valid_name(name).is_none() || name.len() > MAX_NAME_CHARS {
            return Err(ApiError::bad_request("invalid_name").saying(
                "Give the machine a name of 1 to 40 lowercase letters, digits, `-` or `_`.",
            ));
        }
        asks(&mut self.live())?;
        let key = Key::make(&self.keys(), id).await.map_err(|error| {
            tracing::warn!(%error, "ssh-keygen made no key for a machine");
            ApiError::internal("no_key")
                .saying("Ocean could not make a key for this machine. Its log says why.")
        })?;
        let live = &mut *self.live();
        let asking = asks(live)?;
        let now = Instant::now();
        let code_ends_at = live.joining.ends_at(now).expect("a machine waits");
        let pending = live.joining.accept(id, number, now, |request| {
            let machine = Machine::new(request, &asking, name, Utc::now());
            let mut machines = self.list.machines()?;
            let old = machines.iter().position(|old| old.same_account(&machine));
            let replaces = old.map(|old| machines.swap_remove(old).id);
            machines.push(machine.clone());
            let joined: Vec<_> = machines.iter().map(|machine| self.place(machine)).collect();
            let registry = DeviceRegistry::load(config_dir, Some(&joined));
            let fits = registry.and_then(|registry| registry.has_joined(&self.place(&machine)));
            fits.map_err(|error| {
                tracing::warn!(%error, "a machine cannot have this name");
                ApiError::conflict("name_not_usable").saying(
                    "Ocean cannot use this name: another machine has it, or devices.toml has a \
                     mistake, which Ocean's log names. Try another name.",
                )
            })?;
            Ok(Pending {
                machine,
                step: Step::Adding {
                    key,
                    from,
                    replaces,
                },
                ends: now + LIFETIME,
                code_ends_at,
            })
        })?;
        live.machine = Some(pending);
        Ok(())
    }

    /// How far a machine is, for its script: words and values, one to a line.
    fn machine_standing(&self, secret: &str, address: IpAddr) -> Result<String, ApiError> {
        let live = &mut *self.live();
        if let Some(pending) = live.pending_of(secret, address) {
            return match &pending.step {
                Step::Adding {
                    key,
                    from,
                    replaces,
                } => {
                    let from: Vec<_> = from.iter().map(IpAddr::to_string).collect();
                    let replaces = replaces.as_ref().map(|old| format!("replaces {old}\n"));
                    Ok(format!(
                        "state add\nid {}\nfrom {}\nkey {}\n{}",
                        pending.machine.id,
                        from.join(","),
                        key.public,
                        replaces.unwrap_or_default(),
                    ))
                }
                Step::Checking(_) => Ok("state checking\n".into()),
                Step::Connected => Ok("state connected\n".into()),
                Step::Failed(error) => Err(error.clone()),
            };
        }
        let asked = live.asking(secret, address);
        match asked.map(|request| request.answer) {
            Some(None) => return Ok("state waiting\n".into()),
            Some(Some(Answer::Refused)) => {
                return Err(ApiError::forbidden("refused")
                    .saying("The computer that Ocean runs on did not let this machine in."));
            }
            Some(Some(Answer::Connected)) | None => {}
        }
        // The owner has made the next code meanwhile, or Ocean was restarted.
        self.known(secret, address)
            .map(|_| "state connected\n".into())
            .ok_or(
                ApiError::not_found("code_ended")
                    .saying("This code has ended. Make a new one with /connect."),
            )
    }

    /// The line is in place, so try it. The script asks how that ends.
    fn line_added(self: &Arc<Self>, secret: &str, address: IpAddr) {
        let mut live = self.live();
        let Some(pending) = live.pending_of(secret, address) else {
            return;
        };
        let key = match std::mem::replace(&mut pending.step, Step::Connected) {
            Step::Adding { key, .. } => key,
            step => return pending.step = step,
        };
        pending.step = Step::Checking(key);
        pending.ends = Instant::now() + LIFETIME;
        let (devices, machine) = (self.clone(), pending.machine.clone());
        tokio::spawn(async move {
            let place = devices.place(&machine);
            let checked = place.check(devices.state_dir(), &devices.ssh).await;
            devices.checked(&machine, checked);
        });
    }

    /// Keep the machine, unless it failed or somebody has stopped it meanwhile.
    fn checked(&self, machine: &Machine, checked: Result<(), ApiError>) {
        let live = &mut *self.live();
        let pending = live.pending(Instant::now());
        let Some(pending) = pending.filter(|pending| pending.machine.id == machine.id) else {
            return;
        };
        let Step::Checking(key) = &mut pending.step else {
            return;
        };
        let added = checked.and_then(|()| self.list.add_machine(machine, Utc::now()));
        pending.step = match added {
            Ok(replaced) => {
                key.kept = true;
                for old in &replaced {
                    self.forget(old);
                }
                self.announce(DeviceChangeKind::Connected, &machine.name, &machine.sign_in);
                Step::Connected
            }
            Err(error) => Step::Failed(error),
        };
    }

    /// The person at the machine has said no or stopped the script, which has taken
    /// its line away.
    fn withdraw(&self, secret: &str, address: IpAddr) -> Result<(), ApiError> {
        let live = &mut *self.live();
        let stopped = ApiError::conflict("stopped_there")
            .saying("The machine was not connected: it was refused or stopped there.");
        if let Some(pending) = live.pending_of(secret, address) {
            match &pending.step {
                Step::Adding { .. } | Step::Checking(_) => pending.step = Step::Failed(stopped),
                // The owner still reads why.
                Step::Failed(_) => {}
                Step::Connected => live.machine = None,
            }
        }
        if let Some(request) = live.asking(secret, address) {
            let id = request.id.clone();
            let _ = live.joining.refuse(&id, Instant::now());
        }
        match self.known(secret, address) {
            Some(machine) => self.strike(&machine),
            None => Ok(()),
        }
    }

    /// Remove a machine from both sides. Returns what is left to do by hand.
    pub(super) async fn remove_machine(
        &self,
        machine: &Machine,
        config_dir: &Path,
    ) -> Result<Option<String>, ApiError> {
        let place = self.place(machine);
        let left = place.leave(self.state_dir(), &self.ssh).await;
        self.strike(machine)?;
        let Machine { id, user, .. } = machine;
        let mut to_do = Vec::new();
        if !left && machine.own_gate {
            to_do.push(format!(
                "Its line is still there and opens nothing any more. As {user} on that machine, \
                 delete the line that ends in ocean-{id} from ~/.ssh/authorized_keys"
            ));
        } else if !left {
            to_do.push(format!(
                "Ocean could not clean it up. Its key opens nothing any more. As {user} on that \
                 machine, run: ~/.ocean-gate/gate {id} leave"
            ));
        }
        if let Err(error) = DeviceRegistry::load(config_dir, self.joined().as_deref()) {
            to_do.push(format!(
                "Until devices.toml is right, Ocean can use no machine: {error}"
            ));
        }
        Ok((!to_do.is_empty()).then(|| to_do.join("\n")))
    }

    pub(super) fn machine(&self, id: &str) -> Option<Machine> {
        let machines = self.list.machines().ok()?;
        machines.into_iter().find(|machine| machine.id == id)
    }

    /// The machines that joined. None if the list cannot be read, which it logs.
    pub(crate) fn joined(&self) -> Option<Vec<Joined>> {
        let machines = self.list.machines().ok()?;
        Some(machines.iter().map(|machine| self.place(machine)).collect())
    }

    /// The machine with this key has just run an action, if it has joined.
    pub(crate) fn machine_used(&self, identity_file: &str) {
        let key = Path::new(identity_file).strip_prefix(self.keys());
        if let Some(id) = key.ok().and_then(Path::to_str) {
            self.list.machine_used(id, Utc::now());
        }
    }

    /// Delete the key of a machine that nobody finished connecting: its time is over,
    /// or Ocean stopped in the middle, and then only the file is left of it.
    pub(crate) fn delete_left_keys(&self) {
        self.live().pending(Instant::now());
        let Ok(files) = std::fs::read_dir(self.keys()) else {
            return;
        };
        let is_left = |file: &PathBuf| {
            let changed = file.metadata().and_then(|about| about.modified());
            let age = changed.ok().and_then(|changed| changed.elapsed().ok());
            id_of_key(file).is_some() && age > Some(LONGEST_JOINING)
        };
        let files = files.flatten().map(|file| file.path());
        let left: Vec<_> = files.filter(is_left).collect();
        if left.is_empty() {
            return;
        }
        // Read after the files, so that a machine that was kept meanwhile is in it.
        let Ok(ids) = self.list.ids() else {
            return;
        };
        for file in left {
            if !ids.iter().any(|id| id_of_key(&file) == Some(id)) {
                delete(&file);
            }
        }
    }

    fn known(&self, secret: &str, address: IpAddr) -> Option<Machine> {
        let mut machines = self.list.machines().ok()?.into_iter();
        machines.find(|machine| is_of(machine, secret, address))
    }

    /// The key goes first: a machine that did not answer still trusts it. Without its
    /// key an entry is of no use, and can be removed again.
    fn strike(&self, machine: &Machine) -> Result<(), ApiError> {
        if !delete(&self.keys().join(&machine.id)) {
            return Err(ApiError::internal("key_not_deleted").saying(
                "Ocean could not delete its key for this machine, so it is still in the list. \
                 Look at Ocean's log, then remove it again.",
            ));
        }
        self.list.remove_machine(&machine.id, Utc::now())?;
        self.forget(machine);
        self.announce(DeviceChangeKind::Removed, &machine.name, &machine.sign_in);
        Ok(())
    }

    /// Delete the files of a machine that is no longer in the list.
    fn forget(&self, machine: &Machine) {
        delete(&self.keys().join(&machine.id));
        let others = self.list.machines().unwrap_or_default();
        if !others.iter().any(|other| other.name == machine.name) {
            delete(&self.list.folder().join("known_hosts").join(&machine.name));
        }
    }

    fn place(&self, machine: &Machine) -> Joined {
        Joined {
            name: machine.name.clone(),
            host: machine.host.clone(),
            user: machine.user.clone(),
            port: machine.port,
            host_key: machine.host_key.clone(),
            identity_file: self.keys().join(&machine.id).display().to_string(),
        }
    }

    fn keys(&self) -> PathBuf {
        self.list.folder().join("keys")
    }

    /// Where the runs of ssh find `devices/known_hosts`.
    fn state_dir(&self) -> &Path {
        let folder = self.list.folder();
        folder.parent().unwrap_or(folder)
    }
}

/// A machine that has no key and no name yet.
fn candidate(asking: &Asking, identity_file: PathBuf) -> Joined {
    Joined {
        name: "machine".into(),
        host: asking.address.to_string(),
        user: asking.user.clone(),
        port: asking.port,
        host_key: asking.host_key.clone(),
        identity_file: identity_file.display().to_string(),
    }
}

fn is_of(machine: &Machine, secret: &str, address: IpAddr) -> bool {
    machine.host == address.to_string()
        && constant_time_eq(machine.secret_sha256.as_bytes(), sha256(secret).as_bytes())
}

/// `box` of `box.example.ts.net`, in the letters that a machine's name may have.
fn plain_name(label: &str) -> String {
    let first = label.split('.').next().unwrap_or_default();
    let plain = first.to_ascii_lowercase();
    let plain = plain.replace(
        |c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit(),
        "-",
    );
    let plain: String = plain
        .trim_matches('-')
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
    if plain.is_empty() {
        "machine".into()
    } else {
        plain
    }
}

/// What a refusal says to a person.
fn sentence(error: &ApiError) -> String {
    let (_, axum::Json(body)) = error.clone().response();
    let said = body["message"].as_str().unwrap_or(error.code());
    said.to_string()
}

/// A key that is deleted again unless the machine is kept.
struct Key {
    file: PathBuf,
    /// The public half, as `authorized_keys` takes it, ending in `ocean-<id>`.
    public: String,
    kept: bool,
}

impl Key {
    async fn make(folder: &Path, id: &str) -> io::Result<Self> {
        let mut private_folder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut private_folder, 0o700);
        private_folder.recursive(true).create(folder)?;
        let file = folder.join(id);
        if file.exists() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let mut key = Self {
            file,
            public: String::new(),
            kept: false,
        };
        let mut keygen = tokio::process::Command::from(command(KEYGEN, Purpose::Probe));
        keygen
            .args(["-q", "-t", "ed25519", "-N", "", "-C"])
            .arg(format!("ocean-{id}"))
            .arg("-f")
            .arg(&key.file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let (keygen, _group) = Group::start(&mut keygen)?;
        let ended = keygen.wait_with_output();
        let made = tokio::time::timeout(Duration::from_secs(20), ended).await??;
        if !made.status.success() {
            let said = String::from_utf8_lossy(&made.stderr).into_owned();
            return Err(io::Error::other(said));
        }
        let public = key.file.with_extension("pub");
        key.public = std::fs::read_to_string(&public)?.trim().to_string();
        std::fs::remove_file(public)?;
        Ok(key)
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        if !self.kept {
            delete(&self.file);
        }
    }
}

/// The id of the machine that Ocean made this key for. Files that a person put beside
/// it have names of another form.
fn id_of_key(file: &Path) -> Option<&str> {
    let name = file.file_stem()?.to_str()?;
    let id = uuid::Uuid::parse_str(name).ok()?;
    (id.to_string() == name).then_some(name)
}

/// Whether the file is gone now.
fn delete(file: &Path) -> bool {
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            tracing::warn!(file = %file.display(), %error, "a file of a machine was not deleted");
            false
        }
        _ => true,
    }
}
