//! What takes up the space that an Ocean needs, and what deletes each part of it.
//! `ocean doctor` and `GET /v1/status` show it. The daemon keeps the parts that
//! Ocean deletes by itself below one limit together; its `storage.rs` says how.

use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::places::{self, Places};

pub const GB: u64 = 1_000_000_000;
/// With less free space than this, the daemon makes only one copy a day.
pub const LOW_DISK: u64 = 5 * GB;
/// Below the home folder: the programs that the updater installs, and where it
/// builds them.
pub const PROGRAMS: &str = ".local/libexec/ocean-daemon";
pub const BUILD: &str = ".local/share/ocean-daemon";
/// Below [`BUILD`]: where Cargo builds, and what the daemon calls it while it deletes it.
pub const TARGETS: [(&str, &str); 2] = [
    ("src/platform/ocean-os/target", "old-build-daemon"),
    ("src/apps/ocean-surface/target", "old-build-web"),
];
/// Below the home folder: what the installers of the browser pool and of the Whisper
/// server download and make.
const INSTALLED: &str = ".local/share/ocean";
/// How the private folders of browsers begin, in the folder for temporary files and
/// beside the downloads. `ocean-browser` makes and removes them.
const PRIVATE_BROWSER: &str = "ocean-chrome-";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Part {
    Chats,
    Rooms,
    Notes,
    Usage,
    Observatory,
    Agents,
    SharedBrowser,
    Restored,
    OtherOceans,
    BrowserPool,
    Speech,
    Other,
    Copies,
    Undo,
    Code,
    Jobs,
    Downloads,
    PrivateBrowsers,
    ToolResults,
    Programs,
    Build,
    Logs,
}

impl Part {
    /// What it is, what deletes it, and whether the limit counts it.
    fn describe(self) -> (&'static str, &'static str, bool) {
        match self {
            Self::Chats => ("chats", "you, or OCEAN_SESSION_TTL_DAYS", false),
            Self::Rooms => (
                "rooms and their files",
                "you, or OCEAN_ROOM_RETENTION_DAYS",
                false,
            ),
            Self::Notes => ("notes of agents and titles", "you", false),
            Self::Usage => (
                "what requests to models have used",
                "Ocean, all but the sums of days after 90 days",
                false,
            ),
            Self::Observatory => ("the Observatory's record", "Ocean, after 7 days", false),
            Self::Agents => ("agents, assistants and skills", "you", false),
            Self::SharedBrowser => ("the browser that agents share", "you", false),
            Self::Restored => ("what `ocean restore` put aside or unpacked", "you", false),
            Self::OtherOceans => (
                "copies and jobs of other Oceans",
                "those Oceans, or you once one is gone",
                false,
            ),
            Self::BrowserPool => (
                "the browser pool and its virtual machine",
                "you, with `ops/install-browser-pool.sh --uninstall --purge`",
                false,
            ),
            Self::Speech => (
                "the models of the Whisper server",
                "you, with `ops/install-whisper-server.sh --uninstall --purge`",
                false,
            ),
            Self::Other => ("settings and everything else", "you", false),
            Self::Copies => ("copies of Ocean's data", "Ocean, after 14 days", true),
            Self::Undo => ("the undo record", "Ocean, after 14 days", true),
            Self::Code => (
                "what Ocean learned of your code",
                "Ocean, after 30 days without use",
                true,
            ),
            Self::Jobs => (
                "output of commands in the background",
                "Ocean, after 7 days",
                true,
            ),
            Self::Downloads => ("downloads of private browsers", "Ocean, after 7 days", true),
            Self::PrivateBrowsers => (
                "private browsers",
                "Ocean, when they close or at its next start",
                true,
            ),
            Self::ToolResults => ("long results of tools", "Ocean, after a day", true),
            Self::Programs => (
                "Ocean's programs and their source",
                "the updater, all but the newest four programs",
                true,
            ),
            Self::Build => (
                "the build of the updater",
                "Ocean, when the limit is reached",
                true,
            ),
            Self::Logs => ("logs", "Ocean, beyond 120 MB", true),
        }
    }
}

/// One part, with what it takes up on the disk.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Space {
    pub part: Part,
    pub what: &'static str,
    /// Who or what deletes it.
    pub deleted_by: &'static str,
    /// Whether the limit counts it.
    pub limited: bool,
    pub bytes: u64,
    /// Where most of it is. Not for `GET /v1/status`, which names no path.
    #[serde(skip)]
    pub place: PathBuf,
}

/// The bytes of all parts that the limit counts.
pub fn limited(spaces: &[Space]) -> u64 {
    let limited = spaces.iter().filter(|space| space.limited);
    limited.map(|space| space.bytes).sum()
}

/// The free space where the data is, or beside the copies if there is less.
pub fn free_space(places: &Places) -> io::Result<u64> {
    let free = |folder: &Path| {
        let there = folder.ancestors().find(|folder| folder.exists());
        fs2::available_space(there.unwrap_or(folder))
    };
    Ok(free(&places.config)?.min(free(&places.state)?))
}

/// Every part that takes up space, the largest first. A large Ocean has hundreds of
/// thousands of files: `go_on` is asked before each folder, and `false` ends the
/// walk without a result. What cannot be read is left out.
pub fn measure(
    places: &Places,
    home: Option<&Path>,
    go_on: &mut dyn FnMut() -> bool,
) -> Option<Vec<Space>> {
    let mut known = HashMap::new();
    let mut place = HashMap::new();
    for (part, path) in parts(places, home) {
        // One that is a link leads to where the space is taken.
        if let Ok(path) = path.canonicalize() {
            place.entry(part).or_insert_with(|| path.clone());
            known.entry(path).or_insert(part);
        }
    }
    let is_inside = |path: &Path| {
        let mut above = path.ancestors().skip(1);
        above.any(|above| known.contains_key(above))
    };
    let mut walk = Walk {
        known: &known,
        bytes: HashMap::new(),
        linked: HashSet::new(),
        folders: Vec::new(),
    };
    for (path, part) in known.iter().filter(|(path, _)| !is_inside(path)) {
        if let Ok(meta) = path.symlink_metadata() {
            walk.add(path.clone(), &meta, *part);
        }
    }
    while let Some((folder, part)) = walk.folders.pop() {
        if !go_on() {
            return None;
        }
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            if let Ok(meta) = entry.metadata() {
                walk.add(entry.path(), &meta, part);
            }
        }
    }
    let mut spaces: Vec<Space> = walk
        .bytes
        .into_iter()
        .filter(|(_, bytes)| *bytes > 0)
        .map(|(part, bytes)| {
            let (what, deleted_by, limited) = part.describe();
            Space {
                part,
                what,
                deleted_by,
                limited,
                bytes,
                place: place.remove(&part).unwrap_or_default(),
            }
        })
        .collect();
    spaces.sort_by(|a, b| (b.bytes, a.what).cmp(&(a.bytes, b.what)));
    Some(spaces)
}

struct Walk<'a> {
    known: &'a HashMap<PathBuf, Part>,
    bytes: HashMap<Part, u64>,
    /// Files with several names, as in the copies. They take their space once.
    linked: HashSet<(u64, u64)>,
    folders: Vec<(PathBuf, Part)>,
}

impl Walk<'_> {
    /// `above` is what the folder around `path` belongs to. Links are not followed.
    fn add(&mut self, path: PathBuf, meta: &Metadata, above: Part) {
        if several_names(meta).is_some_and(|file| !self.linked.insert(file)) {
            return;
        }
        let part = *self.known.get(&path).unwrap_or(&above);
        *self.bytes.entry(part).or_default() += on_disk(meta);
        if meta.is_dir() {
            self.folders.push((path, part));
        }
    }
}

/// Which file it is, if it has more than one name.
#[cfg(unix)]
fn several_names(meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    (!meta.is_dir() && meta.nlink() > 1).then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn several_names(_meta: &Metadata) -> Option<(u64, u64)> {
    None
}

#[cfg(unix)]
fn on_disk(meta: &Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(meta) * 512
}

#[cfg(not(unix))]
fn on_disk(meta: &Metadata) -> u64 {
    meta.len()
}

/// Where each part is, its main place first. Whatever is in the config folder and in
/// the state folder besides is `Other`, so that nothing there goes without a name.
fn parts(places: &Places, home: Option<&Path>) -> Vec<(Part, PathBuf)> {
    let (config, state) = (&places.config, &places.state);
    let mut parts = vec![
        (Part::Chats, config.join("sessions")),
        (Part::Rooms, places::room_attachments(config)),
        (Part::Agents, places::agents(config)),
        (Part::Agents, places::assistants(config)),
        (Part::Agents, places::skills(config)),
        (Part::SharedBrowser, config.join("chrome-profile")),
        (Part::SharedBrowser, config.join("chrome-for-testing")),
        (Part::ToolResults, config.join("artifacts")),
        (Part::Copies, places.copies.clone()),
        (Part::OtherOceans, state.join("copies")),
        (Part::OtherOceans, state.join("jobs")),
        (Part::Undo, state.join("undo")),
        (Part::Code, places::code_indexes(state)),
        (Part::Downloads, state.join("browser-files")),
        (Part::Logs, state.join("logs")),
    ];
    parts.extend(places::jobs(state, config).map(|jobs| (Part::Jobs, jobs)));
    for (part, database) in [
        (Part::Rooms, places::rooms_database(config)),
        (Part::Notes, config.join("memory.sqlite")),
        (Part::Notes, places::titles_database(config)),
        (Part::Usage, config.join("usage.db")),
        (Part::Observatory, config.join("observatory.db")),
        (Part::Chats, config.join("session-index.db")),
    ] {
        for end in ["", "-wal", "-shm", "-journal"] {
            let mut file = database.clone().into_os_string();
            file.push(end);
            parts.push((part, file.into()));
        }
    }
    if let Some(home) = home {
        parts.push((Part::Programs, home.join(PROGRAMS)));
        parts.push((Part::Programs, home.join(".local/libexec/ocean-tui")));
        let build = home.join(BUILD);
        for (target, old) in TARGETS.map(|(target, old)| (build.join(target), build.join(old))) {
            if is_from_cargo(&target) {
                parts.push((Part::Build, target));
            }
            parts.push((Part::Build, old));
        }
        parts.push((Part::Programs, build));
        let installed = home.join(INSTALLED);
        parts.push((Part::BrowserPool, installed.join("colima")));
        parts.push((Part::BrowserPool, installed.join("browser-pool")));
        parts.push((Part::Speech, installed.join("whisper")));
    }
    parts.push((Part::Programs, state.join("delete-guard")));
    let restored = |name: &str| name.starts_with("replaced-") || name.starts_with("restored-");
    let browser = |name: &str| name.starts_with(PRIVATE_BROWSER);
    parts.extend(named(state, restored).map(|path| (Part::Restored, path)));
    for folder in [std::env::temp_dir(), state.join("browser-files")] {
        parts.extend(named(&folder, browser).map(|path| (Part::PrivateBrowsers, path)));
    }
    parts.push((Part::Other, config.clone()));
    parts.push((Part::Other, state.clone()));
    parts
}

/// Whether Cargo made this folder, and no link leads to it.
pub fn is_from_cargo(target: &Path) -> bool {
    const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55";
    let is_folder = target.symlink_metadata().is_ok_and(|meta| meta.is_dir());
    let tag = fs::read_to_string(target.join("CACHEDIR.TAG"));
    is_folder && tag.is_ok_and(|tag| tag.starts_with(TAG))
}

fn named(folder: &Path, wanted: impl Fn(&str) -> bool) -> impl Iterator<Item = PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter(move |entry| entry.file_name().to_str().is_some_and(&wanted))
        .map(|entry| entry.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: u64 = 1_000_000;

    fn write(folder: &Path, name: &str) -> PathBuf {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![1; FILE as usize]).unwrap();
        path
    }

    /// The number of files of [`FILE`] bytes in each part.
    fn files(spaces: &[Space]) -> Vec<(Part, u64)> {
        let mut files: Vec<_> = spaces
            .iter()
            .map(|space| (space.part, (space.bytes + FILE / 2) / FILE))
            .filter(|(_, files)| *files > 0)
            .collect();
        files.sort_by_key(|(part, _)| format!("{part:?}"));
        files
    }

    #[test]
    fn every_byte_has_a_name_and_none_counts_twice() {
        let folder = tempfile::tempdir().unwrap();
        let (home, state) = (folder.path(), folder.path().join(".local/state/ocean"));
        let config = home.join("config");
        fs::create_dir_all(&config).unwrap();
        let places = Places::new(&config, &state).unwrap();
        for name in [
            "sessions/work/a.json",
            "session-index.db",
            "rooms.db",
            "rooms.db-wal",
            "room-attachments/room/file",
            "memory.sqlite",
            "observatory.db",
            "usage.db",
            "usage.db-wal",
            "skills/docker/SKILL.md",
            "chrome-profile/Cache",
            "artifacts/chat/a.artifact",
            "something-new",
        ] {
            write(&config, name);
        }
        for name in [
            "undo/project.git/objects/pack",
            "code/0a1b2c3d.db",
            "browser-files/chat-a/film",
            "browser-files/ocean-chrome-1-2-3/half",
            "logs/daemon.log",
            "copies/another-0a1b2c3d/000001-x/rooms.db.gz",
            "jobs/another-0a1b2c3d/1-0a1b2c3d/out",
            "delete-guard/bin/rm",
            "replaced-2026/sessions/a.json",
            "grokbot/data",
        ] {
            write(&state, name);
        }
        write(&places::jobs(&state, &config).unwrap(), "1-0a1b2c3d/out");
        write(home, ".local/libexec/ocean-daemon/ocean-daemon-1");
        for name in [
            "src/README.md",
            "src/platform/ocean-os/target/x",
            "src/apps/ocean-surface/target/not-from-cargo",
            "old-build-web/x",
        ] {
            write(&home.join(BUILD), name);
        }
        let target = home.join(BUILD).join(TARGETS[0].0);
        let tag = "Signature: 8a477f597d28d172789f06886806bc55";
        fs::write(target.join("CACHEDIR.TAG"), tag).unwrap();
        for name in [
            "colima/_lima/_disks/ocean-browsers/datadisk",
            "browser-pool/seeds/a/Cookies",
            "whisper/ggml-small.en.bin",
        ] {
            write(&home.join(INSTALLED), name);
        }
        let first = write(&places.copies, "000001-x/sessions/a.json.gz");
        let second = places.copies.join("000002-x");
        fs::create_dir(&second).unwrap();
        fs::hard_link(first, second.join("a.json.gz")).unwrap();

        let spaces = measure(&places, Some(home), &mut || true).unwrap();
        let expected = [
            (Part::Agents, 1),
            (Part::BrowserPool, 2),
            (Part::Build, 2),
            (Part::Chats, 2),
            (Part::Code, 1),
            (Part::Copies, if cfg!(unix) { 1 } else { 2 }),
            (Part::Downloads, 1),
            (Part::Jobs, 1),
            (Part::Logs, 1),
            (Part::Notes, 1),
            (Part::Observatory, 1),
            (Part::Other, 2),
            (Part::OtherOceans, 2),
            (Part::PrivateBrowsers, 1),
            (Part::Programs, 4),
            (Part::Restored, 1),
            (Part::Rooms, 3),
            (Part::SharedBrowser, 1),
            (Part::Speech, 1),
            (Part::ToolResults, 1),
            (Part::Undo, 1),
            (Part::Usage, 2),
        ];
        assert_eq!(files(&spaces), expected);
        assert!(spaces.is_sorted_by(|a, b| a.bytes >= b.bytes));
        for (part, main) in [
            (Part::Chats, config.join("sessions")),
            (Part::Programs, home.join(PROGRAMS)),
        ] {
            let space = spaces.iter().find(|space| space.part == part);
            assert_eq!(space.unwrap().place, main.canonicalize().unwrap());
        }
        // What a person made or installed is never part of the limit.
        for part in [Part::Chats, Part::BrowserPool, Part::Speech] {
            let space = spaces.iter().find(|space| space.part == part);
            assert!(!space.unwrap().limited, "{part:?}");
        }
        let unlimited = spaces.iter().filter(|space| !space.limited);
        let all: u64 = spaces.iter().map(|space| space.bytes).sum();
        let unlimited: u64 = unlimited.map(|space| space.bytes).sum();
        assert_eq!(limited(&spaces), all - unlimited);

        assert_eq!(measure(&places, Some(home), &mut || false), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_chats_counts_and_a_link_among_them_does_not() {
        use std::os::unix::fs::symlink;
        let folder = tempfile::tempdir().unwrap();
        let (config, disk) = (folder.path().join("config"), folder.path().join("disk"));
        write(&disk, "chats/a.json");
        write(&disk, "film");
        fs::create_dir(&config).unwrap();
        symlink(disk.join("chats"), config.join("sessions")).unwrap();
        symlink(disk.join("film"), disk.join("chats/film")).unwrap();
        let places = Places::new(&config, &folder.path().join("state")).unwrap();
        let spaces = measure(&places, None, &mut || true).unwrap();
        assert_eq!(files(&spaces), [(Part::Chats, 1)]);
    }
}
