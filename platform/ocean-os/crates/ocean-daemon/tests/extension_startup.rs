//! The real daemon and its extensions. It starts and runs a turn whatever its
//! extension folder holds, leaves no extension files where no extension was
//! ever installed, and does what `ocean extension` asks on its machine.
#![cfg(unix)]

mod fixture_daemon;

use std::{
    path::{Path, PathBuf},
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

fn extension_json(root: &Path, daemon: &Daemon, args: &[&str]) -> Value {
    answer(extension(root, daemon, args))
}

/// What the daemon answered to a command, which has to succeed.
fn answer(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    // The test harness writes around it.
    let json = &stdout[stdout.find('{').unwrap()..=stdout.rfind('}').unwrap()];
    serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}: {stdout}"))
}

const ID: &str = "example.turn-counter";
const EXAMPLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/examples/extensions/turn-counter"
);

/// Installs `folder` and returns the digest of what is installed now.
fn install(root: &Path, daemon: &Daemon, folder: &Path) -> String {
    let folder = folder.to_str().unwrap();
    let installed = extension_json(root, daemon, &["install", "--path", folder]);
    installed["mutation"]["digest"].as_str().unwrap().to_owned()
}

/// Trusts the installed `digest`, with these `grants`, as the preview shows it.
fn trust(root: &Path, daemon: &Daemon, digest: &str, grants: &[&str]) {
    let mut trust = vec!["trust", ID, "--digest", digest];
    trust.extend(["--ack-native-process", "counter"]);
    trust.extend(grants);
    let preview = extension_json(root, daemon, &trust);
    let confirmation = preview["preview"]["confirmation"].as_str().unwrap();
    trust.extend(["--confirm-grant-diff", confirmation]);
    extension_json(root, daemon, &trust);
}

/// The process of the package's service, once that is healthy.
async fn healthy(daemon: &Daemon) -> libc::pid_t {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let status = daemon.get(&format!("/v1/extensions/{ID}/status")).await;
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

/// A copy of the example whose files `edit` may change. Every edit has to change
/// something.
fn copy_example(folder: &Path, edit: impl Fn(&str, String) -> String) {
    std::fs::create_dir(folder).unwrap();
    let mut edited = false;
    for name in ["ocean-extension.toml", "counter"] {
        let copy = folder.join(name);
        // This keeps the mode, and with it that the service can be run.
        std::fs::copy(Path::new(EXAMPLE).join(name), &copy).unwrap();
        let text = std::fs::read_to_string(&copy).unwrap();
        let new = edit(name, text.clone());
        edited |= new != text;
        std::fs::write(&copy, new).unwrap();
    }
    assert!(edited, "the example no longer has what this edits");
}

/// Puts `folder` in the place of the installed version.
fn update(root: &Path, daemon: &Daemon, folder: &Path) -> Output {
    let folder = folder.to_str().unwrap();
    extension(root, daemon, &["update", ID, "--path", folder])
}

fn runs(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 delivers nothing.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn data(root: &Path) -> PathBuf {
    root.join("config/extensions/state").join(ID).join("data")
}

/// Waits until the example has counted `turns` turns, and no more.
async fn counted(root: &Path, turns: u32) {
    let file = data(root).join("turns");
    let count = || -> u32 {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        text.split(' ').next().unwrap().parse().unwrap_or(0)
    };
    let reached = tokio::time::timeout(Duration::from_secs(60), async {
        while count() < turns {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    reached.await.expect("a turn was not counted");
    assert_eq!(count(), turns);
}

/// The whole life of the example that people are told to copy, with the commands
/// of its README and the key that the daemon made.
#[tokio::test]
async fn the_example_counts_turns_from_its_install_to_its_removal() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let example = Path::new(EXAMPLE);
    let next = root.join("next");
    copy_example(&next, |_, text| text.replace("\"1.0.0\"", "\"2.0.0\""));
    let broken = root.join("broken");
    std::fs::create_dir(&broken).unwrap();
    let mut daemon = start(&root, |_| ()).await;

    let first = install(&root, &daemon, example);
    trust(&root, &daemon, &first, &[]);
    assert!(!data(&root).exists(), "it ran before it was switched on");
    daemon.turn(&root).await;
    extension_json(&root, &daemon, &["enable", ID]);
    let crashed = healthy(&daemon).await;
    daemon.turn(&root).await;
    counted(&root, 1).await;

    // After a crash it starts again by itself and counts no turn twice.
    // SAFETY: this is the running service of this test.
    assert_eq!(unsafe { libc::kill(crashed, libc::SIGKILL) }, 0);
    let gone = tokio::time::timeout(Duration::from_secs(60), async {
        while runs(crashed) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    gone.await.expect("Ocean never noticed");
    let pid = healthy(&daemon).await;
    daemon.turn(&root).await;
    counted(&root, 2).await;

    // Off, it misses a turn. An update that fails leaves it as it was, so it can be
    // switched on again and goes on from its count.
    extension_json(&root, &daemon, &["disable", ID]);
    assert!(!runs(pid), "disable answered before the service was gone");
    daemon.turn(&root).await;
    let failed = update(&root, &daemon, &broken);
    assert!(!failed.status.success(), "{failed:?}");
    let said = String::from_utf8_lossy(&failed.stderr);
    assert!(
        said.contains("The previous version is still installed"),
        "{said}"
    );
    extension_json(&root, &daemon, &["enable", ID]);
    healthy(&daemon).await;
    daemon.turn(&root).await;
    counted(&root, 3).await;

    // The next version finds the count, once it is trusted and switched on.
    extension_json(&root, &daemon, &["disable", ID]);
    let updated = answer(update(&root, &daemon, &next));
    let second = updated["mutation"]["digest"].as_str().unwrap();
    assert_ne!(second, first);
    trust(&root, &daemon, second, &[]);
    extension_json(&root, &daemon, &["enable", ID]);
    let pid = healthy(&daemon).await;
    daemon.turn(&root).await;
    counted(&root, 4).await;

    // It ends with the daemon and starts with the next one.
    let ended = daemon.stop().await;
    assert!(ended.success(), "{ended}");
    assert!(!runs(pid), "the service outlived the daemon");
    let daemon = start(&root, |_| ()).await;
    healthy(&daemon).await;
    daemon.turn(&root).await;
    counted(&root, 5).await;

    // A removal keeps the count for the next install, but not the trust.
    extension_json(&root, &daemon, &["disable", ID]);
    extension_json(&root, &daemon, &["remove", ID]);
    assert_eq!(install(&root, &daemon, example), first);
    let untrusted = extension(&root, &daemon, &["enable", ID]);
    assert!(!untrusted.status.success(), "{untrusted:?}");
    trust(&root, &daemon, &first, &[]);
    extension_json(&root, &daemon, &["enable", ID]);
    healthy(&daemon).await;
    daemon.turn(&root).await;
    counted(&root, 6).await;

    extension_json(&root, &daemon, &["disable", ID]);
    extension_json(&root, &daemon, &["remove", ID, "--purge-state"]);
    assert!(!data(&root).exists());
    let list = extension_json(&root, &daemon, &["list"]);
    assert_eq!(list["extensions"], serde_json::json!([]), "{list}");
    daemon.turn(&root).await;
}

/// A daemon that is killed leaves the temp folder of the running service behind. That
/// must not keep anybody from removing the extension later.
#[tokio::test]
async fn an_extension_can_be_removed_after_its_daemon_was_killed() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let daemon = start(&root, |_| ()).await;
    let digest = install(&root, &daemon, Path::new(EXAMPLE));
    trust(&root, &daemon, &digest, &[]);
    extension_json(&root, &daemon, &["enable", ID]);
    healthy(&daemon).await;
    // This kills it.
    drop(daemon);

    let daemon = start(&root, |_| ()).await;
    healthy(&daemon).await;
    extension_json(&root, &daemon, &["disable", ID]);
    let state = root.join("config/extensions/state").join(ID);
    let left = std::fs::read_dir(state.join("tmp/counter")).unwrap();
    assert_eq!(left.count(), 1, "the killed daemon left its folder");
    let removed = extension_json(&root, &daemon, &["remove", ID, "--purge-state"]);
    assert_eq!(removed["mutation"]["reap"], "not_required", "{removed}");
    assert!(!state.exists());
}

/// Every file below `folder` that has `text` in it, apart from the copies of Ocean's
/// own program that its delete guard keeps.
fn files_with(folder: &Path, text: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() && entry.file_name() != "delete-guard" {
            found.extend(files_with(&entry.path(), text));
        } else if kind.is_file() {
            let bytes = std::fs::read(entry.path()).unwrap();
            if String::from_utf8_lossy(&bytes).contains(text) {
                found.push(entry.path());
            }
        }
    }
    found
}

/// The registry names the variable that holds the secret. Its value goes to the
/// service alone, also when the service prints it and the daemon logs all it can.
#[tokio::test]
async fn a_secret_reaches_its_service_and_no_file_or_log_of_the_daemon() {
    const SOURCE: &str = "OCEAN_TEST_EXTENSION_SECRET";
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let secret = format!("secret-{}", uuid::Uuid::new_v4());
    let outside = tempfile::tempdir().unwrap();
    let expected = outside.path().join("expected");
    std::fs::write(&expected, &secret).unwrap();
    let package = root.join("package");
    copy_example(&package, |name, text| match name {
        "counter" => text.replacen(
            "set -eu\n",
            &format!(
                r#"set -eu
[ "$TOKEN" = "$(cat '{}')" ]
[ -z "${{{SOURCE}+set}}" ]
echo "the token is $TOKEN" >&2
touch "$HOME/has-the-token"
"#,
                expected.display()
            ),
            1,
        ),
        _ => {
            text + &format!(
                "[services.capabilities]\nenv = [\"TOKEN\"]\nsecrets = [\"env:{SOURCE}\"]\n"
            )
        }
    });
    let mut daemon = start(&root, |command| {
        // `trace` alone leaves Ocean's own crates at `info`.
        let everything = ["extension_service", "extension_registry", "turn_log"]
            .map(|module| format!("ocean_daemon::{module}=trace"));
        let everything = format!("trace,{}", everything.join(","));
        command.env(SOURCE, &secret).env("RUST_LOG", everything);
    })
    .await;

    let digest = install(&root, &daemon, &package);
    let reference = format!("env:{SOURCE}");
    let binding = format!("counter:TOKEN={reference}");
    let mut grants = vec!["--grant-env", "TOKEN", "--grant-secret", &reference];
    grants.extend(["--bind-secret", &binding]);
    trust(&root, &daemon, &digest, &grants);
    extension_json(&root, &daemon, &["enable", ID]);
    healthy(&daemon).await;
    assert!(data(&root).join("has-the-token").exists());
    daemon.turn(&root).await;
    counted(&root, 1).await;
    for args in [
        &["list"][..],
        &["inspect", ID],
        &["doctor", ID],
        &["status", ID],
    ] {
        let answer = extension_json(&root, &daemon, args);
        assert!(!answer.to_string().contains(&secret), "{answer}");
    }
    assert!(daemon.stop().await.success());

    let named = files_with(&root, SOURCE);
    assert!(named.contains(&root.join("config/extensions/service-grants.json")));
    let log = std::fs::read_to_string(root.join("daemon.log")).unwrap();
    assert!(log.contains("TRACE"), "the daemon did not log all it can");
    assert_eq!(files_with(&root, &secret), Vec::<PathBuf>::new());
}
