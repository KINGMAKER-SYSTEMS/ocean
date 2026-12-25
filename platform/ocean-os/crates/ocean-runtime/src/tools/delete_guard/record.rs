//! Reads back what the guard programs wrote into the record.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::program::{message, RecordLine, RecordResult};
use crate::jobs::Folder;

/// Refusals shown for one command.
const MAX_SHOWN: usize = 10;

/// Finds what was refused to the command of one bash call. A job keeps this in its
/// folder, because its command can outlive the daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Refusals {
    record: PathBuf,
    /// How long the record was before the command.
    from: u64,
    call: String,
}

impl Refusals {
    pub(super) fn from_now_on(record: &Path, call: &str) -> Self {
        Self {
            record: record.to_path_buf(),
            from: length(record),
            call: call.to_owned(),
        }
    }

    /// The line for each refusal so far. `group` is the process group of the command.
    pub(super) fn lines(&self, group: Option<u32>) -> Vec<String> {
        let is_its = |line: &RecordLine| match &line.call_id {
            Some(call) => *call == self.call,
            // The command cleaned its environment, as `sudo` does.
            None => {
                let its_group = line.process_group.and_then(|id| u32::try_from(id).ok());
                group.is_some() && its_group == group
            }
        };
        let mut offset = self.from;
        let refused = refusals_after(&self.record, &mut offset);
        let refused = refused.iter().filter(|line| is_its(line));
        let mut lines: Vec<_> = refused
            .map(|line| message(&line.program, &line.reason))
            .collect();
        if lines.len() > MAX_SHOWN {
            let more = lines.len() - MAX_SHOWN;
            lines.truncate(MAX_SHOWN);
            lines.push(format!("ocean: {more} more refusals are not shown"));
        }
        lines
    }
}

/// What the guard has refused to the command of a job.
pub(crate) fn refused_to(job: &Folder) -> Vec<String> {
    let refusals: Option<Refusals> = job.guard();
    refusals.map_or_else(Vec::new, |refusals| refusals.lines(job.group()))
}

/// Counts what the guard programs of one daemon refuse.
pub(super) struct Record {
    path: PathBuf,
    /// The name of this daemon's guard folder.
    pub(super) guard: String,
    offset: u64,
    pub(super) refusals: u64,
    pub(super) last_refusal: Option<String>,
}

impl Record {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            offset: length(&path),
            path,
            guard: String::new(),
            refusals: 0,
            last_refusal: None,
        }
    }

    pub(super) fn read_new(&mut self) {
        for line in refusals_after(&self.path, &mut self.offset) {
            if line.guard != self.guard {
                continue;
            }
            tracing::warn!(
                program = %line.program,
                protected = %line.protected,
                reason = %line.reason,
                session_id = line.session_id.as_deref().unwrap_or_default(),
                tool_call_id = line.tool_call_id.as_deref().unwrap_or_default(),
                "delete guard refused a command"
            );
            self.refusals += 1;
            self.last_refusal = Some(line.time);
        }
    }
}

fn length(record: &Path) -> u64 {
    std::fs::metadata(record).map_or(0, |meta| meta.len())
}

/// The refusals in the complete lines from `offset` on, which moves behind them.
fn refusals_after(record: &Path, offset: &mut u64) -> Vec<RecordLine> {
    let text = match text_after(record, offset) {
        Ok(text) => text,
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                tracing::warn!(%error, "delete guard record could not be read");
            }
            return Vec::new();
        }
    };
    text.split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<RecordLine>(line).ok())
        .filter(|line| line.result == RecordResult::Refused)
        .collect()
}

fn text_after(record: &Path, offset: &mut u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(record)?;
    let length = file.metadata()?.len();
    if length < *offset {
        *offset = 0; // Someone started the file again.
    }
    if length == *offset {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(*offset))?;
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    let complete = text.iter().rposition(|byte| *byte == b'\n');
    text.truncate(complete.map_or(0, |end| end + 1));
    *offset += text.len() as u64;
    Ok(text)
}
