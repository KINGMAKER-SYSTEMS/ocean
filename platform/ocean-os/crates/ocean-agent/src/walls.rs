//! Which turns have a wall around their commands, and the record of what a wall that
//! blocks would have stopped.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use ocean_spawn::walls::Wall;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::session::Session;
use crate::undo::is_factory;
use crate::{durable, AgentRuntime};

/// Far more kinds than a week of builds has.
const MOST_KINDS: usize = 1_000;
/// How many folders of a path the record keeps, from home or from the top of the disk.
const DEPTH: usize = 3;
const LONGEST_NAME: usize = 200;

impl AgentRuntime {
    /// Put `wall` around what the turns of the factory start, each with the folder of
    /// the turn as its project.
    pub fn with_factory_wall(mut self, wall: Option<Wall>) -> Self {
        self.factory_wall = wall.map(Arc::new);
        self
    }

    pub(crate) fn wall_of(&self, session: &Session, cwd: &str) -> Option<Wall> {
        let wall = self.factory_wall.as_deref()?;
        is_factory(session, cwd).then(|| Wall {
            project: cwd.into(),
            ..wall.clone()
        })
    }
}

/// Something that a program did and a wall forbids.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Deed {
    /// `write`, `read`, `connect`, `start` or `signal`, `ask` for a service of the
    /// system, or else the system's own word for it.
    pub what: String,
    /// The first letters of its name, as the system keeps it.
    pub program: String,
    /// The folder of a file, or whom it was about.
    pub whom: String,
}

/// What recording walls saw, as `ocean doctor walls` shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WallRecord {
    /// When recording first worked, and when it last did.
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    /// How long it worked in all. Less than from `since` to `until` if there are gaps.
    pub seconds: u64,
    /// Why nothing is recorded at the moment.
    pub problem: Option<String>,
    #[serde(with = "rows")]
    pub deeds: BTreeMap<Deed, u64>,
    /// How many are only counted here, because there were too many kinds.
    pub others: u64,
}

impl WallRecord {
    /// Empty when there is no file.
    pub fn load(file: &Path) -> io::Result<Self> {
        match std::fs::read(file) {
            Ok(text) => Ok(serde_json::from_slice(&text)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, file: &Path) -> io::Result<()> {
        durable::replace(file, serde_json::to_vec(self)?)
    }

    /// Recording works now, and did for `seconds` in all.
    pub fn works(&mut self, seconds: u64) {
        let now = Utc::now();
        self.since.get_or_insert(now - Duration::from_secs(seconds));
        self.until = Some(now);
        self.seconds = seconds;
        self.problem = None;
    }

    /// Count what a line of `log stream --style ndjson` tells about the walls with this
    /// `tag`. Other lines tell nothing.
    pub fn count(&mut self, line: &str, tag: &str, home: &Path) -> bool {
        let Some((deed, times)) = read(line, tag, home) else {
            return false;
        };
        if self.deeds.len() < MOST_KINDS || self.deeds.contains_key(&deed) {
            *self.deeds.entry(deed).or_default() += times;
        } else {
            self.others += times;
        }
        true
    }
}

/// The message is `Sandbox: <program>(<process>) allow <what> <whom>` and the words of
/// the wall on a line of their own. In front of it can be how often that happened.
fn read(line: &str, tag: &str, home: &Path) -> Option<(Deed, u64)> {
    let line: Value = serde_json::from_str(line).ok()?;
    let message = line["eventMessage"].as_str()?;
    let message = message.strip_suffix(&format!("\nocean-wall {tag}"))?;
    let (before, message) = message.split_once("Sandbox: ")?;
    let times = before.split(' ').next()?.parse().unwrap_or(1);
    let (program, deed) = message.split_once(") allow ")?;
    let (program, _) = program.rsplit_once('(')?;
    let (operation, whom) = deed.split_once(' ').unwrap_or((deed, ""));
    let (what, whom) = match operation.split(['-', '*']).next()? {
        "file" if operation.starts_with("file-write") => ("write", folder(whom, home)),
        "file" if operation.starts_with("file-read") => ("read", folder(whom, home)),
        "network" => ("connect", whom.to_owned()),
        "process" if operation.starts_with("process-exec") => ("start", whom.to_owned()),
        "mach" => ("ask", whom.to_owned()),
        // It would name a process.
        "signal" => ("signal", String::new()),
        _ => (operation, String::new()),
    };
    let deed = Deed {
        what: plain(what),
        program: plain(program),
        whom: plain(&whom),
    };
    Some((deed, times))
}

/// The folder that holds `path`, or one above it.
fn folder(path: &str, home: &Path) -> String {
    let path = Path::new(path);
    let folder = path.parent().unwrap_or(path);
    let (top, below) = match folder.strip_prefix(home) {
        Ok(below) => ("~", below),
        Err(_) => ("", folder.strip_prefix("/").unwrap_or(folder)),
    };
    let names = below.components().take(DEPTH);
    let names = names.map(|name| format!("/{}", name.as_os_str().to_string_lossy()));
    let folder = top.to_owned() + &names.collect::<String>();
    if folder.is_empty() {
        "/".into()
    } else {
        folder
    }
}

/// A program chooses the names of its files, and somebody reads them in a terminal.
fn plain(name: &str) -> String {
    let name = name.chars().filter(|letter| !letter.is_control());
    name.take(LONGEST_NAME).collect()
}

/// JSON has no maps from anything but text.
mod rows {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::Deed;

    #[derive(Serialize, Deserialize)]
    struct Row<D> {
        #[serde(flatten)]
        deed: D,
        times: u64,
    }

    pub fn serialize<S: Serializer>(deeds: &BTreeMap<Deed, u64>, to: S) -> Result<S::Ok, S::Error> {
        let row = |(deed, times): (_, &u64)| Row {
            deed,
            times: *times,
        };
        to.collect_seq(deeds.iter().map(row))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        from: D,
    ) -> Result<BTreeMap<Deed, u64>, D::Error> {
        let rows = Vec::<Row<Deed>>::deserialize(from)?;
        Ok(rows.into_iter().map(|row| (row.deed, row.times)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(message: &str) -> String {
        serde_json::json!({ "eventMessage": message }).to_string()
    }

    #[test]
    fn the_log_becomes_counts_per_program_and_folder() {
        let home = Path::new("/home/me");
        let mut record = WallRecord::default();
        for (message, counts) in [
            ("Sandbox: cargo(12) allow file-write-create /home/me/.cargo/bin/x\nocean-wall t", true),
            ("Sandbox: cargo(13) allow file-write-data /home/me/.cargo/bin/y\nocean-wall t", true),
            ("3 duplicate reports for Sandbox: cargo(13) allow file-write-data /home/me/.cargo/bin/y\nocean-wall t", true),
            ("Sandbox: node(9) allow file-read-data /home/me/a/b/c/d/.env\nocean-wall t", true),
            ("Sandbox: My (App)(7) allow file-write-create /x\nocean-wall t", true),
            ("Sandbox: bash(7) allow signal others [sleep(8)]\nocean-wall t", true),
            ("Sandbox: bash(7) allow process-exec* /bin/launchctl\nocean-wall t", true),
            ("Sandbox: git(7) allow mach-lookup com.apple.SecurityServer\nocean-wall t", true),
            ("Sandbox: open(7) allow lsopen\nocean-wall t", true),
            ("Sandbox: sh(7) allow file-write-create /a\u{1b}[2J/x\nocean-wall t", true),
            // Of another Ocean, and of another program.
            ("Sandbox: cargo(12) allow file-write-create /home/me/x\nocean-wall other", false),
            ("Sandbox: cargo(12) deny(1) file-write-create /home/me/x", false),
        ] {
            assert_eq!(record.count(&line(message), "t", home), counts, "{message}");
        }
        assert!(!record.count("Filtering the log data", "t", home));
        let deeds: Vec<String> = record
            .deeds
            .iter()
            .map(|(deed, times)| format!("{times} {} {} {}", deed.what, deed.program, deed.whom))
            .collect();
        assert_eq!(
            deeds,
            [
                "1 ask git com.apple.SecurityServer",
                "1 lsopen open ",
                "1 read node ~/a/b/c",
                "1 signal bash ",
                "1 start bash /bin/launchctl",
                "1 write My (App) /",
                "5 write cargo ~/.cargo/bin",
                "1 write sh /a[2J",
            ]
        );

        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("walls/record.json");
        assert_eq!(WallRecord::load(&file).unwrap(), WallRecord::default());
        record.save(&file).unwrap();
        assert_eq!(WallRecord::load(&file).unwrap(), record);
    }

    #[test]
    fn a_program_that_writes_everywhere_does_not_fill_the_memory() {
        let mut record = WallRecord::default();
        for number in 0..MOST_KINDS + 5 {
            let message =
                format!("Sandbox: sh(1) allow file-write-create /{number}/x\nocean-wall t");
            assert!(record.count(&line(&message), "t", Path::new("/home")));
        }
        let again = "Sandbox: sh(1) allow file-write-create /0/x\nocean-wall t";
        assert!(record.count(&line(again), "t", Path::new("/home")));
        assert_eq!((record.deeds.len(), record.others), (MOST_KINDS, 5));
    }
}
