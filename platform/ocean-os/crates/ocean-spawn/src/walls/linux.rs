//! The wall as arguments for `bwrap`. It gives the program a view of the disk in which
//! only some folders can be written and the private ones are empty, and processes of its
//! own, or it could reach the whole disk through those of others. A later mount lies on
//! top of an earlier one, so a folder is mounted before what is in it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ocean_core::private_files::PRIVATE_NAMES;

use super::{real, Access, Mode, Network, Places, Wall, DOORS_IN_TEMP, NO_SANDBOX};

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
    let mut arguments: Vec<OsString> = vec![BWRAP.into()];
    arguments.extend(["--unshare-pid", "--ro-bind", "/", "/"].map(Into::into));
    arguments.extend(["--dev", "/dev", "--proc", "/proc"].map(Into::into));
    if wall.network == Network::None {
        arguments.push("--unshare-net".into());
    }
    let view = view(&Places::of(wall));
    for (place, shown) in &view {
        let (how, from) = match shown {
            Shown::Nothing | Shown::Fresh => ("--tmpfs", None),
            Shown::EmptyFile => ("--ro-bind", Some(Path::new("/dev/null"))),
            Shown::Same(how) => (*how, Some(place.as_path())),
        };
        arguments.push(how.into());
        arguments.extend(from.map(Into::into));
        arguments.push(place.into());
    }
    // Only now, because the mounts above need folders in there.
    for (place, _) in view.iter().filter(|(_, shown)| **shown == Shown::Nothing) {
        arguments.extend(["--remount-ro".into(), place.into()]);
    }
    arguments.push("--".into());
    arguments
}

/// What a program behind the wall finds in a place.
#[derive(PartialEq, Eq)]
enum Shown {
    /// An empty folder.
    Nothing,
    /// An empty folder that it can fill.
    Fresh,
    EmptyFile,
    /// What the disk has there, mounted like this. One that ends in `-try` may be gone.
    Same(&'static str),
}

const WRITE: Shown = Shown::Same("--bind-try");
const READ: Shown = Shown::Same("--ro-bind-try");

/// Every place that is not as the read-only disk has it, all without links. A folder
/// comes before what is in it, or its mount would cover those. Of two for the same place
/// the later one here counts.
fn view(places: &Places) -> BTreeMap<PathBuf, Shown> {
    let mut view = BTreeMap::from([(PathBuf::from("/run"), Shown::Nothing)]);
    view.extend(RUN.iter().map(|folder| (folder.into(), READ)));
    let mut hide = |folder: &Path| {
        // Behind a link is a folder that is here under its own name.
        if folder.is_dir() && real(folder) == folder {
            view.insert(folder.to_owned(), Shown::Nothing);
        }
    };
    for name in CONTAINERS {
        hide(&real(&places.home.join(name)));
    }
    for place in places.private.keys() {
        hide(place);
    }
    // One that comes later is not closed, and neither is one that a program outside
    // makes while this one runs.
    for door in places.temp.iter().flat_map(|temp| doors(temp)) {
        let shown = if door.is_dir() {
            Shown::Fresh
        } else {
            Shown::EmptyFile
        };
        view.insert(door, shown);
    }
    let is_open = |file: &PathBuf| places.writable.iter().any(|open| file.starts_with(open));
    let names = PRIVATE_NAMES.iter();
    let names = names.map(|name| real(&places.home.join(name)));
    let names = names.filter(|file| file.is_file() && !is_open(file));
    view.extend(names.map(|file| (file, Shown::EmptyFile)));

    view.extend(places.writable.iter().map(|place| (place.clone(), WRITE)));
    for (place, access) in &places.private {
        match access {
            Access::None => continue,
            Access::Read => view.insert(place.clone(), READ),
            Access::Write => view.insert(place.clone(), WRITE),
        };
    }

    // What something is mounted on cannot be moved or replaced.
    let same = |how| move |place: &PathBuf| (place.clone(), Shown::Same(how));
    let git = &places.git;
    let (folders, files): (Vec<_>, Vec<_>) = git.fixed.iter().partition(|place| place.is_dir());
    view.extend(places.held.iter().chain(folders).map(same("--bind")));
    view.extend(files.into_iter().map(same("--ro-bind")));
    for place in git.closed.iter().chain(&git.closed_in_state) {
        make(place);
        view.insert(place.clone(), READ);
    }
    view.extend(git.state.iter().map(same("--bind")));
    view
}

/// Only a place of Git's that is there can be closed, so an empty one is made first,
/// which means the same to Git.
fn make(place: &Path) {
    if place.exists() {
        return;
    }
    // If this fails, a program behind the wall cannot make it either.
    let _ = match place.file_name() == Some("config.worktree".as_ref()) {
        true => std::fs::File::create_new(place).map(drop),
        false => std::fs::create_dir(place),
    };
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
