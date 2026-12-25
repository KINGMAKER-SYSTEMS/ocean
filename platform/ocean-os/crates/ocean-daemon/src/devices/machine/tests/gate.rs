//! The gate by itself, as sshd starts it.

use super::*;

/// The home of an account with a gate.
struct Gate(TempDir);

const ID: &str = "0a1b-2c";

impl Gate {
    fn new() -> Self {
        let gate = Self(tempfile::tempdir().unwrap());
        for folder in [".ssh", ".ocean-gate", ".ocean-gate/actions"] {
            let folder = gate.path(folder);
            std::fs::create_dir(&folder).unwrap();
            std::fs::set_permissions(folder, Permissions::from_mode(0o700)).unwrap();
        }
        program(&gate.path(".ocean-gate/gate"), include_str!("../gate.sh"));
        gate
    }

    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }

    /// An action that prints who asks and each argument in brackets.
    fn action(&self, name: &str) -> PathBuf {
        let path = self.path(".ocean-gate/actions").join(name);
        program(
            &path,
            "#!/bin/sh\nprintf '[%s]' \"$OCEAN_REQUESTER\" \"$@\"",
        );
        path
    }

    fn run(&self, shell: &str, arguments: &[&str], asked: &str) -> (Option<i32>, String) {
        let ran = std::process::Command::new(shell)
            .arg(self.path(".ocean-gate/gate"))
            .args(arguments)
            .env_clear()
            .env("HOME", self.0.path())
            .env("SSH_ORIGINAL_COMMAND", asked)
            .current_dir(self.0.path())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let said = [ran.stdout, ran.stderr].concat();
        (ran.status.code(), String::from_utf8(said).unwrap())
    }

    fn asks(&self, asked: &str) -> (Option<i32>, String) {
        self.run("/bin/sh", &[ID], asked)
    }

    fn log(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.path(".ocean-gate/log")).unwrap_or_default();
        log.lines().map(String::from).collect()
    }
}

fn call(name: &str) -> String {
    format!("'ocean-gate' '{name}' '--requester' 'owner'")
}

#[test]
fn only_quoted_plain_words_get_through() {
    let gate = Gate::new();
    gate.action("restart");
    std::fs::write(gate.path("a-file"), "").unwrap();
    for shell in shells() {
        let fine = format!("{} 'web_1.service' '/srv/a:b=c@d+e'", call("restart"));
        let ran = gate.run(shell, &[ID], &fine);
        let printed = "[owner][web_1.service][/srv/a:b=c@d+e]";
        assert_eq!(ran, (Some(0), printed.to_string()), "{shell}");

        for bad in [
            "",
            " ",
            "echo 0123456789",
            "sh",
            "ocean-gate restart --requester owner",
            "'ocean-gate' 'restart'",
            "'ocean-gate' 'restart' '--requester'",
            "'ocean-gate' 'restart' '--who' 'owner'",
            "'gate' 'restart' '--requester' 'owner'",
            "'ocean-gate' 'restart' 'web' '--requester' 'owner'",
            &format!("{};touch hacked", call("restart")),
            &format!("{} ';touch' 'hacked'", call("restart")),
            &format!("{} '$(touch hacked)'", call("restart")),
            &format!("{} '`touch hacked`'", call("restart")),
            &format!("{} '*'", call("restart")),
            &format!("{} *", call("restart")),
            &format!("{} 'a b'", call("restart")),
            &format!("{} ''", call("restart")),
            &format!("{} 'a'\\''b'", call("restart")),
            &format!("{} 'a", call("restart")),
            &format!("{} '../../etc/passwd'", call("restart")),
            &format!("{}\ntouch hacked", call("restart")),
            &format!("{} 'a\nb'", call("restart")),
            &format!("{}\n", call("restart")),
            &format!("{}  'a'", call("restart")),
            &format!("{}\t'a'", call("restart")),
            &format!("{} '\u{e9}'", call("restart")),
            &call("../actions/restart"),
            &call("/bin/sh"),
            &call("."),
            &call("-x"),
            &call("Restart"),
            &call("missing"),
            &format!("{} 'more'", call("status")),
            &format!("{} 'more'", call("leave")),
            "'ocean-gate' 'leave' '--requester' 'gardener'",
        ] {
            let refused = (Some(1), "{\"error\":\"refused\"}\n".to_string());
            assert_eq!(gate.run(shell, &[ID], bad), refused, "{shell}: {bad:?}");
            assert_eq!(
                gate.log().last().unwrap().split_once(' ').unwrap().1,
                "refused"
            );
        }
    }
    assert!(!gate.path("hacked").exists());
    let text = gate.log().join("\n");
    assert!(
        !text.contains("hacked") && !text.contains("0123456789"),
        "{text}"
    );
}

#[test]
fn status_is_one_object_with_the_fields_that_ocean_passes_on() {
    let gate = Gate::new();
    for shell in shells() {
        let (code, said) = gate.run(shell, &[ID], &call("status"));
        assert_eq!(code, Some(0), "{said}");
        let status: Value = serde_json::from_str(&said).unwrap();
        for field in ["disk_free_gb", "memory_free_gb", "uptime_hours"] {
            assert!(status[field].as_f64().is_some_and(|n| n >= 0.0), "{said}");
        }
        assert_eq!(status.as_object().unwrap().len(), 3);
    }
}

#[test]
fn an_action_is_a_program_of_this_user_that_nobody_else_can_change() {
    let gate = Gate::new();
    let action = gate.action("restart");
    let refused = (Some(1), "{\"error\":\"refused\"}\n".to_string());
    for (path, mode, runs) in [
        (action.clone(), 0o600, false),
        (action.clone(), 0o720, false),
        (action.clone(), 0o702, false),
        (action.clone(), 0o755, true),
        (gate.path(".ocean-gate/actions"), 0o777, false),
        (gate.path(".ocean-gate/actions"), 0o700, true),
        (gate.path(".ocean-gate"), 0o770, false),
        (gate.path(".ocean-gate"), 0o700, true),
    ] {
        std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        let ran = gate.asks(&call("restart"));
        assert_eq!(
            ran.0 == Some(0),
            runs,
            "{} {mode:o}: {}",
            path.display(),
            ran.1
        );
    }
    std::os::unix::fs::symlink(&action, gate.path(".ocean-gate/actions/link")).unwrap();
    assert_eq!(gate.asks(&call("link")), refused);
    std::fs::create_dir(gate.path(".ocean-gate/actions/folder")).unwrap();
    assert_eq!(gate.asks(&call("folder")), refused);
}

#[test]
fn fifty_runs_a_day_and_a_line_for_every_call() {
    let gate = Gate::new();
    gate.action("restart");
    // Those of another day do not count, and neither does a status.
    let earlier = "2020-01-01T00:00:00Z run restart owner \n".repeat(60);
    std::fs::write(gate.path(".ocean-gate/log"), earlier).unwrap();
    assert_eq!(gate.asks(&call("status")).0, Some(0));
    for n in 1..=50 {
        assert_eq!(gate.asks(&call("restart")).0, Some(0), "{n}");
    }
    let limit = (Some(1), "{\"error\":\"daily_limit\"}\n".to_string());
    for _ in 0..2 {
        assert_eq!(gate.asks(&call("restart")), limit);
    }
    assert_eq!(gate.asks(&call("status")).0, Some(0));
    assert_eq!(gate.log().len(), 60 + 1 + 50 + 2 + 1);

    // Without its log the gate cannot count.
    std::fs::remove_file(gate.path(".ocean-gate/log")).unwrap();
    std::fs::create_dir(gate.path(".ocean-gate/log")).unwrap();
    let (code, said) = gate.asks(&call("restart"));
    assert!(code == Some(1) && !said.contains("[owner]"), "{said}");
}

#[test]
fn leaving_takes_its_own_line_and_the_gate_and_keeps_the_rest() {
    let command = "/.ocean-gate/gate";
    let line = |gate: &Gate, id: &str| {
        let home = gate.0.path().display();
        format!("restrict,command=\"{home}{command} {id}\" ssh-ed25519 AAAA ocean-{id}\n")
    };
    for shell in shells() {
        // By ssh, and by hand on the machine.
        for (arguments, asked) in [
            (vec![ID], call("leave")),
            (vec![ID, "leave"], String::new()),
        ] {
            // The line can be the first, the last or in between.
            for (before, after) in [
                (&b""[..], KEYS),
                (b"ssh-rsa BBBB a b ocean-0a1b-2c x\n", KEYS),
                (b"ssh-rsa BBBB \xe9t\xe9\n", b""),
                (b"", b""),
            ] {
                let gate = Gate::new();
                gate.action("mine");
                let keys = gate.path(".ssh/authorized_keys");
                let own = line(&gate, ID);
                std::fs::write(&keys, [before, own.as_bytes(), after].concat()).unwrap();
                std::fs::set_permissions(&keys, Permissions::from_mode(0o640)).unwrap();
                let left = gate.run(shell, &arguments, &asked);
                assert_eq!(left, (Some(0), "{\"left\":true}\n".to_string()), "{shell}");
                assert_eq!(std::fs::read(&keys).unwrap(), [before, after].concat());
                let mode = std::fs::metadata(&keys).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o640);
                assert_eq!(files(&gate.path(".ssh")), 1);
                let kept: Vec<_> = tree(&gate.path(".ocean-gate")).into_keys().collect();
                let own =
                    ["actions", "actions/mine"].map(|path| gate.path(".ocean-gate").join(path));
                assert_eq!(kept, own, "a script of the person stays");
            }
        }
    }

    // Another Ocean uses the same gate.
    let gate = Gate::new();
    let keys = gate.path(".ssh/authorized_keys");
    let other = line(&gate, "0a1b-2c-d");
    std::fs::write(&keys, [line(&gate, ID), other.clone()].concat()).unwrap();
    assert_eq!(gate.asks(&call("leave")).0, Some(0));
    assert_eq!(std::fs::read_to_string(&keys).unwrap(), other);
    assert!(gate.path(".ocean-gate/gate").exists());

    // A link is not replaced by a file, so the line is still there.
    let linked = gate.path("elsewhere");
    std::fs::rename(&keys, &linked).unwrap();
    std::os::unix::fs::symlink(&linked, &keys).unwrap();
    let (code, said) = gate.run("/bin/sh", &["0a1b-2c-d", "leave"], "");
    assert_eq!(
        (code, said.as_str()),
        (Some(1), "{\"error\":\"line_not_removed\"}\n")
    );
    assert_eq!(std::fs::read_to_string(&linked).unwrap(), other);
}
