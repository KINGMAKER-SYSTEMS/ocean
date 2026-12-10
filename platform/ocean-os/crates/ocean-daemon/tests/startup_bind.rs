//! A duplicate daemon must exit before opening or recovering shared stores.
use std::net::TcpListener;
use std::process::Command;

#[test]
fn occupied_port_fails_before_store_initialization() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let config = fixture.path().join("config");
    let rooms = fixture.path().join("rooms.db");
    let output = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"))
        .env_clear()
        .env("HOME", fixture.path())
        .env("USERPROFILE", fixture.path())
        .env("OCEAN_CONFIG_DIR", &config)
        .env("OCEAN_DB_PATH", &rooms)
        .env("OCEAN_BIND", listener.local_addr().unwrap().to_string())
        .env("OCEAN_UNSUPERVISED", "1")
        // TMPDIR may be inside the checkout. Do not discover an enclosing
        // repository above this otherwise neutral, disposable working dir.
        .env("GIT_CEILING_DIRECTORIES", fixture.path().parent().unwrap())
        .current_dir(fixture.path())
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "duplicate daemon unexpectedly started"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("binding daemon listener at"),
        "expected bind failure, got: {stderr}"
    );
    assert!(!rooms.exists(), "duplicate daemon opened the room store");
    assert!(
        !config.exists(),
        "duplicate daemon initialized durable state"
    );
}
