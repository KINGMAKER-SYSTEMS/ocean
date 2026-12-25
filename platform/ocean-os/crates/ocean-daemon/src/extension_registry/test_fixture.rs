//! A disposable config folder and local packages for registry tests outside
//! the writer's own module. A test that installs a package holds
//! `transaction::TEST_GATE_LOCK`.

use std::fs;
use std::path::{Path, PathBuf};

use super::read_locked_state;

pub(super) const ID: &str = "example.noop";

/// A service that speaks the whole protocol with shell builtins only. It logs
/// its starts and stops in its data folder.
pub(crate) const SERVICE: &str =
    include_str!("../../tests/fixtures/extension-registry/lifecycle-service.sh");

pub(super) struct Fixture {
    pub(super) config: tempfile::TempDir,
    sources: tempfile::TempDir,
    canary: PathBuf,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let sources = tempfile::tempdir().unwrap();
        let canary = sources.path().join("PACKAGE_CANARY_RAN");
        Self {
            config: tempfile::tempdir().unwrap(),
            sources,
            canary,
        }
    }

    pub(super) fn root(&self) -> PathBuf {
        self.config.path().join("extensions")
    }

    /// A package whose every executable, its one service included, is a canary.
    pub(super) fn package(&self, name: &str, id: &str, version: &str) -> String {
        use std::os::unix::fs::PermissionsExt;

        let dir = self.sources.path().join(name);
        fs::create_dir_all(dir.join("services")).unwrap();
        fs::create_dir_all(dir.join("hooks")).unwrap();
        fs::write(
            dir.join("ocean-extension.toml"),
            format!(
                "schema_version = 1\nid = \"{id}\"\nname = \"Noop\"\nversion = \"{version}\"\nmin_ocean_version = \"0.1.0\"\n\n[[services]]\nid = \"lifecycle\"\nentry = \"services/lifecycle\"\nevents = []\n"
            ),
        )
        .unwrap();
        for canary in ["services/lifecycle", "hooks/on-install", "run-me"] {
            let path = dir.join(canary);
            fs::write(
                &path,
                format!("#!/bin/sh\nprintf ran > '{}'\n", self.canary.display()),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir.to_str().unwrap().to_string()
    }

    /// The same package, but its service runs.
    pub(super) fn running_package(&self, name: &str, id: &str) -> String {
        self.package_with(name, id, "[]", SERVICE)
    }

    /// A package whose service is `script` and hears of `events`. It is restarted
    /// when a busy machine makes its first start fail.
    pub(super) fn package_with(&self, name: &str, id: &str, events: &str, script: &str) -> String {
        let path = self.package(name, id, "1.0.0");
        let dir = Path::new(&path);
        fs::write(dir.join("services/lifecycle"), script).unwrap();
        let manifest = dir.join("ocean-extension.toml");
        let text = fs::read_to_string(&manifest).unwrap();
        let text = text.replace("events = []", &format!("events = {events}"));
        fs::write(manifest, text + "restart = \"on-failure\"\n").unwrap();
        path
    }

    pub(super) fn revision(&self) -> u64 {
        read_locked_state(self.config.path())
            .unwrap()
            .snapshot
            .revision
    }

    pub(super) fn entries(&self, relative: &str) -> Vec<String> {
        fs::read_dir(self.root().join(relative))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn assert_no_canary_ran(&self) {
        assert!(!self.canary.exists(), "package code was executed");
    }
}
