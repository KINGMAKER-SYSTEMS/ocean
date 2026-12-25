//! The daemon's program in the role that takes a document apart for `read`.
#![cfg(unix)]

use std::fs::File;
use std::net::TcpListener;
use std::process::Command;

#[test]
fn the_daemon_takes_a_document_apart_and_never_boots() {
    // An occupied port: a daemon that tried to boot would fail to bind.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let folder = tempfile::tempdir().unwrap();
    let notebook = folder.path().join("a.ipynb");
    let cell = r#"{"cells": [{"cell_type": "code", "source": ["1 + 1"]}]}"#;
    std::fs::write(&notebook, cell).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"))
        .args(["--read-document", "notebook", "536870912", "10000"])
        .env_clear()
        .env("HOME", folder.path())
        .env("OCEAN_CONFIG_DIR", folder.path().join("config"))
        .env("OCEAN_BIND", listener.local_addr().unwrap().to_string())
        .current_dir(folder.path())
        .stdin(File::open(&notebook).unwrap())
        .output()
        .unwrap();
    let text = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.ends_with("\n[cell 1, code]\n1 + 1\n"), "{text}");
    assert!(!folder.path().join("config").exists());
}
