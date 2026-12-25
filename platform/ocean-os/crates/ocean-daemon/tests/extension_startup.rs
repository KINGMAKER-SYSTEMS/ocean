//! The real daemon and its extensions. It starts and runs a turn whatever its
//! extension folder holds, leaves no extension files where no extension was
//! ever installed, and does what `ocean extension` asks on its machine.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Command, ExitCode, Output},
    time::Duration,
};

use clap::Parser;
use fixture_daemon::{fixture_root, serve_one_turn, start, Daemon};
use serde_json::Value;

const RECOVERY_FAILED: &str = "extension registry startup recovery failed";

#[tokio::test]
async fn a_malformed_journal_does_not_keep_the_daemon_from_serving() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let extensions = root.join("config/extensions");
    std::fs::create_dir_all(extensions.join("transactions")).unwrap();
    std::fs::write(extensions.join(".state.lock"), "").unwrap();
    let journal = extensions.join(format!("transactions/{}.json", uuid::Uuid::new_v4()));
    std::fs::write(&journal, "{malformed").unwrap();

    let log = serve_one_turn(&root, |_| ()).await;
    let warning = log.lines().find(|line| line.contains(RECOVERY_FAILED));
    let warning = warning.unwrap_or_else(|| panic!("no recovery warning in {log}"));
    assert!(warning.contains("registry_recovery_required"), "{warning}");
    assert_eq!(std::fs::read(&journal).unwrap(), b"{malformed");
}

#[tokio::test]
async fn a_daemon_without_extensions_creates_no_extension_files() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let log = serve_one_turn(&root, |_| ()).await;
    assert!(!log.contains(RECOVERY_FAILED), "{log}");
    let created: Vec<_> = std::fs::read_dir(root.join("config"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("extensions"))
        .collect();
    assert!(created.is_empty(), "{created:?}");
}

/// Set for a process of this test that runs `ocean extension` with these arguments.
const ARGUMENTS: &str = "OCEAN_TEST_EXTENSION_ARGUMENTS";

/// Not a test of its own: what that process does.
#[test]
fn ocean_extension() {
    #[derive(Parser)]
    struct Ocean {
        #[arg(long)]
        url: String,
        #[command(subcommand)]
        command: ocean_cli::Command,
    }
    let Ok(arguments) = std::env::var(ARGUMENTS) else {
        return;
    };
    let ocean = Ocean::parse_from(arguments.lines());
    let code = ocean_cli::run(ocean.command, &ocean.url, None, None).unwrap();
    assert_eq!(code, ExitCode::SUCCESS);
}

/// Runs `ocean extension` for `daemon`, whose folder is `root`.
fn extension(root: &Path, daemon: &Daemon, args: &[&str]) -> Output {
    let arguments = [&["ocean", "--url", &daemon.base, "extension"], args].concat();
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "ocean_extension", "--nocapture"])
        .env("HOME", root)
        .env("OCEAN_CONFIG_DIR", root.join("config"))
        .env(ARGUMENTS, arguments.join("\n"))
        .output()
        .unwrap()
}

/// [`extension`], which has to succeed, and the daemon's answer.
fn extension_json(root: &Path, daemon: &Daemon, args: &[&str]) -> Value {
    let output = extension(root, daemon, args);
    assert!(output.status.success(), "{args:?}: {output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    // The test harness writes around it.
    let json = &stdout[stdout.find('{').unwrap()..=stdout.rfind('}').unwrap()];
    serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}: {stdout}"))
}

/// Trusts the installed `digest` as the preview shows it.
fn trust(root: &Path, daemon: &Daemon, digest: &str) {
    let mut trust = vec!["trust", "example.noop", "--digest", digest];
    trust.extend(["--ack-native-process", "lifecycle"]);
    let preview = extension_json(root, daemon, &trust);
    let confirmation = preview["preview"]["confirmation"].as_str().unwrap();
    trust.extend(["--confirm-grant-diff", confirmation]);
    extension_json(root, daemon, &trust);
}

/// Enables the package and returns the process of its healthy service.
async fn enable(root: &Path, daemon: &Daemon) -> libc::pid_t {
    extension_json(root, daemon, &["enable", "example.noop"]);
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let status = daemon.get("/v1/extensions/example.noop/status").await;
            let service = status.unwrap()["services"][0].take();
            if service["state"] == "healthy" {
                break service["pid"].as_i64().unwrap() as libc::pid_t;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the service never became healthy")
}

fn write_package(folder: &Path, version: &str) {
    std::fs::create_dir(folder).unwrap();
    let manifest = format!(
        r#"schema_version = 1
id = "example.noop"
name = "Noop"
version = "{version}"
min_ocean_version = "0.1.0"

[[services]]
id = "lifecycle"
entry = "service"
events = []
restart = "on-failure"
"#
    );
    std::fs::write(folder.join("ocean-extension.toml"), manifest).unwrap();
    let service = folder.join("service");
    let script = include_str!("fixtures/extension-registry/lifecycle-service.sh");
    std::fs::write(&service, script).unwrap();
    std::fs::set_permissions(&service, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn runs(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 delivers nothing.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// The daemon made the key and sees who calls. That is all a terminal on its
/// machine needs, and the extension ends with the daemon.
#[tokio::test]
async fn a_local_terminal_changes_extensions_with_the_commands_of_ocean() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    write_package(&root.join("first"), "1.0.0");
    write_package(&root.join("second"), "2.0.0");
    std::fs::create_dir(root.join("broken")).unwrap();
    let folder = |name: &str| root.join(name).to_str().unwrap().to_owned();
    let mut daemon = start(&root, |_| ()).await;

    let install = ["install", "--path", &folder("first")];
    let installed = extension_json(&root, &daemon, &install);
    let first = installed["mutation"]["digest"].as_str().unwrap();
    trust(&root, &daemon, first);
    let pid = enable(&root, &daemon).await;
    assert!(runs(pid));

    // An update that fails leaves the old version, which can run on.
    extension_json(&root, &daemon, &["disable", "example.noop"]);
    assert!(!runs(pid), "disable answered before the service was gone");
    let update = ["update", "example.noop", "--path", &folder("broken")];
    let failed = extension(&root, &daemon, &update);
    assert!(!failed.status.success(), "{failed:?}");
    let said = String::from_utf8_lossy(&failed.stderr);
    assert!(
        said.contains("The previous version is still installed"),
        "{said}"
    );
    enable(&root, &daemon).await;
    extension_json(&root, &daemon, &["disable", "example.noop"]);

    let update = ["update", "example.noop", "--path", &folder("second")];
    let updated = extension_json(&root, &daemon, &update);
    assert_ne!(updated["mutation"]["digest"], first);
    extension_json(&root, &daemon, &["remove", "example.noop"]);
    let list = extension_json(&root, &daemon, &["list"]);
    assert_eq!(list["extensions"], serde_json::json!([]), "{list}");

    extension_json(&root, &daemon, &install);
    trust(&root, &daemon, first);
    let pid = enable(&root, &daemon).await;
    let ended = daemon.stop().await;
    assert!(ended.success(), "{ended}");
    assert!(!runs(pid), "the service outlived the daemon");
}
