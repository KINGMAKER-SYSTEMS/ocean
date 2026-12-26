//! The code that a task names, in front of the first message of a chat.
//!
//! `ocean-code` makes it. Here is which chats get one, and that no turn waits for a
//! repository that is not indexed yet: the work goes on behind it, for the next chat.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ocean_agent_sdk::turn_notes;
use ocean_code::{Index, Pack, Task, PACK_TIME_LIMIT};
use ocean_core::SessionId;
use ocean_protocol::Model;
use ocean_runtime::context_checkpoint::context_budget;
use tokio::sync::oneshot;

use crate::config::StartingPack;
use crate::session::Session;
use crate::{AgentRuntime, PromptControl};

/// What a pack needs after the last search ends.
const FINISH: Duration = Duration::from_millis(50);

/// Where the indexes are, and how long a turn waits.
#[derive(Debug, Clone)]
pub(crate) struct Indexes {
    pub(crate) folder: PathBuf,
    pub(crate) limit: Duration,
}

impl AgentRuntime {
    /// Keeps the indexes for starting packs in `folder`. Without one there are no
    /// packs, whatever `ocean.toml` says.
    pub fn with_code_indexes(mut self, folder: Option<PathBuf>) -> Self {
        self.code_indexes = folder.map(|folder| Indexes {
            folder,
            limit: PACK_TIME_LIMIT,
        });
        self
    }

    /// The note with the code that `asked` names, or an empty string. Only a chat that
    /// has asked no model yet gets one, so it has one at most.
    pub(crate) async fn starting_pack(
        &self,
        session: &Session,
        control: &PromptControl,
        model: &Model,
        cwd: &str,
        asked: &str,
    ) -> String {
        let is_wanted = match self.settings.config.code.starting_pack {
            StartingPack::Off => false,
            StartingPack::Trial => {
                session.client_type.as_deref() == Some("factory") && is_in_trial(session.id)
            }
            StartingPack::On => true,
        };
        let Some(indexes) = self.code_indexes.as_ref().filter(|_| is_wanted) else {
            return String::new();
        };
        // A native CLI looks for itself, and in a small window the code would push the
        // task out.
        let has_room = context_budget(model).is_some();
        if !session.is_unasked() || !has_room || !control.may_read_the_project().await {
            return String::new();
        }
        let start = Instant::now();
        let (done, pack) = oneshot::channel();
        let work = Work {
            folder: indexes.folder.clone(),
            cwd: PathBuf::from(cwd),
            asked: asked.to_owned(),
            tagged: control.hashline_edits,
            until: start + indexes.limit.saturating_sub(FINISH),
        };
        // Not one of the runtime's threads: the daemon would wait for it when it ends.
        let thread = std::thread::Builder::new().name("code-index".into());
        let started = thread.spawn(move || {
            let pack = work.pack().unwrap_or_else(|error| {
                tracing::debug!(%error, "no starting pack");
                None
            });
            let _ = done.send(pack);
        });
        if let Err(error) = started {
            tracing::warn!(%error, "no starting pack");
        }
        let session_id = session.id;
        let Ok(Ok(Some(pack))) = tokio::time::timeout(indexes.limit, pack).await else {
            tracing::info!(%session_id, "no starting pack: no known name, or no index in time");
            return String::new();
        };
        tracing::info!(
            %session_id,
            tokens = pack.tokens(),
            milliseconds = start.elapsed().as_millis() as u64,
            is_cut_short = pack.is_cut_short,
            "the first message has the code that the task names"
        );
        if control.hashline_edits {
            self.remember_shown(session_id, &pack, cwd);
        }
        turn_notes::looked_up_code(&pack.text)
    }

    /// A hashline edit accepts the lines of a pack like those of a `read`.
    fn remember_shown(&self, session: SessionId, pack: &Pack, cwd: &str) {
        let store = self.capabilities.snapshots_for(&session.to_string());
        let Some(mut store) = store.as_ref().and_then(|store| store.lock().ok()) else {
            return;
        };
        store.resolve_in(Path::new(cwd));
        for shown in &pack.excerpts {
            let lines = (*shown.lines.start(), *shown.lines.end());
            store.record(&shown.path, &shown.source, [lines]);
        }
    }
}

/// Half of all chats, told apart by the last digit of the id, so that whoever counts
/// them later can tell too.
fn is_in_trial(chat: SessionId) -> bool {
    chat.as_u128().is_multiple_of(2)
}

struct Work {
    folder: PathBuf,
    cwd: PathBuf,
    asked: String,
    tagged: bool,
    until: Instant,
}

impl Work {
    fn pack(&self) -> anyhow::Result<Option<Pack>> {
        let mut index = Index::open(&self.folder, &self.cwd)?;
        // Indexes what is new to its end, however long that takes.
        let files = index.worktree()?;
        index.pack(
            &files,
            &Task {
                text: &self.asked,
                tagged: self.tagged,
                until: self.until,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Listing a large worktree takes most of the time, and the code is there at once
    /// after that.
    #[test]
    fn a_late_list_of_the_files_costs_only_the_searches() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("gate.rs"), "pub fn may_pass() {}\n").unwrap();
        for args in [&["init", "-q"][..], &["add", "gate.rs"]] {
            let mut git = std::process::Command::new("git");
            let status = git.args(args).current_dir(&project).status();
            assert!(status.unwrap().success());
        }
        let work = Work {
            folder: home.path().join("indexes"),
            cwd: project,
            asked: "Let may_pass say why.".into(),
            tagged: false,
            until: Instant::now(),
        };
        let pack = work.pack().unwrap().expect("the code");
        assert_eq!(pack.text, "File gate.rs:\n1\tpub fn may_pass() {}\n\n");
        assert!(pack.is_cut_short);
    }
}
