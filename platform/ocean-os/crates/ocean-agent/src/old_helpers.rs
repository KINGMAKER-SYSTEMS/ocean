//! Takes away what Ocean's first way to start helpers has left on a computer: the plugin
//! `ocean-subagents`, and the agent that its helpers ran as.
//!
//! The daemon does this when it starts, before it starts any plugin, so every way to update
//! Ocean does it. A file is deleted only if it is, byte for byte, one that Ocean once came
//! with. The results of those helpers are in the state folder, where this never looks.

use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use crate::own_agents::hash;

/// A folder that Ocean once installed, and the SHA-256 of every version of its files.
struct Installed<'a> {
    folder: &'a str,
    /// The one that makes others find the folder comes first.
    files: &'a [(&'a str, &'a [&'a str])],
}

const PLUGIN: Installed = Installed {
    folder: "ocean-subagents",
    files: &[
        (
            "plugin.toml",
            &[
                "960b9a679620f908f77c1590ea2acfd038affdaa10a1d882338e14ccd20f7d3a",
                "5e1998f2fa17400cbda404ea719ea8625c6a85dfffccfd2aa76a758b8aac306f",
                "487388b7fb674ca7bbb6dc82266925461e8069a055df7bc50a29e05bee84859c",
                "1ee2799a6f766645788b5f473be306e45293e46f52d8ddba616334b9ba9ff93b",
            ],
        ),
        (
            "ocean-subagents.py",
            &[
                "51e5d08015e4cc5cad98e3c9647ea8042e4c604e2319f9dde6801d602e7f9b83",
                "3ab8579e100abf0072206bf5559533742abff0f8cf9e2ef2cab4c0159e404b79",
                "9981a39d214d4e59dbc92b49abdb60b6ab8333f510f40a46c73c5655e11a2ce6",
                "122c850f2de011054ef20a20b156b580d93fc0b9a4eef2bb8d97e22f77833bab",
                "1b4e1dcb2d2f6d7f8e5a0858ad784608f5a16fe3377c945c251fc8355d6d5ad4",
                "01aa9b9c6f20ccca58e906bb7cc742aced21523f92049eca3cd30f7352540d95",
                "72b4503bcd5ff9558c3978de017595c92e46b23919a75e9ebb67b6865b9886e7",
                "531771cdead905e7f9feeddf008a2c6d702742ffcd67c88d1e370b7a2234a88b",
                "36ad3f75793d73e43986c49462e10b604fb381d01ded6320ad86567d11584ee2",
                "95909984cf0e71a12ab5d4166a36835152f68403de4973bb5823bebc4c226c24",
                "0ee27b00d291958e5c15aae2f63755d703b677a7f600358aae9b5531309d833d",
                "62f2a40019920adca26213276af08a35a51631eeb60bb10f6793a9227f0be36b",
                "20d15cbb441a3a3e0aae956f98d970def7cd30a5c9321f44e15664cef6463e9f",
                "8bb483a5e032cbb338a029723a8f5511d6255305a0d5cd8ddc08e045013e768c",
                "b374d800812f3f00320c2e0f7896e90be697ce5b91a60d6e1192c862c7009656",
                "c587ab1431a9588caf6e0db5c759d6562800eacaf39179f4ce051af3260870b5",
                "0474447a0022a4da1f4d7a8ae7a6b512bd3e021b924174cd709c82686c34b2fc",
                "1ae18b2997a807d0ccac93957ea698898ccf2aeaffc0df55ef407d0107ce12fe",
                "96b21530e680c58ba661018f62336d6536288a73b82c606f5ffbb4f1ef70002b",
            ],
        ),
    ],
};

const WORKER: Installed = Installed {
    folder: "ocean-subagent-worker",
    files: &[
        (
            "agent.toml",
            &["35c514fe1e152de431fa22d95a14da24f2a99adc2ad996dc3eb0d192f3334650"],
        ),
        (
            "instructions.md",
            &["caf51c6a2878fd9bc06e38052336601e5b368a6b4c022b7dfcdb66b7287a2ab6"],
        ),
    ],
};

/// What [`remove`] did about one folder.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Ocean's files are gone from this folder, and it too if nothing else was in it.
    Removed(PathBuf),
    /// All of it stays, because this is not as Ocean came with it.
    Kept(PathBuf),
}

/// Remove the plugin from the folder `plugins`, and its agent from `agents`. The agent stays
/// too where the plugin does, because its helpers run as that agent.
pub fn remove(plugins: &Path, agents: &Path) -> io::Result<Vec<Outcome>> {
    remove_both([(&PLUGIN, plugins), (&WORKER, agents)])
}

fn remove_both(both: [(&Installed, &Path); 2]) -> io::Result<Vec<Outcome>> {
    let mut outcomes = Vec::new();
    for (installed, root) in both {
        outcomes.extend(installed.remove(root)?);
        if matches!(outcomes.last(), Some(Outcome::Kept(_))) {
            break;
        }
    }
    Ok(outcomes)
}

impl Installed<'_> {
    fn remove(&self, root: &Path) -> io::Result<Option<Outcome>> {
        let folder = root.join(self.folder);
        // A link leads to files that somebody keeps elsewhere, as in a checkout.
        match fs::symlink_metadata(&folder) {
            Ok(found) if !found.is_dir() => return Ok(Some(Outcome::Kept(folder))),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            found => found?,
        };
        let mut own = Vec::new();
        for (file, versions) in self.files {
            let path = folder.join(file);
            match fs::symlink_metadata(&path) {
                Ok(found) if found.is_file() && versions.contains(&&*hash(&fs::read(&path)?)) => {
                    own.push(path);
                }
                Ok(_) => return Ok(Some(Outcome::Kept(path))),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        if own.is_empty() {
            return Ok(None);
        }
        for path in own {
            fs::remove_file(path)?;
        }
        // It fails, and should, if somebody has put something else there.
        let _ = fs::remove_dir(&folder);
        Ok(Some(Outcome::Removed(folder)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Outcome::{Kept, Removed};

    /// The worker as it was in every version.
    const AGENT: &str = r#"description = "Bounded child worker launched by the ocean-subagents plugin"
tools = ["read", "ls", "grep", "glob", "lsp", "web_fetch", "bash", "edit", "write", "hashline_edit"]
"#;
    const INSTRUCTIONS: &str = "# Ocean Subagent Worker

You are a bounded child worker launched by a parent Ocean session.

- Complete only the task supplied in the current turn.
- Work directly; never delegate, spawn another agent, or invoke Ocean subagent tools.
- Read and follow the applicable repository instructions before editing.
- Use only the tools exposed in this child session. Normal Ocean permissions still apply.
- Keep changes scoped to the assigned task and verify them with the narrowest relevant checks.
- Finish with a concise report: result, evidence, changed files, verification, and residual risks.
";

    struct Computer {
        dir: tempfile::TempDir,
        known: String,
    }

    impl Computer {
        /// Both folders as Ocean installed them. The plugin is a stand-in of one line a file.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let known = hash(b"plugin");
            let computer = Self { dir, known };
            for (file, text) in [
                ("plugins/ocean-subagents/plugin.toml", "plugin"),
                ("plugins/ocean-subagents/ocean-subagents.py", "plugin"),
                ("agents/ocean-subagent-worker/agent.toml", AGENT),
                ("agents/ocean-subagent-worker/instructions.md", INSTRUCTIONS),
            ] {
                computer.write(file, text);
            }
            computer
        }

        fn path(&self, path: &str) -> PathBuf {
            self.dir.path().join(path)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.path(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn remove(&self) -> Vec<Outcome> {
            let known = [&*self.known];
            let plugin = Installed {
                folder: PLUGIN.folder,
                files: &PLUGIN
                    .files
                    .iter()
                    .map(|(file, _)| (*file, &known[..]))
                    .collect::<Vec<_>>(),
            };
            let (plugins, agents) = (self.path("plugins"), self.path("agents"));
            remove_both([(&plugin, &plugins), (&WORKER, &agents)]).unwrap()
        }
    }

    #[test]
    fn what_ocean_installed_goes_and_everything_else_stays() {
        let computer = Computer::new();
        computer.write("plugins/mine/plugin.toml", "plugin");
        computer.write("agents/reviewer/agent.toml", AGENT);
        let (plugin, worker) = ("plugins/ocean-subagents", "agents/ocean-subagent-worker");
        let gone = [
            Removed(computer.path(plugin)),
            Removed(computer.path(worker)),
        ];
        assert_eq!(computer.remove(), gone);
        assert!(!computer.path(plugin).exists() && !computer.path(worker).exists());
        assert!(computer.path("plugins/mine/plugin.toml").exists());
        assert!(computer.path("agents/reviewer/agent.toml").exists());
        assert_eq!(computer.remove(), []);

        // A computer that never had any of it.
        let nowhere = computer.path("nowhere");
        assert_eq!(remove(&nowhere, &nowhere).unwrap(), []);
    }

    #[test]
    fn a_changed_plugin_stays_with_the_agent_that_it_needs() {
        let computer = Computer::new();
        let changed = "plugins/ocean-subagents/ocean-subagents.py";
        computer.write(changed, "plugin with a change");
        assert_eq!(computer.remove(), [Kept(computer.path(changed))]);
        for file in [
            changed,
            "plugins/ocean-subagents/plugin.toml",
            "agents/ocean-subagent-worker/agent.toml",
            "agents/ocean-subagent-worker/instructions.md",
        ] {
            assert!(computer.path(file).exists(), "{file}");
        }
    }

    #[test]
    fn a_changed_agent_stays_without_the_plugin() {
        let computer = Computer::new();
        let changed = "agents/ocean-subagent-worker/instructions.md";
        computer.write(changed, "Mine.");
        let plugin = computer.path("plugins/ocean-subagents");
        let done = [Removed(plugin), Kept(computer.path(changed))];
        assert_eq!(computer.remove(), done);
        assert!(computer
            .path("agents/ocean-subagent-worker/agent.toml")
            .exists());
    }

    /// Also after a daemon that ended between two files.
    #[test]
    fn a_file_that_somebody_added_stays() {
        let computer = Computer::new();
        computer.write("plugins/ocean-subagents/notes.txt", "Mine.");
        fs::remove_file(computer.path("plugins/ocean-subagents/plugin.toml")).unwrap();
        assert_eq!(computer.remove().len(), 2);
        assert!(computer.path("plugins/ocean-subagents/notes.txt").exists());
        assert!(!computer
            .path("plugins/ocean-subagents/ocean-subagents.py")
            .exists());
        assert_eq!(computer.remove(), []);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_deleted_through_a_link() {
        for linked in [
            "plugins/ocean-subagents",
            "plugins/ocean-subagents/plugin.toml",
        ] {
            let computer = Computer::new();
            let (link, target) = (computer.path(linked), computer.path("checkout"));
            fs::rename(&link, &target).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(computer.remove(), [Kept(link)]);
            assert!(target.exists());
        }
    }
}
