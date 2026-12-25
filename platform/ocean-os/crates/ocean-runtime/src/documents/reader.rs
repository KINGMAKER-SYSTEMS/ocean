//! The child that takes one document apart: Ocean's own program in another role. It
//! reads the document from its input and gives the text to its error output, because
//! code that only expects to be a command line program prints to the other one.

use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use super::{formats, Format, Limits, MAX_IN, MAX_OUT};
use crate::jobs::text::start;

/// The first argument of a reader. The format, the most memory in bytes, the most
/// time in milliseconds and maybe the name of an entry follow.
pub(super) const ROLE: &str = "--read-document";

/// The exit codes of a reader that did not come to the end. The text of a refused
/// document is the reason.
pub(super) const REFUSED: i32 = 70;
pub(super) const TOO_LARGE: i32 = 71;
pub(super) const TOO_SLOW: i32 = 72;

const LOOK_EVERY: Duration = Duration::from_millis(10);

pub(super) fn run(arguments: impl IntoIterator<Item = OsString>) {
    let mut arguments = arguments.into_iter();
    if arguments.next().as_deref() != Some(ROLE.as_ref()) {
        return;
    }
    let mut next = || arguments.next()?.into_string().ok();
    let format = next().and_then(|name| Format::ALL.into_iter().find(|f| f.name() == name));
    let memory = next().and_then(|bytes| bytes.parse().ok());
    let time = next().and_then(|time| time.parse().ok().map(Duration::from_millis));
    let (Some(format), Some(memory), Some(time)) = (format, memory, time) else {
        std::process::exit(64);
    };
    let Ok(mut out) = Out::new() else {
        std::process::exit(74);
    };
    let entry = next();
    let refused = keep_to(Limits { memory, time })
        .map_err(|error| format!("Ocean cannot limit what opening it takes: {error}"))
        .and_then(|()| input())
        .and_then(|document| formats::read(format, &document, entry.as_deref(), &mut out));
    std::process::exit(match refused {
        Ok(()) => 0,
        Err(why) => {
            out.add(&why);
            REFUSED
        }
    });
}

fn input() -> Result<Vec<u8>, String> {
    let mut document = Vec::new();
    let mut input = std::io::stdin().lock().take(MAX_IN as u64 + 1);
    let read = input.read_to_end(&mut document);
    read.map_err(|error| error.to_string())?;
    if document.len() > MAX_IN {
        let megabytes = MAX_IN / 1024 / 1024;
        return Err(format!("it is larger than {megabytes} MB"));
    }
    Ok(document)
}

/// The way back to Ocean, for at most [`MAX_OUT`] bytes of text.
pub(super) struct Out {
    file: File,
    left: usize,
}

impl Out {
    /// Take the error output for this alone.
    fn new() -> std::io::Result<Self> {
        let file = std::io::stderr().as_fd().try_clone_to_owned()?;
        // SAFETY: this call only takes numbers. The output leads nowhere, and from
        // now on the error output does too.
        if unsafe { libc::dup2(libc::STDOUT_FILENO, libc::STDERR_FILENO) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            file: file.into(),
            left: MAX_OUT,
        })
    }

    /// Returns whether there is room for more.
    pub(super) fn add(&mut self, text: &str) -> bool {
        let fits = start(text, self.left);
        self.left -= fits.len();
        let mut said = self.file.write_all(fits.as_bytes());
        if fits.len() < text.len() {
            self.left = 0;
            let megabytes = MAX_OUT / 1024 / 1024;
            let note = format!("\n[the rest is not shown: it is more than {megabytes} MB]\n");
            said = said.and_then(|()| self.file.write_all(note.as_bytes()));
        }
        said.is_ok() && self.left > 0
    }
}

/// Let this process open no files and connections and start no programs, and end it
/// when it needs more than `limits`.
pub(super) fn keep_to(limits: Limits) -> std::io::Result<()> {
    let begin = Instant::now();
    let memory = Memory::open()?;
    std::thread::Builder::new().spawn(move || loop {
        let code = if memory.used().is_none_or(|used| used > limits.memory) {
            TOO_LARGE
        } else if begin.elapsed() > limits.time {
            TOO_SLOW
        } else {
            std::thread::sleep(LOOK_EVERY);
            continue;
        };
        // SAFETY: this call only takes a number. Unlike `exit` it runs nothing
        // else, which could wait for the thread that is at work.
        unsafe { libc::_exit(code) }
    })?;
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both calls only read `none`.
    let is_set = unsafe {
        libc::setrlimit(libc::RLIMIT_NOFILE, &none) == 0
            && libc::setrlimit(libc::RLIMIT_NPROC, &none) == 0
    };
    match is_set {
        true => Ok(()),
        false => Err(std::io::Error::last_os_error()),
    }
}

/// How much memory this process uses. No limit of the system does: macOS ignores
/// it, and the largest use so far includes that of the process that started this one.
struct Memory {
    #[cfg(target_os = "linux")]
    pages: File,
}

#[cfg(target_os = "linux")]
impl Memory {
    fn open() -> std::io::Result<Self> {
        let pages = File::open("/proc/self/statm")?;
        Ok(Self { pages })
    }

    fn used(&self) -> Option<u64> {
        use std::os::unix::fs::FileExt;
        let mut text = [0; 128];
        let read = self.pages.read_at(&mut text, 0).ok()?;
        let resident = std::str::from_utf8(&text[..read]).ok()?.split(' ').nth(1)?;
        // SAFETY: this call only takes a number.
        let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        Some(resident.parse::<u64>().ok()? * page)
    }
}

#[cfg(target_os = "macos")]
impl Memory {
    fn open() -> std::io::Result<Self> {
        Ok(Self {})
    }

    fn used(&self) -> Option<u64> {
        let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
        // SAFETY: for this kind, the system writes this type, and it is only used
        // when that worked.
        unsafe {
            let this = libc::getpid();
            let to = usage.as_mut_ptr().cast();
            let asked = libc::proc_pid_rusage(this, libc::RUSAGE_INFO_V0, to);
            (asked == 0).then(|| usage.assume_init().ri_phys_footprint)
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl Memory {
    fn open() -> std::io::Result<Self> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn used(&self) -> Option<u64> {
        None
    }
}
