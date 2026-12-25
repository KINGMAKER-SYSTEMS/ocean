//! What `read` shows of a file that is no plain text: a PDF, a notebook or a zip
//! file, and one file inside of a zip file.
//!
//! Such a file can come from anybody, and the code that takes it apart is large. So
//! that never happens in this process: [`reader`] does it in a child, which gets the
//! open file and nothing else, and is stopped at its [`Limits`].

use std::ffi::OsString;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use ocean_spawn::{command, Group, Purpose};
use tokio::io::AsyncReadExt;
use tokio::time::timeout;

use crate::jobs::Runner;

mod formats;
mod reader;

/// The largest file that is taken apart, and the most text that comes out.
const MAX_IN: usize = 20 * 1024 * 1024;
const MAX_OUT: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
struct Limits {
    /// In bytes.
    memory: u64,
    time: Duration,
}

const LIMITS: Limits = Limits {
    memory: 512 * 1024 * 1024,
    time: Duration::from_secs(10),
};

/// How much longer than its time a child may take, which ends by itself.
const GRACE: Duration = Duration::from_secs(2);

/// The program that takes documents apart, once [`run_if_reader`] was called.
static READER: OnceLock<Runner> = OnceLock::new();

/// Take one document apart and end the process, if that is what this program was
/// started for. Otherwise this process starts itself for that from now on. Call it
/// before anything else, above all before there are other threads.
pub fn run_if_reader(arguments: impl IntoIterator<Item = OsString>) {
    reader::run(arguments);
    if let Ok(program) = Runner::this_program() {
        let _ = READER.set(program);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Pdf,
    Notebook,
    Zip,
}

impl Format {
    const ALL: [Self; 3] = [Self::Pdf, Self::Notebook, Self::Zip];

    /// How the child is told.
    fn name(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Notebook => "notebook",
            Self::Zip => "zip",
        }
    }

    /// By how the file begins, because many formats are zip files with a name of
    /// their own. A notebook begins like any JSON.
    fn of(path: &Path, start: &[u8]) -> Option<Self> {
        if start.starts_with(b"%PDF-") {
            Some(Self::Pdf)
        } else if start.starts_with(b"PK\x03\x04") || start.starts_with(b"PK\x05\x06") {
            Some(Self::Zip)
        } else {
            let is_notebook = path.extension().is_some_and(|end| end == "ipynb");
            is_notebook.then_some(Self::Notebook)
        }
    }
}

struct Document {
    file: File,
    format: Format,
    /// The name of a file inside of a zip file.
    entry: Option<String>,
}

/// The text of the document at `path`, or of the one in the zip file that `path`
/// leads into. `None` for everything that can be read as it is, which includes a
/// notebook that is broken.
pub(crate) async fn text_of(path: &Path) -> Result<Option<String>, String> {
    let path = path.to_owned();
    let found = tokio::task::spawn_blocking(move || find(&path)).await;
    let Some(document) = found.ok().flatten() else {
        return Ok(None);
    };
    let format = document.format;
    let text = match READER.get() {
        Some(reader) => take_apart(reader, LIMITS, document).await,
        None => Err("this program opens no PDF or zip files".into()),
    };
    match text {
        Err(_) if format == Format::Notebook => Ok(None),
        text => text.map(Some),
    }
}

fn find(path: &Path) -> Option<Document> {
    let (path, entry) = match path.metadata() {
        Ok(_) => (path, None),
        Err(error) if error.kind() == ErrorKind::NotADirectory => {
            let archive = path.ancestors().find(|path| path.is_file())?;
            let entry = path.to_str()?.get(archive.to_str()?.len()..)?;
            (archive, Some(entry.trim_start_matches('/').to_owned()))
        }
        Err(_) => return None,
    };
    // Opening something else, such as a pipe, could wait for a long time.
    if !path.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut start = Vec::new();
    file.by_ref().take(5).read_to_end(&mut start).ok()?;
    let format = Format::of(path, &start)?;
    if entry.is_some() && format != Format::Zip {
        return None;
    }
    file.rewind().ok()?;
    Some(Document {
        file,
        format,
        entry,
    })
}

async fn take_apart(
    program: &Runner,
    limits: Limits,
    document: Document,
) -> Result<String, String> {
    let mut child = command(&program.program, Purpose::Reader);
    child
        .args(&program.arguments)
        .args([reader::ROLE, document.format.name()])
        .arg(limits.memory.to_string())
        .arg(limits.time.as_millis().to_string())
        .args(document.entry)
        .env_clear()
        .current_dir("/")
        .stdin(document.file)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let (mut child, mut group) =
        Group::start(&mut child.into()).map_err(|error| format!("cannot open it: {error}"))?;
    let mut said = Vec::new();
    let end = timeout(limits.time + GRACE, async {
        if let Some(output) = child.stderr.take() {
            output
                .take(2 * MAX_OUT as u64)
                .read_to_end(&mut said)
                .await?;
        }
        child.wait().await
    });
    let end = end.await.ok().and_then(Result::ok);
    if end.is_some() {
        group.disarm();
    }
    // The end of a child can come in the middle of a character.
    let said = String::from_utf8_lossy(&said).into_owned();
    let why = match end.map(|end: ExitStatus| end.code()) {
        Some(Some(0)) => return Ok(said),
        Some(Some(reader::REFUSED)) => return Err(said),
        Some(Some(reader::TOO_LARGE)) => {
            let megabytes = limits.memory / 1024 / 1024;
            format!("it takes more than {megabytes} MB of memory to open")
        }
        Some(Some(reader::TOO_SLOW)) | None => {
            let seconds = limits.time.as_secs();
            format!("it takes longer than {seconds} seconds to open")
        }
        Some(_) => "it is broken, or uses something that Ocean cannot read".into(),
    };
    if said.is_empty() {
        return Err(why);
    }
    Ok(format!("{said}\n[the rest is missing: {why}]\n"))
}

#[cfg(test)]
mod tests;
