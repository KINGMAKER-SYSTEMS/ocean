//! `native_cli_executable` reads the real process `PATH` and `HOME`. This
//! file is its own test process, and the cases run sequentially in one
//! `#[test]` so the environment mutation never races.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use ocean_providers::{native_cli_executable, ProviderId};

fn write_cli(path: &Path, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn set_env(path: &Path, home: &Path) {
    std::env::set_var("PATH", path);
    std::env::set_var("HOME", home);
}

#[test]
fn native_cli_executable_reads_process_path_and_home() {
    let saved_path = std::env::var_os("PATH");
    let saved_home = std::env::var_os("HOME");
    let empty = tempfile::tempdir().unwrap();
    let empty_dir: PathBuf = empty.path().to_path_buf();

    // PATH wins: an executable `grok` in a PATH directory is returned.
    let bin = tempfile::tempdir().unwrap();
    let grok = bin.path().join("grok");
    write_cli(&grok, 0o755);
    set_env(bin.path(), &empty_dir);
    assert_eq!(native_cli_executable(&ProviderId::Grok), Some(grok.clone()));

    // PATH is searched before HOME: both hold `grok`, PATH's copy is chosen.
    let home = tempfile::tempdir().unwrap();
    write_cli(&home.path().join(".local/bin/grok"), 0o755);
    set_env(bin.path(), home.path());
    assert_eq!(native_cli_executable(&ProviderId::Grok), Some(grok));

    // Empty PATH falls back to `$HOME/.local/bin`.
    let cursor = home.path().join(".local/bin/cursor-agent");
    write_cli(&cursor, 0o755);
    set_env(&empty_dir, home.path());
    assert_eq!(native_cli_executable(&ProviderId::Cursor), Some(cursor));

    // A file without the execute bit is not an executable, on PATH or in HOME.
    let plain = tempfile::tempdir().unwrap();
    write_cli(&plain.path().join("cursor-agent"), 0o644);
    let plain_home = tempfile::tempdir().unwrap();
    write_cli(&plain_home.path().join(".local/bin/cursor-agent"), 0o644);
    set_env(plain.path(), plain_home.path());
    assert_eq!(native_cli_executable(&ProviderId::Cursor), None);

    // A provider without a native CLI is None even when a binary of its name exists.
    write_cli(&bin.path().join("openai"), 0o755);
    set_env(bin.path(), home.path());
    assert_eq!(native_cli_executable(&ProviderId::OpenAi), None);

    match saved_path {
        Some(value) => std::env::set_var("PATH", value),
        None => std::env::remove_var("PATH"),
    }
    match saved_home {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
}
