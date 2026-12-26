//! The agents that Ocean brings along, as folders like any other agent.
//!
//! The daemon carries their files and puts them into the agents folder when it starts, so
//! every way to install or update Ocean brings them. A small record there says what it has
//! written. With that a later start can tell a copy that is still Ocean's own, which it
//! brings up to date, from one that somebody changed or deleted, which it leaves so.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, ErrorKind},
    path::Path,
};

use sha2::{Digest, Sha256};

use crate::durable;

/// Each agent with its files. The one with its limits comes first, so that nobody finds
/// the agent without them.
const AGENTS: &[(&str, [(&str, &str); 2])] = &[
    (
        "researcher",
        [
            (
                "agent.toml",
                include_str!("../agents/researcher/agent.toml"),
            ),
            (
                "instructions.md",
                include_str!("../agents/researcher/instructions.md"),
            ),
        ],
    ),
    (
        "reviewer",
        [
            ("agent.toml", include_str!("../agents/reviewer/agent.toml")),
            (
                "instructions.md",
                include_str!("../agents/reviewer/instructions.md"),
            ),
        ],
    ),
];

/// The SHA-256 of each file as Ocean last wrote it, by its path in the agents folder.
const RECORD: &str = ".ocean-agents.json";

/// What [`install`] did about one agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It was missing or from another version of Ocean, and is up to date now.
    Written,
    UpToDate,
    /// Somebody has changed or deleted it, or had an agent with this name before.
    LeftAlone,
}

/// Put Ocean's own agents into the agents folder `root`. With `deleted` also those that
/// somebody has deleted, but never over a file that is not Ocean's.
pub fn install(root: &Path, deleted: bool) -> io::Result<Vec<(&'static str, Outcome)>> {
    let record = root.join(RECORD);
    let before: BTreeMap<String, String> = match fs::read(&record) {
        // Without a record that can be read, only what is as in this version is Ocean's.
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error),
    };
    let mut written = before.clone();
    let mut outcomes = Vec::new();
    for (agent, files) in AGENTS {
        let mut outcome = Outcome::UpToDate;
        for (file, text) in files {
            let recorded = before.get(&format!("{agent}/{file}"));
            outcome = match fs::read(root.join(agent).join(file)) {
                Ok(found) if found == text.as_bytes() => outcome,
                Ok(found) if recorded == Some(&hash(&found)) => Outcome::Written,
                Err(error)
                    if error.kind() == ErrorKind::NotFound && (deleted || recorded.is_none()) =>
                {
                    Outcome::Written
                }
                _ => {
                    outcome = Outcome::LeftAlone;
                    break;
                }
            };
        }
        for (file, text) in files {
            if outcome == Outcome::Written {
                durable::replace(&root.join(agent).join(file), text)?;
            }
            if outcome != Outcome::LeftAlone {
                written.insert(format!("{agent}/{file}"), hash(text.as_bytes()));
            }
        }
        outcomes.push((*agent, outcome));
    }
    if written != before {
        durable::replace(&record, serde_json::to_vec_pretty(&written)?)?;
    }
    Ok(outcomes)
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentdir::{discover, resolve, validate};
    use Outcome::{LeftAlone, UpToDate, Written};

    /// What `install` does about `researcher` and `reviewer`.
    fn does(root: &Path, deleted: bool) -> [Outcome; 2] {
        let done = install(root, deleted).unwrap();
        assert_eq!([done[0].0, done[1].0], ["researcher", "reviewer"]);
        [done[0].1, done[1].1]
    }

    #[test]
    fn each_is_an_agent_without_fault_that_can_only_help() {
        for (name, files) in AGENTS {
            assert!(files.iter().all(|(_, text)| !text.contains('\r')), "{name}");
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("agents");
        assert_eq!(does(&root, false), [Written; 2]);
        assert_eq!(does(&root, false), [UpToDate; 2]);
        assert_eq!(discover(&root), ["researcher", "reviewer"]);
        for name in discover(&root) {
            let agent = resolve(&root, &name).unwrap();
            assert_eq!(validate(&agent), []);
            // The chat that sends it says which model it runs on.
            assert_eq!(agent.config.model, None);
            // A longer one is cut off in the text of `session_send`.
            assert!(agent.config.description.as_ref().unwrap().len() <= 160);
            let tools = agent.effective_tools().unwrap();
            for tool in &tools {
                let may = ocean_runtime::reading::TOOLS.contains(&tool.as_str());
                assert!(may, "no helper may have `{tool}` of {name}");
            }
            assert!(tools.iter().any(|tool| tool == ocean_runtime::reading::ASK));
            for never in [ocean_runtime::reading::SHELL, "session_send"] {
                assert!(!tools.iter().any(|tool| tool == never), "{name}: {never}");
            }
        }
    }

    #[test]
    fn a_copy_that_somebody_changed_or_deleted_stays_so() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(does(root, false), [Written; 2]);
        let mine = "model = 'fake-ok'\ntools = ['read']\n";
        fs::write(root.join("researcher/agent.toml"), mine).unwrap();
        fs::remove_dir_all(root.join("reviewer")).unwrap();
        assert_eq!(does(root, false), [LeftAlone; 2]);
        let saved = || fs::read_to_string(root.join("researcher/agent.toml")).unwrap();
        assert_eq!(saved(), mine);
        assert_eq!(discover(root), ["researcher"]);

        // Somebody asks for what he has deleted.
        assert_eq!(does(root, true), [LeftAlone, Written]);
        assert_eq!(saved(), mine);
        fs::remove_dir_all(root.join("researcher")).unwrap();
        assert_eq!(does(root, true), [Written, UpToDate]);
        assert_eq!(does(root, false), [UpToDate; 2]);
    }

    #[test]
    fn an_agent_that_was_there_before_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("researcher")).unwrap();
        fs::write(root.join("researcher/instructions.md"), "Mine.").unwrap();
        for deleted in [false, true] {
            does(root, deleted);
            assert!(!root.join("researcher/agent.toml").exists());
        }
        assert_eq!(does(root, false), [LeftAlone, UpToDate]);
    }

    /// The files of an earlier Ocean, as it left them, also after a crash in between.
    #[test]
    fn a_copy_of_an_earlier_version_is_brought_up_to_date() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        does(root, false);
        let folder = root.join("reviewer");
        let record = root.join(RECORD);
        let now = |file: &str| fs::read_to_string(folder.join(file)).unwrap();
        let files = ["agent.toml", "instructions.md"];
        let new = files.map(now);
        let earlier = fs::read_to_string(&record).unwrap();
        let earlier = new.iter().fold(earlier, |record, text| {
            record.replace(&hash(text.as_bytes()), &hash(b"earlier"))
        });
        for old in [&files[..], &files[1..]] {
            fs::write(&record, &earlier).unwrap();
            for file in old {
                fs::write(folder.join(file), "earlier").unwrap();
            }
            assert_eq!(does(root, false), [UpToDate, Written]);
            assert_eq!(files.map(now), new);
        }
        // The first start ended between the two files.
        fs::remove_file(&record).unwrap();
        fs::remove_file(folder.join(files[1])).unwrap();
        assert_eq!(does(root, false), [UpToDate, Written]);
        assert_eq!(files.map(now), new);
    }
}
