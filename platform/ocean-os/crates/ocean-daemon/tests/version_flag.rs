//! `ocean-daemon --version` prints the build revision and exits without
//! booting: the updater reads a fresh artifact's revision this way.
use std::net::TcpListener;
use std::process::Command;

fn is_rev(rev: &str) -> bool {
    let sha = rev.strip_suffix("-dirty").unwrap_or(rev);
    rev == "unknown" || (sha.len() == 12 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[test]
fn version_prints_the_build_revision_and_never_boots() {
    // An occupied port: a daemon that tried to boot would fail to bind.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let config = fixture.path().join("config");
    let rooms = fixture.path().join("rooms.db");
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"))
            .arg(flag)
            .env_clear()
            .env("HOME", fixture.path())
            .env("USERPROFILE", fixture.path())
            .env("OCEAN_CONFIG_DIR", &config)
            .env("OCEAN_DB_PATH", &rooms)
            .env("OCEAN_BIND", listener.local_addr().unwrap().to_string())
            .env("GIT_CEILING_DIRECTORIES", fixture.path().parent().unwrap())
            .current_dir(fixture.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag} failed: {output:?}");
        let stdout = String::from_utf8(output.stdout.clone()).unwrap();
        let rev = stdout
            .strip_prefix("ocean-daemon ")
            .and_then(|rest| rest.strip_suffix('\n'))
            .unwrap_or_else(|| panic!("unexpected {flag} output: {stdout:?}"));
        assert!(is_rev(rev), "{flag} printed {rev:?}, not a build revision");
        assert!(output.stderr.is_empty(), "{flag} logged: {output:?}");
    }
    assert!(!rooms.exists(), "--version opened the room store");
    assert!(!config.exists(), "--version initialized durable state");
}
