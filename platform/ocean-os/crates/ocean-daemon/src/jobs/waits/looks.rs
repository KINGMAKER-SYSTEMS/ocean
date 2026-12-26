//! What looks whether it has happened: at a disk, at an address or at GitHub.

use std::{future::pending, sync::Arc, time::Duration};

use ocean_runtime::jobs::{
    wait::{Page, Searched, Seen, Watch, What},
    Folder, Wait,
};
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

pub(super) enum Look {
    Disk(Watch),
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
                Self::Disk(Watch::new(wait.clone(), folder, searched)?)
            }
        })
    }

    /// Look once. A dead disk only keeps a thread. An error says why nobody can tell now.
    pub(super) async fn once(self) -> (Self, Result<Option<Seen>, String>) {
        match self {
            Self::Disk(mut watch) => {
                let looked = spawn_blocking(move || {
                    let seen = watch.look();
                    (Self::Disk(watch), seen)
                });
                match looked.await {
                    Ok(looked) => looked,
                    // The daemon ends.
                    Err(_) => pending().await,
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
            Self::Disk(_) => "",
            Self::Page(page) => page.last(),
            Self::Checks(checks) => checks.last(),
        }
    }

    pub(super) fn searched(&self) -> &[Searched] {
        match self {
            Self::Disk(watch) => watch.searched(),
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
