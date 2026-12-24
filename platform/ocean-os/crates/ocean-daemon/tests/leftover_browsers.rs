//! A starting daemon removes the private browser directories of a killed one.
#![cfg(all(
    feature = "legacy-chromium",
    any(target_os = "linux", target_os = "macos")
))]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_starting_daemon_removes_what_a_killed_one_left() {
    let fixture = tempfile::tempdir().unwrap();
    let temp = fixture.path().join("temp");
    let mut gone = Command::new("true").spawn().unwrap();
    gone.wait().unwrap();
    let private = |root: &Path, pid: u32| root.join(format!("ocean-chrome-{pid}-1a-0"));
    let files = fixture.path().join(".local/state/ocean/browser-files");
    let left = private(&temp, gone.id());
    let left_download = private(&files, gone.id());
    let in_use = private(&temp, std::process::id());
    let kept = files.join("chat-a");
    for private in [&left, &left_download, &in_use, &kept] {
        std::fs::create_dir_all(private.join("inside")).unwrap();
    }

    let mut daemon = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"))
        .env_clear()
        .env("HOME", fixture.path())
        .env("TMPDIR", &temp)
        .env("OCEAN_CONFIG_DIR", fixture.path().join("config"))
        .env("OCEAN_BIND", "127.0.0.1:0")
        .env("OCEAN_UNSUPERVISED", "1")
        .env("GIT_CEILING_DIRECTORIES", fixture.path().parent().unwrap())
        .current_dir(fixture.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while (left.exists() || left_download.exists())
        && daemon.try_wait().unwrap().is_none()
        && started.elapsed() < Duration::from_secs(30)
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    daemon.kill().unwrap();
    daemon.wait().unwrap();

    assert!(!left.exists() && !left_download.exists());
    assert!(in_use.is_dir(), "its Ocean still runs");
    assert!(kept.join("inside").is_dir(), "it is not old yet");
}
