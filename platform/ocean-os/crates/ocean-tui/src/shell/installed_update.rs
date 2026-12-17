use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use semver::Version;
use serde::Deserialize;

use super::client::DaemonHealth;

const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

#[derive(Default)]
pub(super) struct CheckSchedule {
    next: Option<Instant>,
}

impl CheckSchedule {
    pub(super) fn due(&mut self, now: Instant) -> bool {
        if self.next.is_some_and(|next| now < next) {
            return false;
        }
        self.next = Some(now + CHECK_INTERVAL);
        true
    }
}

pub(super) struct RunningBuild {
    revision: &'static str,
    installation: Installation,
}

enum Installation {
    Package { marker: PathBuf, version: Version },
    Native { link: PathBuf, built: SystemTime },
}

#[derive(Deserialize)]
struct PackageMarker {
    name: String,
    version: String,
}

fn package_version(marker: &Path) -> Option<Version> {
    let package: PackageMarker = serde_json::from_slice(&fs::read(marker).ok()?).ok()?;
    if package.name != "@kingmaker-systems/ocean" {
        return None;
    }
    Version::parse(&package.version).ok()
}

impl RunningBuild {
    pub(super) fn detect() -> Option<Self> {
        let revision = env!("OCEAN_BUILD_REVISION");
        let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
        let marker = executable.parent()?.parent()?.join("package.json");
        let installation = if package_version(&marker).is_some() {
            Installation::Package {
                marker,
                version: Version::parse(env!("OCEAN_RELEASE_VERSION")).ok()?,
            }
        } else {
            Installation::Native {
                link: PathBuf::from(std::env::var_os("HOME")?).join(".local/bin/ocean"),
                built: executable.metadata().ok()?.modified().ok()?,
            }
        };
        Some(Self {
            revision,
            installation,
        })
    }

    pub(super) fn notice(&self, daemon: Option<&DaemonHealth>) -> Option<String> {
        if !is_revision(self.revision) {
            return None;
        }
        let label = match &self.installation {
            Installation::Package { marker, version } => {
                let installed = package_version(marker)?;
                if !installed.cmp_precedence(version).is_gt() {
                    return None;
                }
                installed.to_string()
            }
            Installation::Native { link, built } => {
                let target = link.canonicalize().ok()?;
                let metadata = target.metadata().ok()?;
                let installed = target.file_name()?.to_str()?.strip_prefix("ocean-")?;
                // Native artifact names hold abbreviated commit IDs. Modification
                // times order the immutable artifacts without needing a checkout.
                if !is_revision(installed)
                    || self.revision.starts_with(installed)
                    || !metadata.is_file()
                    || metadata.modified().ok()? <= *built
                {
                    return None;
                }
                daemon
                    .filter(|health| {
                        health.revision.as_deref().is_some_and(|revision| {
                            is_revision(revision) && revision.starts_with(installed)
                        })
                    })
                    .and_then(|health| Version::parse(health.release.as_deref()?).ok())
                    .map_or_else(|| installed.to_owned(), |version| version.to_string())
            }
        };
        Some(format!(
            "Ocean {label} is installed. Restart Ocean to use it."
        ))
    }
}

fn is_revision(value: &str) -> bool {
    (12..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = "1111111111111111111111111111111111111111";
    const UPDATE: &str = "2222222222222222222222222222222222222222";
    const NOTICE: &str = "Ocean 0.2.4 is installed. Restart Ocean to use it.";

    fn health(revision: &str) -> DaemonHealth {
        serde_json::from_value(serde_json::json!({
            "ok": true, "service": "ocean-daemon", "version": "0.1.0", "backend": "test",
            "revision": revision, "release": "0.2.4"
        }))
        .unwrap()
    }

    fn write_marker(marker: &Path, version: &str) {
        fs::write(
            marker,
            serde_json::json!({"name": "@kingmaker-systems/ocean", "version": version}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn is_revision_accepts_12_to_64_hex_chars() {
        assert!(is_revision(&"a".repeat(12)));
        assert!(is_revision("0123456789ab"));
        assert!(is_revision(RUNNING));
        assert!(is_revision(&"f".repeat(64)));
        assert!(is_revision("AbCdEf0123456789aBcDeF0123456789AbCdEf01"));
    }

    #[test]
    fn is_revision_rejects_bad_length_or_characters() {
        assert!(!is_revision(&"a".repeat(11)));
        assert!(!is_revision(&"a".repeat(65)));
        assert!(!is_revision(""));
        assert!(!is_revision(&format!("{}g", "a".repeat(39))));
        assert!(!is_revision(&format!("{} ", "a".repeat(39))));
    }

    fn marker_with(contents: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("package.json");
        fs::write(&marker, contents).unwrap();
        (dir, marker)
    }

    #[test]
    fn package_version_reads_the_ocean_package_marker() {
        let (_dir, marker) =
            marker_with(r#"{"name": "@kingmaker-systems/ocean", "version": "1.2.3"}"#);
        assert_eq!(package_version(&marker), Some(Version::new(1, 2, 3)));
    }

    #[test]
    fn package_version_rejects_other_packages_and_bad_markers() {
        let (_dir, marker) = marker_with(r#"{"name": "left-pad", "version": "1.2.3"}"#);
        assert_eq!(package_version(&marker), None);

        let (_dir, marker) =
            marker_with(r#"{"name": "@kingmaker-systems/ocean", "version": "not-semver"}"#);
        assert_eq!(package_version(&marker), None);

        let (_dir, marker) = marker_with("{ not json");
        assert_eq!(package_version(&marker), None);

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(package_version(&dir.path().join("package.json")), None);
    }

    #[test]
    fn rechecks_package_at_start_and_hourly() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("package.json");
        let running = RunningBuild {
            revision: RUNNING,
            installation: Installation::Package {
                marker: marker.clone(),
                version: Version::parse("0.2.3").unwrap(),
            },
        };
        let daemon = health(UPDATE);
        let mut schedule = CheckSchedule::default();
        let start = Instant::now();
        write_marker(&marker, "0.2.3");

        assert!(schedule.due(start));
        assert_eq!(running.notice(Some(&daemon)), None);

        write_marker(&marker, "0.2.4");
        assert!(!schedule.due(start + Duration::from_secs(3599)));
        assert!(schedule.due(start + Duration::from_secs(3600)));
        assert_eq!(running.notice(Some(&daemon)).as_deref(), Some(NOTICE));
        assert!(!schedule.due(start + Duration::from_secs(3600)));
        assert!(schedule.due(start + Duration::from_secs(7200)));

        write_marker(&marker, "unknown");
        assert_eq!(running.notice(Some(&daemon)), None);
    }

    #[cfg(unix)]
    #[test]
    fn native_link_must_point_to_a_newer_known_build() {
        use std::{fs::FileTimes, os::unix::fs::symlink};

        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("ocean");
        let current = dir.path().join("current");
        symlink(&current, &link).unwrap();
        let built = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let make_artifact = |name: &str, modified: SystemTime| {
            let artifact = dir.path().join(format!("ocean-{name}"));
            fs::File::create(&artifact)
                .unwrap()
                .set_times(FileTimes::new().set_modified(modified))
                .unwrap();
            if current.symlink_metadata().is_ok() {
                fs::remove_file(&current).unwrap();
            }
            symlink(artifact, &current).unwrap();
        };
        let mut running = RunningBuild {
            revision: RUNNING,
            installation: Installation::Native { link, built },
        };
        let daemon = health(UPDATE);
        let newer = built + Duration::from_secs(1);

        make_artifact(&RUNNING[..12], newer);
        assert_eq!(running.notice(Some(&daemon)), None);

        make_artifact("unknown", newer);
        assert_eq!(running.notice(Some(&daemon)), None);

        make_artifact(&UPDATE[..12], built - Duration::from_secs(1));
        assert_eq!(running.notice(Some(&daemon)), None);

        make_artifact(&UPDATE[..12], newer);
        assert_eq!(running.notice(Some(&daemon)).as_deref(), Some(NOTICE));
        assert_eq!(
            running.notice(None).as_deref(),
            Some("Ocean 222222222222 is installed. Restart Ocean to use it.")
        );
        running.revision = UPDATE;
        assert_eq!(running.notice(Some(&daemon)), None);
        running.revision = "unknown";
        assert_eq!(running.notice(Some(&daemon)), None);
    }
}
