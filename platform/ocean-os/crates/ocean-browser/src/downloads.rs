//! **Downloads**, from the moment a browser starts: Chrome reports each one to
//! the connection that asked for it, and a finished file gets a path that an
//! agent can use.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use chromiumoxide::cdp::browser_protocol::browser::{
    CancelDownloadParams, DownloadProgressState, EventDownloadProgress, EventDownloadWillBegin,
    SetDownloadBehaviorBehavior, SetDownloadBehaviorParams,
};
use futures::StreamExt;
use serde::Serialize;
use tokio::sync::watch;

use crate::launch::Task;
use crate::perception::cut;
use crate::{files, BrowserError, BrowserHandle, LaunchedChrome, Result, MAX_URL_CHARS};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    InProgress,
    Completed,
    Canceled,
    Failed,
}

/// One download, as an agent sees it.
#[derive(Clone, Debug, Serialize)]
pub struct Download {
    #[serde(skip)]
    guid: String,
    pub name: String,
    pub url: String,
    pub state: DownloadState,
    /// Where the complete file is. Always a file that is there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub received_bytes: u64,
    /// `None` when the server did not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    /// Why there is no file, or no path to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

impl Download {
    fn fail(&mut self, problem: impl Into<String>) {
        self.state = DownloadState::Failed;
        self.problem = Some(problem.into());
    }

    fn is_running(&self) -> bool {
        self.state == DownloadState::InProgress
    }
}

/// How many downloads that have ended are listed.
const MAX_ENDED: usize = 50;

/// The downloads of a browser since it started, the oldest first.
#[derive(Clone, Debug, Serialize)]
pub struct DownloadList {
    /// Where complete files are put; `None` when the browser decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
    /// How many older ones are no longer listed.
    pub dropped: usize,
    pub downloads: Vec<Download>,
}

/// Where the files of a browser go.
#[derive(Clone)]
pub(crate) enum Place {
    /// Chrome writes them to `incoming`, which goes away with it, under the ids
    /// of the downloads. Complete ones move to `folder`, which is the chat's own.
    Chat { incoming: PathBuf, folder: PathBuf },
    /// Where this Chrome always puts them, because a person uses it too.
    Chrome,
    /// On the computer that this Chrome is leased with.
    Leased,
}

#[derive(Default)]
struct Log {
    items: Vec<Download>,
    dropped: usize,
    /// Where an agent wants complete files instead.
    wanted: Option<PathBuf>,
}

impl Log {
    fn begin(&mut self, event: &EventDownloadWillBegin) {
        self.items.push(Download {
            guid: event.guid.clone(),
            name: files::file_name(&event.suggested_filename),
            url: cut(&event.url, MAX_URL_CHARS),
            state: DownloadState::InProgress,
            path: None,
            received_bytes: 0,
            total_bytes: None,
            problem: None,
        });
        let ended = self.items.iter().filter(|item| !item.is_running()).count();
        if ended > MAX_ENDED {
            let oldest = self.items.iter().position(|item| !item.is_running());
            self.items.remove(oldest.expect("some have ended"));
            self.dropped += 1;
        }
    }

    fn running(&self) -> impl Iterator<Item = &Download> {
        let items = self.items.iter();
        items.filter(|item| item.is_running())
    }

    /// The download with this id, as long as it has not ended.
    fn open(&mut self, guid: &str) -> Option<&mut Download> {
        let mut items = self.items.iter_mut();
        items.find(|item| item.guid == guid && item.is_running())
    }

    /// Where complete files go; `None` when they stay where Chrome put them.
    fn folder(&self, place: &Place) -> Option<PathBuf> {
        self.wanted.clone().or_else(|| match place {
            Place::Chat { folder, .. } => Some(folder.clone()),
            Place::Chrome | Place::Leased => None,
        })
    }

    /// Whether what is running still fits into the room of the chat. A folder that
    /// an agent chose has no limit.
    fn fits(&self, place: &Place) -> bool {
        let (Place::Chat { folder, .. }, None) = (place, &self.wanted) else {
            return true;
        };
        let stored = files::size(folder);
        let running = self.running();
        let sizes = running.map(|item| item.received_bytes.max(item.total_bytes.unwrap_or(0)));
        stored.saturating_add(sizes.sum()) <= files::CHAT_LIMIT
    }
}

pub(crate) struct Downloads {
    log: Arc<watch::Sender<Log>>,
    place: Place,
    _task: Task,
}

impl Downloads {
    /// Have this browser put its downloads there and report them from now on.
    pub(crate) async fn start(chrome: &Arc<LaunchedChrome>, place: Place) -> Result<Self> {
        let browser = chrome.browser()?;
        let cdp = |error: chromiumoxide::error::CdpError| BrowserError::Cdp(error.to_string());
        let mut begun = browser
            .event_listener::<EventDownloadWillBegin>()
            .await
            .map_err(cdp)?;
        let mut progress = browser
            .event_listener::<EventDownloadProgress>()
            .await
            .map_err(cdp)?;
        let behavior = SetDownloadBehaviorParams::builder().events_enabled(true);
        let behavior = match &place {
            Place::Chat { incoming, .. } => behavior
                .behavior(SetDownloadBehaviorBehavior::AllowAndName)
                .download_path(incoming.to_string_lossy()),
            Place::Chrome | Place::Leased => {
                behavior.behavior(SetDownloadBehaviorBehavior::Default)
            }
        };
        let behavior = behavior.build().map_err(BrowserError::Cdp)?;
        browser.execute(behavior).await.map_err(cdp)?;

        let log = Arc::new(watch::Sender::new(Log::default()));
        let watcher = Watcher {
            chrome: Arc::downgrade(chrome),
            place: place.clone(),
            log: log.clone(),
        };
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    // The start of a download is always waiting before its progress is.
                    biased;
                    Some(event) = begun.next() => {
                        watcher.log.send_modify(|log| log.begin(&event));
                    }
                    Some(event) = progress.next() => watcher.progress(&event).await,
                    else => break,
                }
            }
        });
        Ok(Self {
            log,
            place,
            _task: Task(task),
        })
    }
}

struct Watcher {
    /// Weak, so that watching a browser never keeps it running.
    chrome: Weak<LaunchedChrome>,
    place: Place,
    log: Arc<watch::Sender<Log>>,
}

impl Watcher {
    fn update(&self, guid: &str, update: impl FnOnce(&mut Download)) {
        self.log.send_modify(|log| {
            if let Some(item) = log.open(guid) {
                update(item);
            }
        });
    }

    async fn progress(&self, event: &EventDownloadProgress) {
        let guid = &event.guid;
        self.update(guid, |item| {
            item.received_bytes = event.received_bytes as u64;
            item.total_bytes = Some(event.total_bytes as u64).filter(|total| *total > 0);
            if event.state == DownloadProgressState::Canceled {
                item.state = DownloadState::Canceled;
            }
        });
        if self.log.borrow().running().all(|item| item.guid != *guid) {
            return;
        }
        let fits = self.log.borrow().fits(&self.place);
        if !fits {
            self.update(guid, |item| {
                item.fail(format!(
                    "refused: a chat keeps at most {} MB of downloads; \
                     browser_enable_downloads with a `dir` puts files elsewhere",
                    files::CHAT_LIMIT / 1_000_000
                ))
            });
        }
        match event.state {
            DownloadProgressState::Completed => self.complete(event, fits).await,
            _ if !fits => self.cancel(guid).await,
            _ => {}
        }
    }

    async fn cancel(&self, guid: &str) {
        let Some(chrome) = self.chrome.upgrade() else {
            return;
        };
        if let Ok(browser) = chrome.browser() {
            if let Err(error) = browser.execute(CancelDownloadParams::new(guid)).await {
                tracing::debug!(%error, "could not cancel a download");
            }
        }
    }

    async fn complete(&self, event: &EventDownloadProgress, fits: bool) {
        let without_path = |problem: &str| {
            self.update(&event.guid, |item| {
                item.state = DownloadState::Completed;
                item.problem = Some(problem.into());
            });
        };
        let file = match &self.place {
            Place::Chat { incoming, .. } => incoming.join(&event.guid),
            Place::Chrome => match &event.file_path {
                Some(path) => PathBuf::from(path),
                None => return without_path("the browser did not say where it put the file"),
            },
            Place::Leased => return without_path("the file is on the leased computer, not here"),
        };
        let (folder, name) = {
            let log = self.log.borrow();
            let name = log.running().find(|item| item.guid == event.guid);
            let name = name.map(|item| item.name.clone());
            (log.folder(&self.place), name.unwrap_or_default())
        };
        let stored = tokio::task::spawn_blocking(move || match folder {
            _ if !fits => std::fs::remove_file(&file).map(|()| file),
            Some(folder) => files::store(&file, &folder, &name),
            None => Ok(file),
        });
        let stored = match stored.await {
            Ok(stored) => stored.map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        self.update(&event.guid, |item| match stored {
            Ok(path) => {
                item.state = DownloadState::Completed;
                item.path = Some(path);
            }
            Err(error) => item.fail(format!("the file could not be stored: {error}")),
        });
    }
}

impl BrowserHandle {
    /// Put the files that complete from now on into `dir`, or without one where
    /// they go by themselves. Returns that folder, if it is not the browser's
    /// own choice.
    pub async fn set_download_dir(&self, dir: Option<&Path>) -> Result<Option<PathBuf>> {
        let downloads = self.downloads.lock().await;
        let downloads = downloads.as_ref().ok_or(BrowserError::Closed)?;
        if let Some(dir) = dir {
            if matches!(downloads.place, Place::Leased) {
                return Err(BrowserError::DownloadDir(
                    "the files of a leased computer stay there".into(),
                ));
            }
            if !dir.is_absolute() {
                return Err(BrowserError::DownloadDir("it must be absolute".into()));
            }
            std::fs::create_dir_all(dir)
                .map_err(|error| BrowserError::DownloadDir(error.to_string()))?;
        }
        downloads
            .log
            .send_modify(|log| log.wanted = dir.map(Path::to_path_buf));
        let folder = downloads.log.borrow().folder(&downloads.place);
        Ok(folder)
    }

    /// The downloads of this browser. Waits up to `patience` for those that are
    /// still running.
    pub async fn download_list(&self, patience: Duration) -> Result<DownloadList> {
        let (mut log, place) = {
            let downloads = self.downloads.lock().await;
            let downloads = downloads.as_ref().ok_or(BrowserError::Closed)?;
            (downloads.log.subscribe(), downloads.place.clone())
        };
        let ended = log.wait_for(|log| log.running().next().is_none());
        if let Ok(Err(_)) = tokio::time::timeout(patience, ended).await {
            return Err(BrowserError::Closed);
        }
        let (folder, dropped, mut downloads) = {
            let log = log.borrow();
            (log.folder(&place), log.dropped, log.items.clone())
        };
        for item in &mut downloads {
            if let Some(path) = item.path.take_if(|path| !path.is_file()) {
                item.problem = Some(format!("it is no longer at {}", path.display()));
            }
        }
        Ok(DownloadList {
            folder,
            dropped,
            downloads,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn begin(log: &mut Log, guid: &str) {
        let event = json!({
            "frameId": "FRAME",
            "guid": guid,
            "url": "https://site.test/file",
            "suggestedFilename": format!("{guid}.csv"),
        });
        log.begin(&serde_json::from_value(event).unwrap());
    }

    fn progress(guid: &str, state: &str, bytes: u64) -> EventDownloadProgress {
        let event = json!({
            "guid": guid,
            "totalBytes": bytes,
            "receivedBytes": bytes,
            "state": state,
        });
        serde_json::from_value(event).unwrap()
    }

    #[test]
    fn a_chosen_folder_has_no_limit() {
        let place = Place::Chat {
            incoming: PathBuf::new(),
            folder: PathBuf::new(),
        };
        let mut log = Log::default();
        begin(&mut log, "large");
        assert!(log.fits(&place));
        log.items[0].total_bytes = Some(files::CHAT_LIMIT + 1);
        assert!(!log.fits(&place) && log.fits(&Place::Chrome));
        log.wanted = Some("/workspace".into());
        assert!(log.fits(&place));
    }

    #[test]
    fn the_oldest_downloads_that_ended_go_first_and_are_counted() {
        let mut log = Log::default();
        begin(&mut log, "running");
        for n in 0..MAX_ENDED + 3 {
            begin(&mut log, &n.to_string());
            log.items.last_mut().unwrap().state = DownloadState::Completed;
        }
        begin(&mut log, "last");
        let names: Vec<_> = log.items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!((log.dropped, names.len()), (3, MAX_ENDED + 2));
        assert_eq!(names[..2], ["running.csv", "3.csv"]);
        assert_eq!(names.last(), Some(&"last.csv"));
    }

    #[tokio::test]
    async fn a_complete_file_without_a_path_did_not_fail() {
        for place in [Place::Chrome, Place::Leased] {
            let watcher = Watcher {
                chrome: Weak::new(),
                place,
                log: Default::default(),
            };
            watcher.log.send_modify(|log| begin(log, "file"));
            watcher.progress(&progress("file", "completed", 4)).await;
            let log = watcher.log.borrow();
            assert_eq!(log.items[0].state, DownloadState::Completed);
            assert_eq!(log.items[0].path, None);
            assert!(log.items[0].problem.is_some());
        }
    }
}
