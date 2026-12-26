//! `native_cli_status` reads the real process environment. This file is its
//! own test process, and the cases run sequentially in one `#[test]` so the
//! environment mutation never races.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};

use ocean_providers::{native_cli_status, NativeCliStatus, ProviderId};

/// A CLI that fails if run: a Ready answer must come from the key alone.
fn write_failing_cli(path: &Path) {
    write_cli(path, "exit 1");
}

fn write_cli(path: &Path, does: &str) {
    fs::write(path, format!("#!/bin/sh\n{does}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn set_env(path: &Path, home: &Path) {
    std::env::set_var("PATH", path);
    std::env::set_var("HOME", home);
}

fn restore(name: &str, saved: Option<std::ffi::OsString>) {
    match saved {
        Some(value) => std::env::set_var(name, value),
        None => std::env::remove_var(name),
    }
}

#[test]
fn native_cli_status_unavailable_without_cli_and_ready_on_api_key() {
    let names = ["PATH", "HOME", "XAI_API_KEY", "CURSOR_API_KEY"];
    let saved: Vec<_> = names.iter().map(std::env::var_os).collect();
    std::env::remove_var("XAI_API_KEY");
    std::env::remove_var("CURSOR_API_KEY");

    // No CLI anywhere: Unavailable, not ready.
    let empty = tempfile::tempdir().unwrap();
    set_env(empty.path(), empty.path());
    for provider in [ProviderId::Grok, ProviderId::Cursor, ProviderId::DeepSeek] {
        let status = native_cli_status(&provider);
        assert_eq!(status, NativeCliStatus::Unavailable, "{provider:?}");
        assert!(!status.is_ready(), "{provider:?}");
    }

    // An API key without the CLI is still Unavailable.
    std::env::set_var("XAI_API_KEY", "fake-xai-key");
    std::env::set_var("CURSOR_API_KEY", "fake-cursor-key");
    assert_eq!(
        native_cli_status(&ProviderId::Grok),
        NativeCliStatus::Unavailable
    );
    assert_eq!(
        native_cli_status(&ProviderId::Cursor),
        NativeCliStatus::Unavailable
    );

    // CLI present plus API key: Ready without running the (failing) script.
    let bin = tempfile::tempdir().unwrap();
    write_failing_cli(&bin.path().join("grok"));
    write_failing_cli(&bin.path().join("cursor-agent"));
    set_env(bin.path(), empty.path());
    for provider in [ProviderId::Grok, ProviderId::Cursor] {
        let status = native_cli_status(&provider);
        assert_eq!(status, NativeCliStatus::Ready, "{provider:?}");
        assert!(status.is_ready(), "{provider:?}");
    }

    // A blank key does not short-circuit; the failing probe is not Ready.
    std::env::set_var("XAI_API_KEY", "  ");
    assert!(!native_cli_status(&ProviderId::Grok).is_ready());

    // A provider with no native CLI stays Unavailable even with a binary named for it.
    write_failing_cli(&bin.path().join("deepseek"));
    assert_eq!(
        native_cli_status(&ProviderId::DeepSeek),
        NativeCliStatus::Unavailable
    );

    // The program is asked what it can do at the same time, also when a key answers for it.
    let bin = tempfile::tempdir().unwrap();
    let asked = bin.path().join("asked");
    let grok = bin.path().join("grok");
    write_cli(&grok, &format!("echo \"$1\" >>'{}'", asked.display()));
    std::env::set_var("PATH", bin.path());
    std::env::set_var("XAI_API_KEY", "fake-xai-key");
    assert!(native_cli_status(&ProviderId::Grok).is_ready());
    let since = Instant::now();
    while !fs::read_to_string(&asked).is_ok_and(|asked| asked.contains("--help")) {
        assert!(since.elapsed() < Duration::from_secs(60), "never asked");
        std::thread::sleep(Duration::from_millis(10));
    }

    for (name, value) in names.iter().zip(saved) {
        restore(name, value);
    }
}
