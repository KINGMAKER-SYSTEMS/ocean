//! The real scripts in a real terminal, against a real door. In place of the
//! network there is a `curl` that goes to the door on this computer, and in place
//! of ssh a program that does what an sshd does with `authorized_keys`. Nothing
//! here leaves the temporary folders.

mod gate;
mod join;

use std::{
    collections::BTreeMap,
    fs::{File, Permissions},
    io::Write as _,
    os::{fd::FromRawFd as _, unix::fs::PermissionsExt as _},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};

use axum::http::StatusCode;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{process::Child, time::timeout};

use super::*;
use crate::{
    bus::EventBus,
    device_actions::TEST_HOST_KEY,
    devices::{
        door::tests::{Ocean, ADDRESS},
        tests::ANA,
    },
};

/// Where the machine calls from, as Tailscale says.
const HERE: &str = "203.0.113.7";
/// The same machine over IPv6.
const HERE_6: &str = "2001:db8::7";
/// More than any step takes on a busy computer.
const LONG: Duration = Duration::from_secs(60);

/// A file that is there before Ocean: with an option, odd bytes, and no end of the
/// last line.
const KEYS: &[u8] =
    b"# mine\nfrom=\"192.0.2.0/24\" ssh-ed25519 AAAA laptop\r\n\nssh-rsa BBBB \xe9t\xe9";

/// Both shells of a Linux computer and those of a Mac.
fn shells() -> impl Iterator<Item = &'static str> {
    let shells = ["/bin/sh", "/bin/dash", "/bin/bash"];
    shells.into_iter().filter(|shell| Path::new(shell).exists())
}

/// A child process writes the file. If this process did, a test that forks at that
/// moment could hold it open, and running it would then fail.
fn program(path: &Path, text: &str) {
    let written = std::process::Command::new("/bin/sh")
        .args(["-c", r#"printf '%s' "$1" > "$0" && chmod 700 "$0""#])
        .arg(path)
        .arg(text)
        .status();
    assert!(written.unwrap().success());
}

/// Every file and folder below `folder` with its mode, and a file's text.
fn tree(folder: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let about = std::fs::symlink_metadata(&path).unwrap();
            let text = if about.is_file() {
                std::fs::read(&path).unwrap()
            } else {
                Vec::new()
            };
            if about.is_dir() {
                folders.push(path.clone());
            }
            found.insert(path, (about.permissions().mode() & 0o777, text));
        }
    }
    found
}

/// A machine with one account and its home, and an Ocean with an open door.
struct Place {
    ocean: Ocean,
    machine: TempDir,
}

impl Place {
    async fn new() -> Self {
        let machine = tempfile::tempdir().unwrap();
        let mut ocean = Ocean::new();
        let ssh = machine.path().join("ssh");
        let events = EventBus::new(16);
        ocean.state.devices = Arc::new(Devices {
            ssh: ssh.clone(),
            ..Devices::new(ocean.folder.path(), events)
        });
        let place = Self { ocean, machine };
        place.signed_in(json!({
            "Node": { "Name": "box.example.ts.net.", "Tags": ["tag:server"] },
            "UserProfile": { "LoginName": "tagged-devices" },
        }));
        std::fs::create_dir(place.home()).unwrap();
        std::fs::create_dir(place.machine.path().join("bin")).unwrap();

        let (folder, port) = (place.machine.path().display(), place.ocean.port);
        program(
            &ssh,
            &format!(
                r#"#!/bin/sh
                # The sshd of the machine, with what ssh prints for each answer.
                for word; do
                    case $word in IdentityFile=*) key=${{word#*\"}}; key=${{key%\"}} ;; esac
                    asked=$word
                done
                echo "$asked" >> {folder}/asked
                [ ! -e {folder}/off ] || {{ echo 'Operation timed out' >&2; exit 255; }}
                public=$(ssh-keygen -y -f "$key" | cut -d ' ' -f 1,2)
                line=$(grep -F "$public" {folder}/home/.ssh/authorized_keys) ||
                    {{ echo 'Permission denied (publickey).' >&2; exit 255; }}
                echo 'Authenticated to box ([192.0.2.1]:22) using "publickey".' >&2
                while [ -e {folder}/slow ]; do sleep 0.1; done
                started=${{line#*command=\"}}
                started=${{started%%\"*}}
                [ ! -e {folder}/unlimited ] || started=$asked
                export HOME={folder}/home SSH_ORIGINAL_COMMAND="$asked"
                exec /bin/sh -c "$started""#
            ),
        );
        for (name, text) in [
            (
                "curl",
                format!(
                    r#"# Ocean's name has both kinds of address, and curl takes either.
                    from={HERE_6}
                    [ ! -e {folder}/turn ] || from={HERE}
                    rm {folder}/turn 2>/dev/null || : > {folder}/turn
                    for word; do
                        shift
                        case $word in
                            -4) from={HERE} && continue ;;
                            -6) from={HERE_6} && continue ;;
                            https://{ADDRESS}:{port}/*) word=http://127.0.0.1:{port}/${{word#https://*/}} ;;
                        esac
                        set -- "$@" "$word"
                    done
                    if [ $from = {HERE} ] && [ -e {folder}/no-ipv4 ]; then
                        printf '\n000'
                        exit 6
                    fi
                    # The first option has to stay the first.
                    [ "$1" = -q ] && shift
                    exec /usr/bin/curl -q --noproxy '*' -H 'host: {ADDRESS}:{port}' \
                        -H "x-forwarded-for: $from" "$@""#
                ),
            ),
            (
                "ssh-keyscan",
                format!(
                    r#"[ -e {folder}/no-sshd ] || printf '# banner\n[127.0.0.1]:22 {TEST_HOST_KEY}\n'"#
                ),
            ),
            (
                "id",
                format!(
                    r#"case $1 in -un) echo gardener ;; *) cat {folder}/uid 2>/dev/null || echo 1000 ;; esac"#
                ),
            ),
            ("sleep", "exec /bin/sleep 0.1".to_string()),
        ] {
            let text = format!("#!/bin/sh\necho {name} >> {folder}/called\n{text}");
            program(&place.machine.path().join("bin").join(name), &text);
        }
        let (status, answer) = place.ocean.access(true).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        place
    }

    /// The same, with `KEYS` in the account's `authorized_keys`.
    async fn with_keys() -> Self {
        let place = Self::new().await;
        std::fs::create_dir(place.home().join(".ssh")).unwrap();
        std::fs::write(place.keys(), KEYS).unwrap();
        std::fs::set_permissions(place.keys(), Permissions::from_mode(0o640)).unwrap();
        place
    }

    fn signed_in(&self, as_whom: Value) {
        *self.ocean.tailnet.whois.lock().unwrap() = as_whom;
    }

    fn home(&self) -> PathBuf {
        self.machine.path().join("home")
    }

    fn keys(&self) -> PathBuf {
        self.home().join(".ssh/authorized_keys")
    }

    /// Switch something about the machine on or off.
    fn set(&self, what: &str, on: bool) {
        let file = self.machine.path().join(what);
        if on {
            std::fs::write(file, "").unwrap();
        } else {
            std::fs::remove_file(file).unwrap();
        }
    }

    /// What ssh was started for since the last time.
    fn asked(&self) -> Vec<String> {
        let file = self.machine.path().join("asked");
        let asked = std::fs::read_to_string(&file).unwrap_or_default();
        let _ = std::fs::remove_file(file);
        asked.lines().map(String::from).collect()
    }

    fn devices(&self) -> &Arc<Devices> {
        &self.ocean.state.devices
    }

    async fn code(&self) -> String {
        let (status, code) = self
            .ocean
            .owner("POST /v1/devices/codes", json!({ "machine": true }))
            .await;
        assert_eq!(status, StatusCode::OK, "{code}");
        code["code"].as_str().unwrap().to_string()
    }

    async fn overview(&self) -> Value {
        let (status, now) = self.ocean.owner("GET /v1/devices", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{now}");
        now
    }

    /// The owner types the number that the machine shows.
    async fn says_yes(&self, script: &Script, name: &str) {
        let number: u8 = script.value("Number: ").await.parse().unwrap();
        let id = self.overview().await["waiting"]["id"].clone();
        let route = format!("POST /v1/devices/{}/decision", id.as_str().unwrap());
        let yes = json!({ "number": number, "name": name });
        let (status, answer) = self.ocean.owner(&route, yes).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }

    /// The script as the door serves it, pasted into a terminal.
    async fn paste(&self, shell: &str, arguments: &[&str]) -> Script {
        let headers = self.ocean.headers("");
        let served = self
            .ocean
            .send("GET /connect/machine", headers, json!({}))
            .await;
        let served = served.text().await.unwrap();
        Script::start(self, shell, &served, arguments)
    }

    /// Everything up to the question on the machine.
    async fn asks(&self, arguments: &[&str]) -> Script {
        let code = self.code().await;
        let arguments = [&[code.as_str()], arguments].concat();
        let script = self.paste("/bin/sh", &arguments).await;
        self.says_yes(&script, "box").await;
        script.until("Add this? [y/n]").await;
        script
    }

    /// A machine that is connected, as `box`.
    async fn connected(&self, arguments: &[&str]) -> Machine {
        let mut script = self.asks(arguments).await;
        script.types("y\n");
        assert!(script.ends().await.success(), "{}", script.said());
        self.asked();
        self.devices().list.machines().unwrap().remove(0)
    }

    /// Nothing of Ocean is left on either side.
    async fn nothing_is_connected(&self) {
        let now = self.overview().await;
        assert_eq!(now["machines"], json!([]), "{now}");
        assert_eq!(files(&self.devices().keys()), 0);
        assert!(self.devices().joined().unwrap().is_empty());
    }
}

fn files(folder: &Path) -> usize {
    std::fs::read_dir(folder).map_or(0, Iterator::count)
}

/// A script that runs with a terminal of its own.
struct Script {
    child: Child,
    /// The end of the terminal that a person types at.
    terminal: File,
    said: PathBuf,
}

impl Script {
    fn start(place: &Place, shell: &str, script: &str, arguments: &[&str]) -> Self {
        let folder = place.machine.path();
        let [text, said] = ["script", "said"].map(|name| folder.join(name));
        std::fs::write(&text, script).unwrap();
        let output = File::create(&said).unwrap();
        let mut command = tokio::process::Command::new(shell);
        command
            .arg("-s")
            .args(arguments)
            .env_clear()
            .env("HOME", place.home())
            .env("PATH", format!("{}/bin:/usr/bin:/bin", folder.display()))
            .stdin(File::open(&text).unwrap())
            .stdout(output.try_clone().unwrap())
            .stderr(output)
            .kill_on_drop(true);
        let (mut person, mut program) = (0, 0);
        let none = std::ptr::null_mut();
        // SAFETY: both numbers are written, and the other pointers may be null.
        let opened =
            unsafe { libc::openpty(&mut person, &mut program, none, none.cast(), none.cast()) };
        assert_eq!(opened, 0, "{}", io::Error::last_os_error());
        // SAFETY: openpty has just opened both, and nothing else owns them.
        let (terminal, other_end) =
            unsafe { (File::from_raw_fd(person), File::from_raw_fd(program)) };
        // SAFETY: setsid and ioctl may be called between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() == -1 || libc::ioctl(program, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        drop(other_end);
        // On a Mac a program ends only once somebody has read what the terminal shows.
        let mut screen = terminal.try_clone().unwrap();
        std::thread::spawn(move || io::copy(&mut screen, &mut io::sink()));
        Self {
            child,
            terminal,
            said,
        }
    }

    fn types(&mut self, keys: &str) {
        self.terminal.write_all(keys.as_bytes()).unwrap();
    }

    fn said(&self) -> String {
        String::from_utf8_lossy(&std::fs::read(&self.said).unwrap()).into_owned()
    }

    async fn until(&self, text: &str) {
        let wait = async {
            while !self.said().contains(text) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let waited = timeout(LONG, wait).await;
        assert!(waited.is_ok(), "no {text:?} in {}", self.said());
    }

    /// The rest of the line that starts with `start`.
    async fn value(&self, start: &str) -> String {
        self.until(start).await;
        let line = || {
            let said = self.said();
            let (line, _) = said.split_once(start)?.1.split_once('\n')?;
            Some(line.to_string())
        };
        loop {
            if let Some(line) = line() {
                return line;
            }
            tokio::task::yield_now().await;
        }
    }

    async fn ends(&mut self) -> ExitStatus {
        let ended = timeout(LONG, self.child.wait()).await;
        ended
            .unwrap_or_else(|_| panic!("it goes on: {}", self.said()))
            .unwrap()
    }
}
