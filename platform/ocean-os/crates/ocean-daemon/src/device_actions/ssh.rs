//! OpenSSH transport for device actions.
//!
//! ssh logs in with the device's own key or not at all, and only to a machine
//! that proves it holds the agreed host key. Every remote word is quoted, so
//! the device's shell reads the argv as data. What ssh and the device print on
//! stderr goes to the daemon log and nowhere else.

use std::{
    collections::BTreeMap,
    path::Path,
    process::{ExitStatus, Stdio},
    sync::{Mutex, MutexGuard},
    time::{Duration, SystemTime},
};

use tokio::{
    io::{AsyncRead, AsyncReadExt as _},
    process::{Child, ChildStderr, ChildStdout, Command},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use super::{
    execution::Outcome,
    registry::{is_ssh_path, Device},
};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_STREAM_BYTES: usize = 64 * 1024;
/// How long a device that passed `check_limits` is not checked again.
const LIMITS_HOLD: Duration = Duration::from_secs(24 * 60 * 60);

/// ssh prints `Authenticated to <host> (…) using "<method>".` on stderr after
/// the login and before it sends the command.
const LOGIN_LINE: &str = "Authenticated to ";

/// The options every device gets. `-F none` keeps the personal ssh settings
/// out; these keep out every other key, password, agent and open connection.
const OPTIONS: [&str; 17] = [
    "BatchMode=yes",
    "PubkeyAuthentication=yes",
    "PasswordAuthentication=no",
    "KbdInteractiveAuthentication=no",
    "GSSAPIAuthentication=no",
    "HostbasedAuthentication=no",
    "IdentitiesOnly=yes",
    "IdentityAgent=none",
    "ControlMaster=no",
    "ControlPath=none",
    "ControlPersist=no",
    "ForwardAgent=no",
    "StrictHostKeyChecking=yes",
    "GlobalKnownHostsFile=/dev/null",
    "UpdateHostKeys=no",
    "ConnectTimeout=10",
    "LogLevel=VERBOSE",
];

/// Devices that passed `check_limits`, as they were then, and when that was by
/// the wall clock, which goes on while the computer sleeps.
fn limited() -> MutexGuard<'static, BTreeMap<String, (Device, SystemTime)>> {
    static LIMITED: Mutex<BTreeMap<String, (Device, SystemTime)>> = Mutex::new(BTreeMap::new());
    LIMITED.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// The way to one device. An `Err` from it means that nothing ran there.
pub(super) struct Ssh<'a> {
    pub(super) program: &'a Path,
    pub(super) state_dir: &'a Path,
    pub(super) device: &'a Device,
    pub(super) cancellation: &'a CancellationToken,
}

impl Ssh<'_> {
    /// Find out whether the device holds Ocean's key to the agreed actions, by
    /// asking for something else. An account without that limit would run it,
    /// and some networks answer port 22 themselves, log Ocean in without the
    /// key and skip the key's limits. Only a clear refusal passes.
    pub(super) async fn check_limits(&self) -> Result<(), Outcome> {
        let passed = limited().get(&self.device.id).is_some_and(|(device, at)| {
            device == self.device && at.elapsed().is_ok_and(|age| age < LIMITS_HOLD)
        });
        if passed {
            return Ok(());
        }
        let digits = uuid::Uuid::new_v4().simple().to_string();
        let session = self.connect(&format!("echo {digits}")).await?;
        if self.cancellation.is_cancelled() {
            return Err(Outcome::Refused("interrupted"));
        }
        let (stdout, stderr) = (session.stdout.text(), session.stderr.text());
        // A start-up file may print something first. A gate may repeat the
        // command it refuses.
        let echoed = stdout.lines().any(|line| {
            let line = line.trim_end();
            line.ends_with(&digits) && !line.contains("echo")
        });
        let logins: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains(LOGIN_LINE))
            .collect();
        let by_key = !logins.is_empty()
            && logins
                .iter()
                .all(|line| line.trim_end().ends_with(r#"using "publickey"."#));
        let answered = session.exit_code.is_some() && !session.stdout.cut && !session.stderr.cut;
        if !answered || !by_key || echoed {
            return Err(Outcome::Refused("machine_not_limited"));
        }
        let device = self.device.clone();
        limited().insert(device.id.clone(), (device, SystemTime::now()));
        Ok(())
    }

    /// Run a validated argv and give its exit code and stdout. Without an exit
    /// code, nobody can say whether the device ran it.
    pub(super) async fn run(&self, argv: &[String]) -> Result<(Option<i32>, Vec<u8>), Outcome> {
        let words: Vec<_> = argv.iter().map(|word| quote_remote_word(word)).collect();
        let session = self.connect(&words.join(" ")).await?;
        Ok((session.exit_code, session.stdout.kept))
    }

    async fn connect(&self, command: &str) -> Result<Session, Outcome> {
        let device = &self.device.id;
        check_key(Path::new(&self.device.identity_file)).map_err(Outcome::Refused)?;
        let known_hosts = write_known_hosts(self.state_dir, self.device).map_err(|error| {
            tracing::warn!(%device, %error, "the device's known-hosts file cannot be written");
            Outcome::Refused("known_hosts_unusable")
        })?;
        if self.cancellation.is_cancelled() {
            return Err(Outcome::Refused("interrupted"));
        }
        let mut ssh = Command::new(self.program);
        ssh.env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .args(["-F", "none"])
            .args(OPTIONS.iter().flat_map(|option| ["-o", option]));
        for option in [
            format!("HostName={}", self.device.host),
            format!("User={}", self.device.user),
            format!("Port={}", self.device.port),
            format!("HostKeyAlias={device}"),
            format!("UserKnownHostsFile=\"{known_hosts}\""),
            format!("IdentityFile=\"{}\"", self.device.identity_file),
        ] {
            ssh.args(["-o", &option]);
        }
        ssh.args(["--", device, command]);
        let mut session = Session::start(ssh).map_err(|error| {
            tracing::warn!(%device, %error, "ssh cannot be started");
            Outcome::Refused("ssh_not_started")
        })?;
        let mut status = tokio::select! {
            () = self.cancellation.cancelled() => None,
            ended = timeout(COMMAND_TIMEOUT, session.follow()) => ended.ok().flatten(),
        };
        if status.is_none() {
            // Read on: the login line decides whether anything can have run.
            let _ = session.child.start_kill();
            status = timeout(CLEANUP_TIMEOUT, session.follow())
                .await
                .ok()
                .flatten();
        }
        session.exit_code = status
            .and_then(|status| status.code())
            .filter(|code| *code != 255);
        let stderr = session.stderr.text();
        tracing::info!(%device, exit_code = ?session.exit_code, ?stderr, "ssh to a device ended");
        // "Nothing ran" needs all that ssh said, and no login in it.
        let heard_all = status.is_some() && !session.stderr.cut;
        if session.exit_code.is_some() || !heard_all || stderr.contains(LOGIN_LINE) {
            return Ok(session);
        }
        Err(if self.cancellation.is_cancelled() {
            Outcome::Refused("interrupted")
        } else if stderr.contains("Host key verification failed") {
            Outcome::CouldNotConnect("wrong_host_key")
        } else if stderr.contains("Permission denied (") {
            Outcome::CouldNotConnect("key_refused")
        } else {
            Outcome::CouldNotConnect("unreachable")
        })
    }
}

/// One run of ssh.
struct Session {
    child: Child,
    stdout: Stream<ChildStdout>,
    stderr: Stream<ChildStderr>,
    /// The remote command's exit code. `None` if ssh was stopped or failed,
    /// which it reports as 255.
    exit_code: Option<i32>,
}

impl Session {
    fn start(mut ssh: Command) -> std::io::Result<Self> {
        let mut child = ssh
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self {
            stdout: Stream::new(child.stdout.take().expect("stdout is piped")),
            stderr: Stream::new(child.stderr.take().expect("stderr is piped")),
            child,
            exit_code: None,
        })
    }

    /// Follow ssh to its end. What was read stays when the caller stops waiting.
    async fn follow(&mut self) -> Option<ExitStatus> {
        let (status, (), ()) =
            tokio::join!(self.child.wait(), self.stdout.fill(), self.stderr.fill());
        status.ok()
    }
}

/// The start of what ssh prints on one pipe. The rest is read and dropped, so
/// that ssh never waits on a full pipe.
struct Stream<R> {
    pipe: R,
    kept: Vec<u8>,
    cut: bool,
}

impl<R: AsyncRead + Unpin> Stream<R> {
    fn new(pipe: R) -> Self {
        Self {
            pipe,
            kept: Vec::new(),
            cut: false,
        }
    }

    async fn fill(&mut self) {
        let mut buffer = vec![0; 8192];
        while let Ok(count @ 1..) = self.pipe.read(&mut buffer).await {
            let fits = count.min(MAX_STREAM_BYTES - self.kept.len());
            self.kept.extend_from_slice(&buffer[..fits]);
            self.cut |= fits < count;
        }
    }

    fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.kept)
    }
}

/// ssh would silently skip a key that is missing or open to others, and then
/// say that the machine refused it.
#[cfg(unix)]
fn check_key(path: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt as _;
    let key = std::fs::symlink_metadata(path).map_err(|_| "key_missing")?;
    if !key.is_file() {
        return Err("key_not_a_file");
    }
    // SAFETY: geteuid has no preconditions.
    if key.uid() != unsafe { libc::geteuid() } {
        return Err("key_not_yours");
    }
    if key.mode() & 0o077 != 0 {
        return Err("key_open_to_others");
    }
    Ok(())
}

/// Ocean cannot tell here who else can read the key.
#[cfg(not(unix))]
fn check_key(_path: &Path) -> Result<(), &'static str> {
    Err("devices_need_unix")
}

/// Write the device's host key as the only one ssh may accept, and give the
/// path of that file.
fn write_known_hosts(state_dir: &Path, device: &Device) -> std::io::Result<String> {
    use std::io::Write as _;
    let folder = state_dir.join("devices/known_hosts");
    let path = folder.join(&device.id);
    let path = path
        .to_str()
        .filter(|path| is_ssh_path(path))
        .ok_or_else(|| {
            std::io::Error::other("ssh cannot take the state folder's path as written")
        })?;
    let mut private_folder = std::fs::DirBuilder::new();
    let mut private_file = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        private_folder.mode(0o700);
        private_file.mode(0o600);
    }
    private_folder.recursive(true).create(&folder)?;
    // Two sessions may write at once, so each has a temporary file of its own.
    let temporary = folder.join(format!(
        "{}.{}.tmp",
        device.id,
        uuid::Uuid::new_v4().simple()
    ));
    let written = private_file
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| writeln!(file, "{} {}", device.id, device.host_key))
        .and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written.map(|()| path.to_string())
}

/// OpenSSH joins remote command arguments with spaces before sending them.
/// Single-quoting each word makes the remote shell parse the original argv.
fn quote_remote_word(word: &str) -> String {
    let mut quoted = String::with_capacity(word.len() + 2);
    quoted.push('\'');
    for ch in word.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// A script in place of ssh. No test contacts a machine.
#[cfg(all(test, unix))]
pub(super) mod fake {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    pub(crate) struct FakeSsh(tempfile::TempDir);

    impl FakeSsh {
        /// `script` finds the remote command in `$command`, and in `$login`
        /// the line that ssh prints after it logged in with a key.
        pub(crate) fn new(script: &str) -> Self {
            let fake = Self(tempfile::tempdir().unwrap());
            let script = format!(
                r#"#!/bin/sh
                folder="${{0%/*}}"
                login='Authenticated to box ([192.0.2.1]:22) using "publickey".'
                printf '%s\n' "$@" > "$folder/args"
                for command; do :; done
                printf '%s\n' "$command" >> "$folder/commands"
                {script}"#
            );
            // A child process writes the script. If this process did, a test
            // forking at that moment could hold it open and make its exec fail
            // with ETXTBSY.
            let written = std::process::Command::new("/bin/sh")
                .args(["-c", r#"printf '%s' "$1" > "$0" && chmod 700 "$0""#])
                .arg(fake.program())
                .arg(script)
                .status()
                .unwrap();
            assert!(written.success());
            std::fs::write(fake.key(), "").unwrap();
            std::fs::set_permissions(fake.key(), std::fs::Permissions::from_mode(0o600)).unwrap();
            fake
        }

        /// A device that is limited to a gate, and what it does for an action.
        pub(crate) fn gated(action: &str) -> Self {
            Self::new(&format!(
                r#"
                printf '%s\r\n' "$login" >&2
                case "$command" in
                    echo\ *) printf '{{"error":"refused: %s"}}\n' "$command"; exit 1;;
                esac
                {action}"#
            ))
        }

        pub(crate) fn folder(&self) -> &Path {
            self.0.path()
        }

        pub(crate) fn program(&self) -> PathBuf {
            self.0.path().join("ssh")
        }

        pub(crate) fn key(&self) -> PathBuf {
            self.0.path().join("key")
        }

        /// The options, the device and the remote command of the latest call.
        pub(crate) fn args(&self) -> Vec<String> {
            self.lines("args")
        }

        /// The remote command of every call.
        pub(crate) fn commands(&self) -> Vec<String> {
            self.lines("commands")
        }

        fn lines(&self, file: &str) -> Vec<String> {
            let text = std::fs::read_to_string(self.0.path().join(file)).unwrap_or_default();
            text.lines().map(str::to_string).collect()
        }

        /// Wait for the script to create `ready`.
        pub(crate) async fn ready(&self) {
            while !self.0.path().join("ready").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_remote_word_preserves_empty_words_quotes_and_spaces() {
        assert_eq!(quote_remote_word(""), "''");
        assert_eq!(quote_remote_word("plain"), "'plain'");
        assert_eq!(quote_remote_word("foo-bar_1.2"), "'foo-bar_1.2'");
        assert_eq!(quote_remote_word("hello world"), "'hello world'");
        assert_eq!(quote_remote_word(" a  b "), "' a  b '");
        assert_eq!(quote_remote_word("'"), r"''\'''");
        assert_eq!(quote_remote_word("it's"), r"'it'\''s'");
        assert_eq!(quote_remote_word("a'b'c'd"), r"'a'\''b'\''c'\''d'");
        assert_eq!(
            quote_remote_word("$HOME; echo $(id)"),
            "'$HOME; echo $(id)'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remote_argv_round_trips_shell_words() {
        let words = ["", "space here", "'quote'", "$HOME; *", "line\nbreak", "é"];
        let script = format!(
            "set -- {}; printf '%s\\0' \"$@\"",
            words
                .iter()
                .map(|w| quote_remote_word(w))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .output()
            .unwrap();
        assert!(output.status.success());
        let actual = output
            .stdout
            .strip_suffix(b"\0")
            .expect("NUL-terminated words")
            .split(|b| *b == 0)
            .map(|v| String::from_utf8_lossy(v).into_owned())
            .collect::<Vec<_>>();
        assert_eq!(actual, words);
    }

    #[cfg(unix)]
    mod with_a_fake_ssh {
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::PathBuf;

        use super::{super::fake::FakeSsh, *};
        use crate::device_actions::{registry::DeviceRegistry, TEST_HOST_KEY};

        fn device(id: &str, key: &Path) -> Device {
            let registry = format!(
                r#"
                [devices.{id}]
                host = "box.example"
                user = "gate"
                port = 2222
                host_key = "{TEST_HOST_KEY}"
                identity_file = "{}"
                [[devices.{id}.actions]]
                name = "status"
                argv = ["status", "--requester", "{{requester}}"]
                "#,
                key.display()
            );
            let registry = DeviceRegistry::parse(&registry).unwrap();
            registry.device(id).unwrap().clone()
        }

        /// A fake ssh, a device to reach with it, and a token to stop it.
        struct Reach {
            fake: FakeSsh,
            state_dir: PathBuf,
            device: Device,
            cancellation: CancellationToken,
        }

        impl Reach {
            fn new(fake: FakeSsh, id: &str) -> Self {
                Self {
                    state_dir: fake.folder().join("state"),
                    device: device(id, &fake.key()),
                    cancellation: CancellationToken::new(),
                    fake,
                }
            }

            async fn check_limits(&self) -> Result<(), Outcome> {
                let program = self.fake.program();
                self.ssh(&program).check_limits().await
            }

            async fn run(&self, argv: &[&str]) -> Result<(Option<i32>, Vec<u8>), Outcome> {
                let program = self.fake.program();
                let argv: Vec<_> = argv.iter().map(|word| word.to_string()).collect();
                self.ssh(&program).run(&argv).await
            }

            fn ssh<'a>(&'a self, program: &'a Path) -> Ssh<'a> {
                Ssh {
                    program,
                    state_dir: &self.state_dir,
                    device: &self.device,
                    cancellation: &self.cancellation,
                }
            }
        }

        #[tokio::test]
        async fn exact_arguments_with_one_identity_and_one_host_key() {
            let mut reach = Reach::new(FakeSsh::gated("printf '{\"ok\":true}'"), "printer");
            // Both paths hold a space and a `#`, which ssh would end a word or a line at.
            let folder = reach.fake.folder().join("a folder #1");
            std::fs::create_dir(&folder).unwrap();
            let key = folder.join("key");
            std::fs::rename(reach.fake.key(), &key).unwrap();
            reach.device = device("printer", &key);
            reach.state_dir = folder.join("state");

            let ran = reach.run(&["gate", "a b", "$(id)"]).await;
            assert_eq!(ran, Ok((Some(0), b"{\"ok\":true}".to_vec())));
            let known_hosts = reach.state_dir.join("devices/known_hosts/printer");
            let known_hosts_option = format!("UserKnownHostsFile=\"{}\"", known_hosts.display());
            let key_option = format!("IdentityFile=\"{}\"", key.display());
            let options = [
                "BatchMode=yes",
                "PubkeyAuthentication=yes",
                "PasswordAuthentication=no",
                "KbdInteractiveAuthentication=no",
                "GSSAPIAuthentication=no",
                "HostbasedAuthentication=no",
                "IdentitiesOnly=yes",
                "IdentityAgent=none",
                "ControlMaster=no",
                "ControlPath=none",
                "ControlPersist=no",
                "ForwardAgent=no",
                "StrictHostKeyChecking=yes",
                "GlobalKnownHostsFile=/dev/null",
                "UpdateHostKeys=no",
                "ConnectTimeout=10",
                "LogLevel=VERBOSE",
                "HostName=box.example",
                "User=gate",
                "Port=2222",
                "HostKeyAlias=printer",
                &known_hosts_option,
                &key_option,
            ];
            let mut expected = vec!["-F", "none"];
            expected.extend(options.iter().flat_map(|option| ["-o", option]));
            expected.extend(["--", "printer", "'gate' 'a b' '$(id)'"]);
            assert_eq!(reach.fake.args(), expected);

            assert_eq!(
                std::fs::read_to_string(&known_hosts).unwrap(),
                format!("printer {TEST_HOST_KEY}\n")
            );
            for (path, mode) in [
                (known_hosts.as_path(), 0o600),
                (known_hosts.parent().unwrap(), 0o700),
                (&reach.state_dir.join("devices"), 0o700),
            ] {
                let found = std::fs::metadata(path).unwrap().permissions().mode();
                assert_eq!(found & 0o777, mode, "{}", path.display());
            }

            // Another host key replaces the first one and leaves nothing behind.
            reach.device.host_key = "ssh-ed25519 OTHER".into();
            reach.run(&["gate"]).await.unwrap();
            let folder = known_hosts.parent().unwrap();
            assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
            let written = std::fs::read_to_string(&known_hosts).unwrap();
            assert_eq!(written, "printer ssh-ed25519 OTHER\n");
        }

        #[tokio::test]
        async fn an_unusable_key_or_state_folder_never_starts_ssh() {
            let mut reach = Reach::new(FakeSsh::gated(""), "printer");
            let folder = reach.fake.folder().to_path_buf();
            let open = folder.join("open");
            std::fs::write(&open, "").unwrap();
            let link = folder.join("link");
            std::os::unix::fs::symlink(reach.fake.key(), &link).unwrap();
            for (path, mode, code) in [
                (folder.join("missing"), None, "key_missing"),
                (folder.clone(), None, "key_not_a_file"),
                (link, None, "key_not_a_file"),
                (open.clone(), Some(0o640), "key_open_to_others"),
                (open, Some(0o604), "key_open_to_others"),
            ] {
                if let Some(mode) = mode {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
                }
                reach.device = device("printer", &path);
                let refused = Err(Outcome::Refused(code));
                assert_eq!(reach.check_limits().await, refused, "{}", path.display());
                assert_eq!(reach.run(&["gate"]).await.map(|_| ()), refused);
            }
            // SAFETY: geteuid has no preconditions.
            if unsafe { libc::geteuid() } != 0 {
                assert_eq!(check_key(Path::new("/etc/passwd")), Err("key_not_yours"));
            }

            reach.device = device("printer", &reach.fake.key());
            reach.state_dir = folder.join("100%");
            let refused = Err(Outcome::Refused("known_hosts_unusable"));
            assert_eq!(reach.run(&["gate"]).await, refused);
            // A folder in the file's place stays, and no temporary file does.
            reach.state_dir = folder.join("state");
            let known_hosts = reach.state_dir.join("devices/known_hosts");
            std::fs::create_dir_all(known_hosts.join("printer")).unwrap();
            assert_eq!(reach.run(&["gate"]).await, refused);
            assert_eq!(std::fs::read_dir(&known_hosts).unwrap().count(), 1);
            assert!(reach.fake.commands().is_empty());
        }

        #[tokio::test]
        async fn without_a_login_nothing_ran_and_the_reason_is_named() {
            for (stderr, reason) in [
                ("Host key verification failed.", "wrong_host_key"),
                (
                    "gate@box.example: Permission denied (publickey).",
                    "key_refused",
                ),
                (
                    "ssh: connect to host box.example port 2222: Connection refused",
                    "unreachable",
                ),
                ("", "unreachable"),
            ] {
                let script = format!("printf '%s\\r\\n' '{stderr}' >&2; exit 255");
                let reach = Reach::new(FakeSsh::new(&script), "printer");
                let expected = Err(Outcome::CouldNotConnect(reason));
                assert_eq!(reach.run(&["gate"]).await.map(|_| ()), expected);
                assert_eq!(reach.check_limits().await, expected);
            }
        }

        #[tokio::test]
        async fn after_the_login_only_an_exit_code_tells_what_happened() {
            for (end, exit_code) in [
                ("exit 7", Some(7)),
                ("exit 255", None),
                ("kill -9 $$", None),
            ] {
                let script = format!("echo \"$login\" >&2; printf out; {end}");
                let reach = Reach::new(FakeSsh::new(&script), "printer");
                assert_eq!(
                    reach.run(&["gate"]).await,
                    Ok((exit_code, b"out".to_vec())),
                    "{end}"
                );
            }
            // A long banner can push the login line out of what is kept.
            let wordy = "head -c 70000 /dev/zero >&2; echo \"$login\" >&2; exit 255";
            let reach = Reach::new(FakeSsh::new(wordy), "printer");
            assert_eq!(reach.run(&["gate"]).await, Ok((None, Vec::new())));
        }

        #[tokio::test]
        async fn a_stopped_ssh_counts_as_sent_only_after_the_login() {
            let quiet = ": > \"$folder/ready\"; exec sleep 60";
            let logged_in = "echo \"$login\" >&2; : > \"$folder/ready\"; exec sleep 60";
            for (script, cancelled, timed_out) in [
                (
                    quiet,
                    Err(Outcome::Refused("interrupted")),
                    Err(Outcome::CouldNotConnect("unreachable")),
                ),
                (logged_in, Ok((None, Vec::new())), Ok((None, Vec::new()))),
            ] {
                for by_time in [false, true] {
                    let reach = Reach::new(FakeSsh::new(script), "printer");
                    let run = reach.run(&["gate"]);
                    tokio::pin!(run);
                    tokio::select! {
                        ended = &mut run => panic!("ended early: {ended:?}"),
                        () = reach.fake.ready() => {}
                    }
                    if by_time {
                        tokio::time::pause();
                        tokio::time::advance(COMMAND_TIMEOUT).await;
                        tokio::time::resume();
                        assert_eq!(run.await, timed_out);
                    } else {
                        reach.cancellation.cancel();
                        assert_eq!(run.await, cancelled);
                    }
                }
            }
            // A pipe that stays open could still have brought the login line.
            let held = "sleep 9 & : > \"$folder/ready\"; exec sleep 60";
            let reach = Reach::new(FakeSsh::new(held), "printer");
            let stop = async {
                reach.fake.ready().await;
                reach.cancellation.cancel();
            };
            let (ended, ()) = tokio::join!(reach.run(&["gate"]), stop);
            assert_eq!(ended, Ok((None, Vec::new())));

            let reach = Reach::new(FakeSsh::gated(""), "printer");
            reach.cancellation.cancel();
            let refused = Err(Outcome::Refused("interrupted"));
            assert_eq!(reach.run(&["gate"]).await, refused);
            assert_eq!(
                reach.check_limits().await,
                Err(Outcome::Refused("interrupted"))
            );
            assert!(reach.fake.commands().is_empty());
        }

        #[tokio::test]
        async fn too_much_output_is_cut_and_does_not_block_ssh() {
            let reach = Reach::new(
                FakeSsh::gated("head -c 200000 /dev/zero; exit 3"),
                "printer",
            );
            let (exit_code, stdout) = reach.run(&["gate"]).await.unwrap();
            assert_eq!((exit_code, stdout.len()), (Some(3), MAX_STREAM_BYTES));
        }

        #[tokio::test]
        async fn only_a_clear_refusal_shows_that_a_machine_is_limited() {
            let unlimited = Err(Outcome::Refused("machine_not_limited"));
            let none = r#"Authenticated to box ([192.0.2.1]:22) using "none"."#;
            let unnamed = "Authenticated to box ([192.0.2.1]:22).";
            for (script, expected) in [
                // Gates: one repeats the command, one only its words, one says nothing.
                (
                    r#"echo "$login" >&2; echo "refused: $command"; exit 1"#.into(),
                    Ok(()),
                ),
                (
                    r#"echo "$login" >&2; echo "{\"refused\":\"${command#echo }\"}"; exit 1"#
                        .into(),
                    Ok(()),
                ),
                (r#"echo "$login" >&2; exit 1"#.into(), Ok(())),
                // Accounts that run it, with and without a start-up file that prints.
                (r#"echo "$login" >&2; eval "$command""#.into(), unlimited),
                (
                    r#"echo "$login" >&2; echo Hello; eval "$command"; echo Bye"#.into(),
                    unlimited,
                ),
                (
                    r#"echo "$login" >&2; printf 'Hello '; eval "$command""#.into(),
                    unlimited,
                ),
                (
                    r#"echo "$login" >&2; printf '%s\r\n' "${command#echo }""#.into(),
                    unlimited,
                ),
                (
                    r#"echo "$login" >&2; head -c 70000 /dev/zero; eval "$command""#.into(),
                    unlimited,
                ),
                // A login that skipped the key, also behind a banner that claims one,
                // and an ssh that does not say.
                (format!("echo '{none}' >&2; exit 1"), unlimited),
                (
                    format!("echo \"$login\" >&2; echo '{none}' >&2; exit 1"),
                    unlimited,
                ),
                (
                    format!("printf '%s ' \"$login\" >&2; echo '{none}' >&2; exit 1"),
                    unlimited,
                ),
                (format!("echo '{unnamed}' >&2; exit 1"), unlimited),
                ("exit 1".to_string(), unlimited),
                // No answer.
                (r#"echo "$login" >&2; exit 255"#.into(), unlimited),
            ] {
                let reach = Reach::new(FakeSsh::new(&script), "printer");
                assert_eq!(reach.check_limits().await, expected, "{script}");
            }
        }

        #[tokio::test]
        async fn limits_are_checked_at_first_after_an_edit_and_daily() {
            let mut reach = Reach::new(FakeSsh::gated(""), "checked-daily");
            for _ in 0..3 {
                reach.check_limits().await.unwrap();
            }
            let checks = reach.fake.commands();
            assert_eq!(checks.len(), 1);
            let digits = checks[0].strip_prefix("echo ").unwrap();
            assert_eq!(digits.len(), 32);
            assert!(digits.chars().all(|c| c.is_ascii_hexdigit()));

            reach.device.user = "other".into();
            reach.check_limits().await.unwrap();
            assert_eq!(reach.fake.commands().len(), 2);
            assert_ne!(reach.fake.commands()[1], checks[0]);

            limited().get_mut("checked-daily").unwrap().1 -= LIMITS_HOLD;
            reach.check_limits().await.unwrap();
            assert_eq!(reach.fake.commands().len(), 3);

            // A machine that did not pass is asked every time.
            let open = Reach::new(
                FakeSsh::new(r#"echo "$login" >&2; eval "$command""#),
                "never-limited",
            );
            for count in 1..3 {
                open.check_limits().await.unwrap_err();
                assert_eq!(open.fake.commands().len(), count);
            }
        }
    }
}
