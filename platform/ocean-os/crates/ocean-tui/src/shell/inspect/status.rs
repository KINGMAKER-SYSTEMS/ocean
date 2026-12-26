//! `/status`: what the daemon says is wrong, and what takes up the disk.

use ocean_cli::disk_size as size;
use serde::Deserialize;

use super::{bold, colored, theme, Page};

/// The answer of `GET /v1/status`, which names no path.
#[derive(Debug, Deserialize)]
pub struct DaemonStatus {
    all_right: bool,
    rev: String,
    /// What is wrong with the daemon itself, as codes.
    #[serde(default)]
    problems: Vec<String>,
    /// A sentence for each problem. An older daemon has none.
    #[serde(default)]
    messages: Vec<String>,
    /// `None` until the daemon has looked at the disk for the first time.
    storage: Option<Storage>,
}

#[derive(Debug, Deserialize)]
struct Storage {
    limit_bytes: Option<u64>,
    limited_bytes: u64,
    free_bytes: Option<u64>,
    /// The largest first.
    parts: Vec<Space>,
}

#[derive(Debug, Deserialize)]
struct Space {
    what: String,
    deleted_by: String,
    bytes: u64,
}

impl Page {
    pub(super) fn status(&mut self, status: &DaemonStatus) {
        if status.all_right {
            self.say("Everything is all right.", theme::FG);
        }
        for message in &status.messages {
            self.say(message, theme::YELLOW);
        }
        if !status.all_right && status.messages.is_empty() {
            let mut line = "Something is wrong".to_owned();
            if !status.problems.is_empty() {
                line += &format!(" ({})", status.problems.join(", "));
            }
            line += ". This daemon is too old to say more; update and restart it.";
            self.say(&line, theme::YELLOW);
        }
        self.say(&format!("Ocean {}", status.rev), theme::COMMENT);
        self.blank();
        let Some(storage) = &status.storage else {
            let not_yet = "Ocean has not looked at the disk yet.";
            return self.say(not_yet, theme::COMMENT);
        };
        let taken = storage.parts.iter().map(|part| part.bytes).sum();
        let mut line = vec![bold(&format!("{} on the disk", size(taken)))];
        if let Some(free) = storage.free_bytes {
            line.push(colored(&format!("  {} free", size(free)), theme::COMMENT));
        }
        self.hang(Vec::new(), line);
        for part in storage.parts.iter().filter(|part| part.bytes > 0) {
            let head = colored(&format!("{:>9}  ", size(part.bytes)), theme::FG);
            let text = vec![
                colored(&part.what, theme::FG),
                colored(&format!("  deleted by {}", part.deleted_by), theme::COMMENT),
            ];
            self.hang(vec![head], text);
        }
        if let Some(limit) = storage.limit_bytes {
            let (used, limit) = (size(storage.limited_bytes), size(limit));
            let line = format!("What Ocean deletes by itself takes {used} of at most {limit}.");
            self.blank();
            self.say(&line, theme::COMMENT);
        }
    }
}
