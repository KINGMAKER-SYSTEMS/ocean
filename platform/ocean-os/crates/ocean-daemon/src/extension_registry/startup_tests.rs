//! Startup recovery and its place in the daemon's start.

use std::collections::HashSet;
use std::fs;

use uuid::Uuid;

use super::test_fixture::{Fixture, ID};
use super::transaction::{CrashPoint, EnablementScope, RegistryWriter, TEST_GATE_LOCK};
use super::{read_locked_state, recover_at_startup};
use crate::extension_lifecycle::LifecycleDispatcher;

/// Install the fixture package, then die at `point` while disabling it.
fn interrupt_disable(fixture: &Fixture, writer: &RegistryWriter, point: CrashPoint) {
    if !fixture.root().exists() {
        let path = fixture.package("noop", ID, "1.0.0");
        writer
            .install(0, writer.acquire_local(&path).unwrap())
            .unwrap();
    }
    let revision = fixture.revision();
    writer.crash_at(Some(point));
    let error = writer
        .disable(ID, revision, EnablementScope::Global, &HashSet::new())
        .unwrap_err();
    assert_eq!(error.code, "simulated_crash");
    writer.crash_at(None);
}

/// A change interrupted after the commit point is finished and one interrupted
/// before it is undone, so the first reader sees one coherent generation.
#[tokio::test]
async fn startup_recovery_rolls_journals_forward_and_back_before_readers() {
    let _gate_guard = TEST_GATE_LOCK.lock().await;
    let fixture = Fixture::new();
    let writer = RegistryWriter::new(fixture.config.path().to_path_buf());

    interrupt_disable(&fixture, &writer, CrashPoint::AfterStateRename(0));
    assert!(read_locked_state(fixture.config.path()).is_err());
    recover_at_startup(fixture.config.path().to_path_buf()).await;
    assert_eq!(fixture.revision(), 2);
    assert!(fixture.entries("transactions").is_empty());

    interrupt_disable(&fixture, &writer, CrashPoint::AfterJournal);
    assert_eq!(fixture.entries("transactions").len(), 1);
    recover_at_startup(fixture.config.path().to_path_buf()).await;
    assert_eq!(fixture.revision(), 2);
    assert!(fixture.entries("transactions").is_empty());
    assert!(fixture.entries("staging").is_empty());
    fixture.assert_no_canary_ran();
}

/// On this current-thread runtime a recovery that was spawned or skipped would
/// still leave the mixed generation in place when the host returns.
#[tokio::test]
async fn start_extension_host_recovers_before_returning_a_supervisor() {
    let _gate_guard = TEST_GATE_LOCK.lock().await;
    let fixture = Fixture::new();
    let writer = RegistryWriter::new(fixture.config.path().to_path_buf());
    interrupt_disable(&fixture, &writer, CrashPoint::AfterStateRename(0));
    assert!(read_locked_state(fixture.config.path()).is_err());

    let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
    let supervisor =
        crate::start_extension_host(fixture.config.path(), lifecycle, HashSet::new()).await;
    // No yield since the host returned.
    assert_eq!(fixture.revision(), 2);
    assert!(fixture.entries("transactions").is_empty());
    supervisor.shutdown().await;
}

/// An interrupted change whose journal is damaged is neither finished nor
/// undone: the host still starts, and the registry stays unreadable.
#[tokio::test]
async fn a_damaged_journal_keeps_an_interrupted_change_closed() {
    let _gate_guard = TEST_GATE_LOCK.lock().await;
    let fixture = Fixture::new();
    let writer = RegistryWriter::new(fixture.config.path().to_path_buf());
    interrupt_disable(&fixture, &writer, CrashPoint::AfterStateRename(0));
    let journals = fixture.entries("transactions");
    assert_eq!(journals.len(), 1);
    let journal = fixture.root().join("transactions").join(&journals[0]);
    fs::write(&journal, "{malformed").unwrap();

    let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
    let supervisor =
        crate::start_extension_host(fixture.config.path(), lifecycle, HashSet::new()).await;
    assert!(read_locked_state(fixture.config.path()).is_err());
    assert_eq!(fs::read(&journal).unwrap(), b"{malformed");
    supervisor.shutdown().await;
    fixture.assert_no_canary_ran();
}

/// Recovery leaves no trace where no extension was ever installed, and still
/// removes the leftovers of an interrupted first install.
#[tokio::test]
async fn recovery_creates_nothing_without_an_extension() {
    let config = tempfile::tempdir().unwrap();
    let names = || {
        let mut names: Vec<_> = fs::read_dir(config.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    recover_at_startup(config.path().to_path_buf()).await;
    assert!(names().is_empty());
    fs::write(config.path().join("projects.json"), "[]").unwrap();
    recover_at_startup(config.path().to_path_buf()).await;
    assert_eq!(names(), ["projects.json"]);
    let missing = config.path().join("missing");
    recover_at_startup(missing.clone()).await;
    assert!(!missing.exists());

    let leftover = format!(".extensions-bootstrap-{}", Uuid::new_v4());
    fs::create_dir(config.path().join(&leftover)).unwrap();
    recover_at_startup(config.path().to_path_buf()).await;
    assert_eq!(names(), [".extensions-acquisition.lock", "projects.json"]);
}

/// Only a folder can be an interrupted first install. A file or a link by such
/// a name is not the writer's, alone or beside a real leftover.
#[tokio::test]
async fn recovery_keeps_files_and_links_with_a_leftover_name() {
    let config = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("note"), "keep").unwrap();
    let leftover = || {
        let name = format!(".extensions-bootstrap-{}", Uuid::new_v4());
        config.path().join(name)
    };
    let (file, link, folder) = (leftover(), leftover(), leftover());
    fs::write(&file, "keep").unwrap();
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    let kept = || {
        assert_eq!(fs::read(&file).unwrap(), b"keep");
        assert_eq!(fs::read_link(&link).unwrap(), outside.path());
        assert_eq!(fs::read(link.join("note")).unwrap(), b"keep");
    };

    recover_at_startup(config.path().to_path_buf()).await;
    kept();
    assert_eq!(fs::read_dir(config.path()).unwrap().count(), 2);

    fs::create_dir(&folder).unwrap();
    recover_at_startup(config.path().to_path_buf()).await;
    kept();
    assert!(!folder.exists());
}

/// `main` reaches the host through the awaited function above, on a live line,
/// before the router is served.
#[test]
fn daemon_main_awaits_the_extension_host_before_serving() {
    let source = include_str!("../main.rs");
    let body = &source[source.find("#[tokio::main]").expect("daemon main")..];
    let lines: Vec<&str> = body
        .lines()
        .filter(|line| {
            line.contains("start_extension_host(") && !line.contains("fn start_extension_host(")
        })
        .collect();
    assert_eq!(lines.len(), 1, "exactly one startup call: {lines:?}");
    let line = lines[0].trim_start();
    assert!(!line.starts_with("//"), "startup call is commented out");
    assert!(!line.contains("spawn"), "startup call must be awaited");
    let call = body.find(lines[0]).unwrap();
    let statement = &body[call..call + body[call..].find(';').unwrap()];
    assert!(statement.contains(".await"), "startup call must be awaited");
    assert!(!body[..call].contains("ExtensionSupervisor::new_with_lifecycle("));
    assert!(call < body.find("axum::serve(").expect("router is served"));

    // Ocean says that it started before it starts a service, and that it stops only
    // after it served its last request, so not when it crashed.
    let main = &body[..body.find("\n}\n").unwrap()];
    let only = |text: &str| {
        let found: Vec<_> = main.match_indices(text).map(|(at, _)| at).collect();
        assert_eq!(found.len(), 1, "{text}");
        found[0]
    };
    assert!(only("LifecycleSource::DaemonStarted") < call);
    let stopping = only(".stop_publication()");
    assert!(main.rfind("axum::serve(").unwrap() < stopping);
    assert!(stopping < only(" stop_extension_host(&"));

    let host = &source[source.find("async fn start_extension_host(").unwrap()..];
    let host = &host[..host.find("\n}\n").unwrap()];
    let recover = host.find("recover_at_startup(").expect("host recovers");
    let recover_line = host[..recover].rsplit('\n').next().unwrap();
    assert!(!recover_line.trim_start().starts_with("//") && !recover_line.contains("spawn"));
    assert!(recover < host.find("new_with_lifecycle(").unwrap());
}
