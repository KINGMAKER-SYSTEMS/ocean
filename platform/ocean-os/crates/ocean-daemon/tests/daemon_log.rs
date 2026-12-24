//! The real daemon, when its output is a file: it keeps a private log of its own
//! and has a watchdog, unless it was started without a supervisor on purpose.
#![cfg(unix)]

mod fixture_daemon;

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

use fixture_daemon::{fixture_root, serve_one_turn};

const LOGS: &str = ".local/state/ocean/logs";
const WATCHED: &str = "watchdog started";

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Lets `daemon` start as it does under a supervisor.
fn supervised(daemon: &mut Command, root: &Path) {
    daemon
        .env_remove("OCEAN_UNSUPERVISED")
        // Without `launchctl`, a daemon that this computer runs anyway does not
        // matter.
        .env("PATH", root);
}

#[tokio::test]
async fn output_to_a_file_moves_into_the_private_log() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let given = root.join("daemon.log");
    fs::write(&given, "a line of the launcher\n").unwrap();
    fs::set_permissions(&given, fs::Permissions::from_mode(0o644)).unwrap();
    let left = serve_one_turn(&root, |daemon| supervised(daemon, &root)).await;

    let logs = root.join(LOGS);
    let log = logs.join("daemon.log");
    assert_eq!(
        left,
        format!("ocean-daemon: the log is now {}\n", log.display())
    );
    assert_eq!(
        (mode(&given), mode(&logs), mode(&log)),
        (0o600, 0o700, 0o600)
    );

    let log = fs::read_to_string(log).unwrap();
    assert!(log.starts_with("a line of the launcher\n"), "{log}");
    assert!(log.contains("ocean-daemon listening"), "{log}");
    assert!(log.contains(WATCHED), "{log}");
    assert!(!log.contains('\u{1b}'), "colour codes: {log}");
    let span_lines = log
        .lines()
        .filter(|line| line.ends_with(": new") || line.contains("time.busy="));
    assert_eq!(span_lines.count(), 0, "{log}");
    let turn_lines = log.lines().filter(|line| line.contains("agent turn "));
    assert_eq!(turn_lines.count(), 1, "{log}");
}

#[tokio::test]
async fn an_unsupervised_daemon_writes_to_the_file_it_was_given() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let given = root.join("daemon.log");
    fs::write(&given, "").unwrap();
    fs::set_permissions(&given, fs::Permissions::from_mode(0o644)).unwrap();
    let log = serve_one_turn(&root, |_| ()).await;
    assert_eq!(mode(&given), 0o600);
    assert!(log.contains("ocean-daemon listening"), "{log}");
    assert!(!log.contains(WATCHED), "{log}");
    assert!(!root.join(LOGS).exists());
}

#[tokio::test]
async fn the_watchdog_can_be_switched_off() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    serve_one_turn(&root, |daemon| {
        supervised(daemon, &root);
        daemon.env("OCEAN_WATCHDOG", "off");
    })
    .await;
    let log = fs::read_to_string(root.join(LOGS).join("daemon.log")).unwrap();
    assert!(log.contains("ocean-daemon listening"), "{log}");
    assert!(!log.contains(WATCHED), "{log}");
}
