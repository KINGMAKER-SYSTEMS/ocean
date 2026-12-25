//! The wall as rules for `sandbox-exec`. The last rule that fits decides, so the first
//! one allows everything.

use std::ffi::OsString;
use std::fmt::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use ocean_core::private_files::{PRIVATE_ENDINGS, PRIVATE_NAMES, PUBLIC_ENV_FILES};

use super::{Access, Mode, Network, Places, Wall, DOORS_IN_TEMP};

/// Longer than a busy computer needs to start a program.
const TRIAL_LIMIT: Duration = Duration::from_secs(20);

const WRITE: &str = "file-write*";
/// Not whether a file is there and how large it is, or listing the folder around a
/// private one would fail.
const READ: &str = "file-read-data file-read-xattr";

const DEVICES: &str = r#"(literal "/dev/null") (literal "/dev/zero") (literal "/dev/tty") (literal "/dev/ptmx") (literal "/dev/dtracehelper") (literal "/dev/autofs_nowait") (subpath "/dev/fd") (regex #"^/dev/ttys[0-9]+$")"#;

/// Certificates that programs need to know a server, in files that look like keys.
const CERTIFICATES: &str =
    r#"(regex #"/(cacert|cert|certs|ca-bundle|ca-certificates|roots)\.pem$")"#;

/// The keychain, for old programs and for new ones.
const KEYCHAIN: &str = r#"(global-name "com.apple.SecurityServer") (global-name "com.apple.securityd.xpc") (global-name "com.apple.secd")"#;

/// Programs that have something done outside the wall. The operations beside them do
/// the same without these programs.
const HELPERS: &str = r#"(literal "/bin/launchctl") (literal "/usr/bin/at") (literal "/usr/bin/batch") (literal "/usr/bin/crontab") (literal "/usr/bin/open") (literal "/usr/bin/osascript")"#;
const REQUESTS: &str = "appleevent-send job-creation lsopen user-preference-write";

/// What finds the addresses of names, and the log.
const SYSTEM_SOCKETS: &str =
    r#"(literal "/private/var/run/mDNSResponder") (literal "/private/var/run/syslog")"#;

/// Programs that macOS does not start inside a sandbox, or that build one of their own,
/// which fails inside another: those with the rights of another user or group,
/// `sandbox-exec`, which Swift and Bazel use, browsers and other apps. An app refuses
/// what `osascript` asks it from inside a sandbox.
const OWN_SANDBOX: &str = r##"(file-mode #o4000) (file-mode #o2000) (literal "/usr/bin/osascript") (literal "/usr/bin/sandbox-exec") (regex #"\.app/Contents/MacOS/") (regex #"/(chrome-)?headless[-_]shell$")"##;
/// Every program in Python is in an app.
const PYTHON: &str = r#"(regex #"/Python\.app/Contents/MacOS/")"#;

pub(super) fn sandbox(wall: &Wall) -> Vec<OsString> {
    let rules = Rules::of(wall, &Places::of(wall));
    vec![
        "/usr/bin/sandbox-exec".into(),
        "-p".into(),
        rules.into(),
        "--".into(),
    ]
}

/// Recording must never be why a command fails, so a program that does nothing tries
/// the rules first. It fails in an Ocean that is itself in a sandbox.
pub(super) fn can_record(wall: &Wall) -> bool {
    static RECORDS: OnceLock<bool> = OnceLock::new();
    *RECORDS.get_or_init(|| {
        let trial = Wall {
            mode: Mode::Record,
            ..wall.clone()
        };
        let sandbox = sandbox(&trial);
        let mut trial = Command::new(&sandbox[0]);
        trial.args(&sandbox[1..]).arg("/usr/bin/true");
        trial.stdin(Stdio::null()).stdout(Stdio::null());
        let Ok(mut trial) = trial.stderr(Stdio::null()).spawn() else {
            return false;
        };
        let begin = Instant::now();
        loop {
            match trial.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if begin.elapsed() < TRIAL_LIMIT => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                _ => {
                    let _ = trial.kill();
                    let _ = trial.wait();
                    return false;
                }
            }
        }
    })
}

/// The folder for the temporary files of this user, and the one beside it for caches of
/// the system's own libraries.
pub(super) fn temporary_folders() -> Vec<PathBuf> {
    let own = std::env::temp_dir();
    let mut folders = vec!["/tmp".into(), "/var/tmp".into()];
    if own.ends_with("T") {
        folders.push(own.with_file_name("C"));
    }
    folders.push(own);
    folders
}

struct Rules {
    text: String,
    mode: Mode,
    /// The words that the log shows with what this wall forbids.
    message: String,
}

impl Rules {
    fn of(wall: &Wall, places: &Places) -> String {
        let mut rules = Self {
            text: "(version 1)\n(allow default)\n".into(),
            mode: wall.mode,
            message: quoted(&format!("ocean-wall {}", wall.tag)),
        };
        rules.files(places);
        rules.requests();
        rules.network(wall, places);
        if wall.mode == Mode::Record {
            rules.own_sandboxes();
        }
        rules.text
    }

    /// Forbid `what`, or only record it. Without `which` that is all of it.
    fn forbid(&mut self, what: &str, which: &str) {
        let (verdict, report) = match self.mode {
            Mode::Record => ("allow", "(with report) "),
            Mode::Block => ("deny", ""),
        };
        let _ = writeln!(
            self.text,
            "({verdict} {what} {report}(with message {}) {which})",
            self.message
        );
    }

    /// Allow `which` again.
    fn allow(&mut self, what: &str, which: &str) {
        // Without any it would be everything.
        if !which.is_empty() {
            let _ = writeln!(self.text, "(allow {what} {which})");
        }
    }

    fn files(&mut self, places: &Places) {
        let writable = below(&places.writable);
        self.forbid(WRITE, "");
        self.allow(WRITE, &format!("{writable} {DEVICES}"));

        let (home, names) = (below([&places.home]), private_names());
        self.forbid(
            READ,
            &format!("(require-all {home} (regex #\"/({names})$\"))"),
        );
        let public = any_case_of(PUBLIC_ENV_FILES);
        self.allow(
            READ,
            &format!("{writable} {CERTIFICATES} (regex #\"/({public})$\")"),
        );

        let everything = format!("{READ} {WRITE}");
        for (place, access) in &places.private {
            let place = below([place]);
            match access {
                Access::None => self.forbid(&everything, &place),
                Access::Read => self.allow(READ, &place),
                Access::Write => self.allow(&everything, &place),
            }
        }

        let git = &places.git;
        // Moving a folder away counts as removing it.
        self.forbid_some("file-write-unlink", &at(&places.held));
        self.forbid_some(WRITE, &at(&git.fixed));
        self.forbid_some(WRITE, &below(&git.closed));
        self.allow(WRITE, &below(&git.state));
        self.forbid_some(WRITE, &below(&git.closed_in_state));
    }

    fn forbid_some(&mut self, what: &str, which: &str) {
        if !which.is_empty() {
            self.forbid(what, which);
        }
    }

    /// What asks a program outside the wall to do something.
    fn requests(&mut self) {
        self.forbid("mach-lookup", KEYCHAIN);
        self.forbid(REQUESTS, "");
        self.forbid("process-exec*", HELPERS);
        self.forbid("signal", "");
        self.allow("signal", "(target same-sandbox)");
    }

    fn network(&mut self, wall: &Wall, places: &Places) {
        const CONNECT: &str = "network-outbound";
        match wall.network {
            Network::Open => {}
            Network::Local => {
                self.forbid(CONNECT, r#"(remote ip "*:*")"#);
                self.allow(CONNECT, r#"(remote ip "localhost:*")"#);
            }
            Network::None => self.forbid("network*", ""),
        }
        // A server behind such a socket runs outside, but for those that the program
        // started itself, in its project or a temporary folder.
        let socket = |which: &str| format!("(remote unix-socket (require-any {which}))");
        self.forbid(CONNECT, "(remote unix-socket)");
        self.allow(CONNECT, &socket(&below(&places.writable)));
        if wall.network == Network::Open {
            self.allow(CONNECT, &socket(SYSTEM_SOCKETS));
        }
        let doors = DOORS_IN_TEMP.join("|").replace('.', r"\.");
        for temp in &places.temp {
            let temp = below([temp]);
            let doors = format!("(require-all {temp} (regex #\"/({doors})\"))");
            self.forbid(CONNECT, &format!("(remote unix-socket {doors})"));
        }
        for port in &wall.closed_ports {
            self.forbid(CONNECT, &format!("(remote ip \"*:{port}\")"));
        }
    }

    /// Recording keeps no program from starting, so these run outside the wall. The
    /// report shows them, because a wall that blocks does not start them.
    fn own_sandboxes(&mut self) {
        self.forbid("process-exec* (with no-sandbox)", OWN_SANDBOX);
        self.allow("process-exec*", PYTHON);
    }
}

/// The names of private files, for a rule.
fn private_names() -> String {
    let some = "[^/]+";
    let (names, endings) = (any_case_of(PRIVATE_NAMES), any_case_of(PRIVATE_ENDINGS));
    format!("{names}|{}{some}|{some}({endings})", any_case(".env."))
}

fn any_case_of(names: &[&str]) -> String {
    let names: Vec<String> = names.iter().map(|name| any_case(name)).collect();
    names.join("|")
}

/// Upper and lower case mean the same file on most disks.
fn any_case(name: &str) -> String {
    let letter = |letter: char| match letter {
        'a'..='z' => format!("[{letter}{}]", letter.to_ascii_uppercase()),
        '.' => r"\.".to_owned(),
        _ => letter.to_string(),
    };
    name.chars().map(letter).collect()
}

/// Everything in these folders, and the folders themselves.
fn below<'p>(folders: impl IntoIterator<Item = &'p PathBuf>) -> String {
    filters("subpath", folders)
}

fn at<'p>(places: impl IntoIterator<Item = &'p PathBuf>) -> String {
    filters("literal", places)
}

fn filters<'p>(kind: &str, places: impl IntoIterator<Item = &'p PathBuf>) -> String {
    let filter = |place: &PathBuf| format!("({kind} {})", quoted(&place.to_string_lossy()));
    let filters: Vec<String> = places.into_iter().map(filter).collect();
    filters.join(" ")
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', r"\\").replace('"', "\\\""))
}
