//! A duplicate daemon must exit before opening or recovering shared stores.
use std::net::TcpListener;
use std::process::Command;

#[test]
fn shared_session_store_is_exclusive_across_listener_addresses() {
    use fs2::FileExt;
    use std::fs::OpenOptions;

    let fixture = tempfile::tempdir().unwrap();
    let config = fixture.path().join("config");
    let store = config.join("sessions");
    std::fs::create_dir_all(&store).unwrap();
    #[cfg(unix)]
    let contender = fixture.path().join("contender");
    #[cfg(unix)]
    {
        std::fs::rename(&store, fixture.path().join("store")).unwrap();
        for root in [&config, &contender] {
            std::fs::create_dir_all(root).unwrap();
            std::os::unix::fs::symlink(fixture.path().join("store"), root.join("sessions"))
                .unwrap();
        }
    }
    #[cfg(not(unix))]
    let contender = config.clone();
    let custody = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(store.join("sessions.lock"))
        .unwrap();
    custody.lock_exclusive().unwrap();

    // The custody holder may have live work. A competing daemon must leave
    // its unfinished marker untouched, not just refuse an empty store.
    let session_id = uuid::Uuid::new_v4();
    let bucket = config.join("sessions/legacy");
    std::fs::create_dir_all(&bucket).unwrap();
    let session_path = bucket.join(format!("{session_id}.json"));
    let live_session = serde_json::to_vec(&serde_json::json!({
        "id": session_id,
        "created_ms": 1,
        "updated_ms": 1,
        "model": "fake-ok",
        "provider": "fake",
        "messages": [],
        "last_turn_status": "running",
        "durable_turn": {
            "request_id": uuid::Uuid::new_v4(),
            "started_ms": 1,
            "prompt": "live work"
        }
    }))
    .unwrap();
    std::fs::write(&session_path, &live_session).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"))
        .env_clear()
        .env("HOME", fixture.path())
        .env("USERPROFILE", fixture.path())
        .env("OCEAN_CONFIG_DIR", &contender)
        .env("OCEAN_BIND", "127.0.0.1:0")
        .env("OCEAN_UNSUPERVISED", "1")
        .env("GIT_CEILING_DIRECTORIES", fixture.path().parent().unwrap())
        .current_dir(fixture.path())
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "second daemon unexpectedly started"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("session store already owned"),
        "got: {stderr}"
    );
    assert_eq!(
        std::fs::read(&session_path).unwrap(),
        live_session,
        "second daemon interrupted live work"
    );
}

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
