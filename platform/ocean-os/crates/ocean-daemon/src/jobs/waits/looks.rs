//! What looks whether it has happened: at a disk, at an address or at GitHub.

use std::{
    future::pending,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    },
    time::Duration,
};

use ocean_runtime::jobs::{
    wait::{Page, Searched, Seen, Watch, What},
    Folder, Wait,
};
use ocean_spawn::folder::{reach, read_about};
use tokio::task::spawn_blocking;

use crate::github::checks::{self, Checks, CommitChecks};

const LOOK_EVERY: Duration = Duration::from_secs(1);
/// The clock goes on while the computer sleeps, and a timer does not.
const LOOK_AT_CLOCK_EVERY: Duration = Duration::from_secs(30);
const ASK_EVERY: Duration = match cfg!(test) {
    true => Duration::from_millis(200),
    false => Duration::from_secs(15),
};
/// How long a look may take once the time is over, and a question to another computer.
const LAST_LOOK: Duration = Duration::from_secs(5);
const LAST_QUESTION: Duration = Duration::from_secs(45);

static WATCHES: AtomicU64 = AtomicU64::new(0);

pub(super) enum Look {
    /// With a number of its own.
    Disk(Watch, u64),
    Page(Page),
    Checks(CommitChecks),
}

impl Look {
    /// The rest is as for a [`Watch`].
    pub(super) fn new(
        wait: &Wait,
        folder: Option<Folder>,
        searched: Vec<Searched>,
        checks: &Arc<Checks>,
    ) -> Result<Self, String> {
        Ok(match wait.what {
            What::Url => Self::Page(Page::new(wait)?),
            What::Checks => {
                let commit = wait.target.as_deref().unwrap_or_default();
                Self::Checks(CommitChecks::new(checks, commit)?)
            }
            What::Job | What::Line | What::File | What::Time => {
                let watch = Watch::new(wait.clone(), folder, searched)?;
                Self::Disk(watch, WATCHES.fetch_add(1, Relaxed))
            }
        })
    }

    /// Look once. An error says why nobody can tell now, such as a disk that does not answer.
    pub(super) async fn once(self) -> (Self, Result<Option<Seen>, String>) {
        match self {
            Self::Disk(mut watch, number) => {
                let Some(file) = watch.path().map(Path::to_owned) else {
                    let looked = spawn_blocking(move || {
                        let seen = watch.look();
                        (Self::Disk(watch, number), seen)
                    });
                    return match looked.await {
                        Ok(looked) => looked,
                        // The daemon ends.
                        Err(_) => pending().await,
                    };
                };
                let mut looking = watch.clone();
                let looked = async {
                    reach(&file).await?;
                    let look = move || (looking.look(), looking);
                    read_about(file.parent().unwrap_or(&file), number, look).await
                };
                match looked.await {
                    Ok((seen, watch)) => (Self::Disk(watch, number), seen),
                    Err(silent) => (Self::Disk(watch, number), Err(silent.to_string())),
                }
            }
            Self::Page(mut page) => {
                let seen = page.look().await;
                (Self::Page(page), Ok(seen))
            }
            Self::Checks(mut checks) => {
                let seen = checks.look().await;
                (Self::Checks(checks), seen)
            }
        }
    }

    /// Why it had not happened when somebody last looked, if there is more to say.
    pub(super) fn last(&self) -> &str {
        match self {
            Self::Disk(..) => "",
            Self::Page(page) => page.last(),
            Self::Checks(checks) => checks.last(),
        }
    }

    /// Whether the last look has left something that is already there to the next one.
    pub(super) fn is_behind(&self) -> bool {
        matches!(self, Self::Disk(watch, _) if watch.is_behind())
    }

    pub(super) fn searched(&self) -> &[Searched] {
        match self {
            Self::Disk(watch, _) => watch.searched(),
            Self::Page(_) | Self::Checks(_) => &[],
        }
    }
}

/// How often to look for this, and how long a look may take once the time is over.
pub(super) fn pace(what: What) -> (Duration, Duration) {
    match what {
        What::Line | What::File => (LOOK_EVERY, LAST_LOOK),
        What::Job | What::Time => (LOOK_AT_CLOCK_EVERY, LAST_LOOK),
        What::Url => (ASK_EVERY, LAST_QUESTION),
        What::Checks => (checks::ASK_EVERY, LAST_QUESTION),
    }
}
