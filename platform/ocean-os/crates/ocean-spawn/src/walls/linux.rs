//! The wall as arguments for `bwrap`. It gives the program a view of the disk in which
//! only some folders can be written and the private ones are empty, and processes of its
//! own, or it could reach the whole disk through those of others. A later mount lies on
//! top of an earlier one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ocean_core::private_files::PRIVATE_NAMES;

use super::{Mode, Network, Places, Wall, DOORS_IN_TEMP, NO_SANDBOX};

/// Where every distribution has it. Looking for it could find one that a program
/// behind an earlier wall has put there.
const BWRAP: &str = "/usr/bin/bwrap";

/// Sockets of containers and of the user's services are in `/run`, so it is empty but
/// for what programs need to find the addresses of names, and the programs of NixOS.
const RUN: &[&str] = &[
    "/run/NetworkManager",
    "/run/current-system",
    "/run/resolvconf",
    "/run/systemd/resolve",
];

/// More sockets of containers, under home.
const CONTAINERS: &[&str] = &[".colima", ".lima", ".orbstack", ".rd"];

/// `bwrap` cannot let something happen and tell about it.
pub(super) fn can_record(_: &Wall) -> bool {
    false
}

pub(super) fn temporary_folders() -> Vec<PathBuf> {
    vec!["/tmp".into(), "/var/tmp".into(), std::env::temp_dir()]
}

pub(super) fn sandbox(wall: &Wall) -> Vec<OsString> {
    let cannot = match wall.network {
        Network::Open => !wall.closed_ports.is_empty(),
        Network::Local => true,
        Network::None => false,
    };
    if cannot || wall.mode == Mode::Record {
        return vec![NO_SANDBOX.into()];
    }
    let places = Places::of(wall);
    let mut view = View(vec![BWRAP.into()]);
    view.arguments(["--unshare-pid", "--ro-bind", "/", "/"]);
    view.arguments(["--dev", "/dev", "--proc", "/proc"]);
    if wall.network == Network::None {
        view.arguments(["--unshare-net"]);
    }
    let mut hidden = vec![PathBuf::from("/run")];
    hidden.extend(places.private.iter().cloned());
    hidden.extend(CONTAINERS.iter().map(|name| places.home.join(name)));
    hidden.retain(|folder| folder.is_dir() && !folder.is_symlink());
    for folder in &hidden {
        view.mount("--tmpfs", folder);
    }
    for folder in RUN {
        view.same("--ro-bind-try", Path::new(folder));
    }
    let names = PRIVATE_NAMES.iter().map(|name| places.home.join(name));
    for file in names.filter(|file| file.is_file()) {
        view.nothing_at(&file);
    }
    for place in places.writable.iter().chain(&places.exceptions) {
        view.same("--bind-try", place);
    }
    for place in &places.logins {
        view.same("--ro-bind-try", place);
    }
    // One that comes later is not closed, and neither is one that a program outside
    // makes while this one runs.
    for door in places.temp.iter().flat_map(|temp| doors(temp)) {
        match door.is_dir() {
            true => view.mount("--tmpfs", &door),
            false => view.nothing_at(&door),
        }
    }
    // What something is mounted on cannot be moved or replaced.
    for place in &places.held {
        view.same("--bind", place);
    }
    for place in &places.git.fixed {
        view.same(
            if place.is_dir() {
                "--bind"
            } else {
                "--ro-bind"
            },
            place,
        );
    }
    for place in &places.git.closed {
        view.close(place);
    }
    if let Some(state) = &places.git.state {
        view.same("--bind", state);
    }
    for place in &places.git.closed_in_state {
        view.close(place);
    }
    // Only now, because the mounts above need folders in there.
    for folder in &hidden {
        view.mount("--remount-ro", folder);
    }
    view.arguments(["--"]);
    view.0
}

fn doors(temp: &Path) -> Vec<PathBuf> {
    let entries = temp.read_dir().into_iter().flatten().flatten();
    let is_door = |name: &str| DOORS_IN_TEMP.iter().any(|door| name.starts_with(door));
    entries
        .filter(|entry| is_door(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path())
        .filter(|path| !path.is_symlink())
        .collect()
}

/// The arguments so far.
struct View(Vec<OsString>);

impl View {
    fn arguments<const N: usize>(&mut self, arguments: [&str; N]) {
        self.0.extend(arguments.map(Into::into));
    }

    fn mount(&mut self, how: &str, place: &Path) {
        self.0.extend([how.into(), place.into()]);
    }

    /// Show what the disk has at `place`, or go on without it for one that ends in
    /// `-try`.
    fn same(&mut self, how: &str, place: &Path) {
        self.0.extend([how.into(), place.into(), place.into()]);
    }

    /// Show a place of Git's that cannot be written. Only one that is there can be
    /// closed, so an empty one is made first, which means the same to Git.
    fn close(&mut self, place: &Path) {
        if !place.exists() {
            let is_file = place.file_name() == Some("config.worktree".as_ref());
            // If this fails, a program behind the wall cannot make it either.
            let _ = match is_file {
                true => std::fs::File::create_new(place).map(drop),
                false => std::fs::create_dir(place),
            };
        }
        self.same("--ro-bind-try", place);
    }

    fn nothing_at(&mut self, file: &Path) {
        self.0
            .extend(["--ro-bind".into(), "/dev/null".into(), file.into()]);
    }
}
