//! What a screen shows of the installed extensions: where each is on, how it is
//! doing, why, and the command for the next step.
//!
//! serde and serde_json only, and no `use crate::`, so a client outside this
//! workspace can include the file as it is.

use serde::{Deserialize, Serialize};

pub const NO_EXTENSIONS: &str = "No extensions installed";
pub const INSTALL_COMMAND: &str = "ocean extension install --path DIR";
pub const CHANGED_IN_TERMINAL: &str =
    "Extensions are changed in a terminal on the daemon's machine.";

/// The part of `GET /v1/extensions` that a screen needs. The web proxy hands on
/// these fields and no others.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionList {
    pub extensions: Vec<ListedExtension>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListedExtension {
    pub extension: ExtensionRecord,
    pub runtime: Vec<ServiceStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionRecord {
    pub id: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub digest: Option<String>,
    pub installed: bool,
    pub artifact_verified: bool,
    pub manifest_valid: bool,
    pub compatible: bool,
    pub trusted: bool,
    pub global_enabled: bool,
    pub projects: Vec<ProjectSetting>,
    pub resources: ExtensionServices,
}

/// A project with a setting of its own, which wins over the global one there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectSetting {
    pub id: String,
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionServices {
    pub services: Vec<ExtensionService>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionService {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub service_id: String,
    pub state: String,
    pub reason: Option<String>,
}

/// The list in the daemon's answer, or what to say without one. Every answer that
/// is not a list a screen can read comes from an older Ocean.
pub fn read_extensions(status: u16, body: &str) -> Result<Vec<ListedExtension>, &'static str> {
    const UNSUPPORTED: &str = "This daemon does not support extension listing";
    match status {
        200 => serde_json::from_str::<ExtensionList>(body)
            .map(|list| list.extensions)
            .map_err(|_| UNSUPPORTED),
        404 => Err(UNSUPPORTED),
        429 | 503 => Err("Being changed, try again"),
        401 | 403 => Err("The extensions are shown only on the computer that Ocean runs on"),
        500 => Err(
            "The daemon cannot read its extensions. Starting it again repairs a change \
                  that was cut off.",
        ),
        _ => Err("The daemon cannot be reached"),
    }
}

/// Of several services the worst state counts, and a later one here is worse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExtensionState {
    NotTrusted,
    Off,
    /// On, and without a service that could run.
    On,
    Healthy,
    Starting,
    Stopping,
    Impaired,
    Restarting,
    NotRunning,
    GivenUp,
}

impl ExtensionState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotTrusted => "not trusted",
            Self::Off => "trusted but off",
            Self::On => "on",
            Self::Healthy => "healthy",
            Self::Starting => "starting",
            Self::Stopping => "stopping",
            Self::Impaired => "running with a problem",
            Self::Restarting => "restarting",
            Self::NotRunning => "not running",
            Self::GivenUp => "stopped after repeated failures",
        }
    }

    /// Whether all is well, something is wrong, or neither.
    pub fn is_well(self) -> Option<bool> {
        match self {
            Self::On | Self::Healthy => Some(true),
            Self::NotTrusted | Self::Off | Self::Starting | Self::Stopping => None,
            Self::Impaired | Self::Restarting | Self::NotRunning | Self::GivenUp => Some(false),
        }
    }
}

/// One extension in the words of the screens.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionView {
    pub state: ExtensionState,
    pub reason: String,
    /// What the command below does.
    pub next: &'static str,
    pub command: String,
}

impl ListedExtension {
    pub fn title(&self) -> &str {
        self.extension.name.as_deref().unwrap_or(&self.extension.id)
    }

    /// Where it is on: `everywhere except Notes`.
    pub fn enabled_in(&self) -> String {
        let everywhere = self.extension.global_enabled;
        let others = self.extension.projects.iter();
        let others: Vec<_> = others
            .filter(|project| project.enabled != everywhere)
            .map(|project| project.name.as_str())
            .collect();
        match (everywhere, others.join(", ")) {
            (true, others) if others.is_empty() => "everywhere".into(),
            (true, others) => format!("everywhere except {others}"),
            (false, others) if others.is_empty() => "nowhere".into(),
            (false, others) => format!("in {others}"),
        }
    }

    pub fn view(&self) -> ExtensionView {
        let ExtensionRecord { id, trusted, .. } = &self.extension;
        let on = self.scopes_on();
        if !trusted || on.is_empty() {
            // It has to end before the package can be replaced or removed.
            if let Some(left) = self.runtime.first() {
                let what = match left.reason.as_deref() {
                    Some("cleanup_failed") => cause(left),
                    _ => "is stopping",
                };
                return ExtensionView {
                    state: ExtensionState::Stopping,
                    reason: format!("Service {} {what}.", left.service_id),
                    next: "See how it goes on",
                    command: format!("ocean extension status {id}"),
                };
            }
            return if *trusted {
                ExtensionView {
                    state: ExtensionState::Off,
                    reason: "It is not enabled.".into(),
                    next: "Turn it on",
                    command: format!("ocean extension enable {id}"),
                }
            } else {
                self.not_trusted()
            };
        }

        let services = self.extension.resources.services.iter();
        let services = services.map(|service| self.service(&service.id));
        // Of equally bad ones the first counts.
        let worst = services.rev().max_by_key(|(state, ..)| *state);
        let (state, reason, step) = worst.unwrap_or((
            ExtensionState::On,
            "It has no service that could run.".into(),
            Step::TurnOff,
        ));
        let each = |change: &str| {
            let scopes = on.iter();
            let commands = scopes.map(|scope| format!("ocean extension {change} {id}{scope}"));
            commands.collect::<Vec<_>>().join(" && ")
        };
        let (next, command) = match step {
            Step::TurnOff => ("Turn it off", each("disable")),
            // Only a disable in every scope makes the daemon forget the failures.
            Step::StartAgain => (
                "Start it again",
                format!("{} && {}", each("disable"), each("enable")),
            ),
            Step::Status => ("See how it goes on", format!("ocean extension status {id}")),
            Step::Inspect => (
                "See what it asks for and what the trust allows",
                format!("ocean extension inspect {id}"),
            ),
        };
        ExtensionView {
            state,
            reason,
            next,
            command,
        }
    }

    /// The options that name each scope it is on in.
    fn scopes_on(&self) -> Vec<String> {
        let projects = self.extension.projects.iter();
        let projects = projects.filter(|project| project.enabled);
        let projects = projects.map(|project| format!(" --project-id {}", project.id));
        let global = self.extension.global_enabled.then(String::new);
        global.into_iter().chain(projects).collect()
    }

    fn not_trusted(&self) -> ExtensionView {
        let extension = &self.extension;
        let id = &extension.id;
        let doctor = ("See what is wrong", format!("ocean extension doctor {id}"));
        let (reason, (next, command)) = match &extension.digest {
            Some(digest) if extension.installed => {
                if !extension.artifact_verified || !extension.manifest_valid {
                    ("Its files are damaged.", doctor)
                } else if !extension.compatible {
                    ("It needs a newer Ocean.", doctor)
                } else {
                    let trust = format!("ocean extension trust {id} --digest {digest}");
                    (
                        "Nobody has trusted this version yet.",
                        ("See what trusting it would allow", trust),
                    )
                }
            }
            _ => (
                "It is not installed; only its former settings are left.",
                ("Install it again", INSTALL_COMMAND.into()),
            ),
        };
        ExtensionView {
            state: ExtensionState::NotTrusted,
            reason: reason.into(),
            next,
            command,
        }
    }

    /// How a service of an extension that is trusted and on is doing.
    fn service(&self, id: &str) -> (ExtensionState, String, Step) {
        use ExtensionState::*;
        let status = self.runtime.iter().find(|status| status.service_id == id);
        let Some(status) = status else {
            let reason = format!(
                "Service {id} does not run yet. The trust may lack something that it needs."
            );
            return (NotRunning, reason, Step::Inspect);
        };
        let (state, what, more, step) = match status.state.as_str() {
            "healthy" => (Healthy, "is running", "", Step::TurnOff),
            "starting" => (Starting, "is starting", "", Step::Status),
            "stopping" => (Stopping, "is stopping", "", Step::Status),
            "degraded" => (Impaired, cause(status), "", Step::Status),
            "backoff" => (
                Restarting,
                cause(status),
                " The daemon starts it again by itself.",
                Step::Status,
            ),
            "circuit_open" => (
                GivenUp,
                cause(status),
                " It failed too often, so the daemon no longer starts it.",
                Step::StartAgain,
            ),
            "unsupported_platform" => (NotRunning, cause(status), "", Step::TurnOff),
            _ => (NotRunning, cause(status), "", Step::StartAgain),
        };
        (state, format!("Service {id} {what}.{more}"), step)
    }
}

enum Step {
    TurnOff,
    StartAgain,
    Status,
    Inspect,
}

/// The daemon's code for why a service is as it is, to follow `Service x`.
fn cause(status: &ServiceStatus) -> &'static str {
    match status.reason.as_deref().unwrap_or_default() {
        "environment_missing" => "needs an environment variable that the daemon does not have",
        "secret_missing" => "needs a secret that the daemon does not have",
        "invalid_environment" => "asks for an environment variable that is not allowed",
        "root_unavailable" => "cannot use its data folder",
        "spawn_failed" => "could not be started",
        "startup_timeout" => "was not ready in time",
        "protocol_violation" => "sent something that the daemon does not understand",
        "ping_timeout" => "stopped answering",
        "unexpected_exit" => "ended by itself",
        "shutdown" => "was stopped by the daemon",
        "cleanup_failed" => "could not be stopped completely",
        "external_unavailable" => "cannot reach something that it needs",
        "configuration_missing" => "lacks a setting",
        "rate_limited" => "is held back by a rate limit",
        "unsupported_platform" => "cannot run on the daemon's system",
        _ => "reports a problem without saying which",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// An extension as the daemon lists it: trusted and healthy everywhere.
    fn listed() -> Value {
        json!({
            "extension": {
                "id": "example.a",
                "state_revision": 7,
                "installed": true,
                "name": "Example",
                "version": "1.2.0",
                "digest": "sha256:ab",
                "source": {"kind": "local-path", "path": "/home/ada/example"},
                "artifact_verified": true,
                "manifest_valid": true,
                "compatible": true,
                "trusted": true,
                "global_enabled": true,
                "projects": [],
                "resources": {"services": [{"id": "main", "entry": "bin/main"}], "skills": []},
            },
            "runtime": [
                {"service_id": "main", "state": "healthy", "reason": null, "pid": 7},
            ],
        })
    }

    #[track_caller]
    fn read(row: Value) -> ListedExtension {
        let body = json!({"ok": true, "state_revision": 7, "extensions": [row]});
        read_extensions(200, &body.to_string()).unwrap().remove(0)
    }

    #[track_caller]
    fn check(row: &Value, label: &str, reason: &str, command: &str) {
        let view = read(row.clone()).view();
        assert_eq!(view.state.label(), label);
        assert_eq!(view.reason, reason);
        assert_eq!(view.command, command);
    }

    fn with_service(state: &str, reason: Value) -> Value {
        let mut row = listed();
        row["runtime"][0]["state"] = json!(state);
        row["runtime"][0]["reason"] = reason;
        row
    }

    const STATUS: &str = "ocean extension status example.a";
    const DISABLE: &str = "ocean extension disable example.a";
    const DISABLE_AND_ENABLE: &str =
        "ocean extension disable example.a && ocean extension enable example.a";

    #[test]
    fn each_state_of_a_service_has_its_words_and_its_next_command() {
        for (state, reason, label, text, command) in [
            (
                "starting",
                Value::Null,
                "starting",
                "Service main is starting.",
                STATUS,
            ),
            (
                "healthy",
                Value::Null,
                "healthy",
                "Service main is running.",
                DISABLE,
            ),
            (
                "degraded",
                json!("rate_limited"),
                "running with a problem",
                "Service main is held back by a rate limit.",
                STATUS,
            ),
            (
                "backoff",
                json!("unexpected_exit"),
                "restarting",
                "Service main ended by itself. The daemon starts it again by itself.",
                STATUS,
            ),
            (
                "circuit_open",
                json!("startup_timeout"),
                "stopped after repeated failures",
                "Service main was not ready in time. It failed too often, so the daemon no \
                 longer starts it.",
                DISABLE_AND_ENABLE,
            ),
            (
                "stopping",
                json!("shutdown"),
                "stopping",
                "Service main is stopping.",
                STATUS,
            ),
            (
                "inactive",
                json!("shutdown"),
                "not running",
                "Service main was stopped by the daemon.",
                DISABLE_AND_ENABLE,
            ),
            (
                "unhealthy",
                json!("secret_missing"),
                "not running",
                "Service main needs a secret that the daemon does not have.",
                DISABLE_AND_ENABLE,
            ),
            (
                "unsupported_platform",
                json!("unsupported_platform"),
                "not running",
                "Service main cannot run on the daemon's system.",
                DISABLE,
            ),
            (
                "a later state",
                json!("a later reason"),
                "not running",
                "Service main reports a problem without saying which.",
                DISABLE_AND_ENABLE,
            ),
        ] {
            check(&with_service(state, reason), label, text, command);
        }
    }

    #[test]
    fn trust_and_enablement_come_before_the_services() {
        let mut row = listed();
        row["runtime"] = json!([]);
        row["extension"]["global_enabled"] = json!(false);
        check(
            &row,
            "trusted but off",
            "It is not enabled.",
            "ocean extension enable example.a",
        );

        // Trusted or not, on or not: without trust it does nothing.
        for on in [true, false] {
            row["extension"]["trusted"] = json!(false);
            row["extension"]["global_enabled"] = json!(on);
            check(
                &row,
                "not trusted",
                "Nobody has trusted this version yet.",
                "ocean extension trust example.a --digest sha256:ab",
            );
        }

        let doctor = "ocean extension doctor example.a";
        for (flag, reason) in [
            ("compatible", "It needs a newer Ocean."),
            ("manifest_valid", "Its files are damaged."),
            ("artifact_verified", "Its files are damaged."),
        ] {
            row["extension"][flag] = json!(false);
            check(&row, "not trusted", reason, doctor);
        }
        // The daemon leaves out what it does not know.
        let extension = row["extension"].as_object_mut().unwrap();
        for key in ["name", "version", "digest"] {
            extension.remove(key);
        }
        extension["installed"] = json!(false);
        check(
            &row,
            "not trusted",
            "It is not installed; only its former settings are left.",
            INSTALL_COMMAND,
        );
        assert_eq!(read(row).title(), "example.a");
    }

    #[test]
    fn a_service_that_outlives_its_trust_or_its_scope_is_stopping() {
        for flag in ["trusted", "global_enabled"] {
            let mut row = listed();
            row["extension"][flag] = json!(false);
            check(&row, "stopping", "Service main is stopping.", STATUS);
            row["runtime"][0]["reason"] = json!("cleanup_failed");
            check(
                &row,
                "stopping",
                "Service main could not be stopped completely.",
                STATUS,
            );
        }
    }

    #[test]
    fn the_worst_service_speaks_for_the_extension() {
        let mut row = listed();
        row["extension"]["resources"]["services"] =
            json!([{"id": "main"}, {"id": "mail"}, {"id": "feed"}]);
        for id in ["mail", "feed"] {
            let status = json!({"service_id": id, "state": "backoff", "reason": "ping_timeout"});
            row["runtime"].as_array_mut().unwrap().push(status);
        }
        let reason = "Service mail stopped answering. The daemon starts it again by itself.";
        check(&row, "restarting", reason, STATUS);

        // The daemon says nothing about a service that the trust does not cover.
        row["runtime"].as_array_mut().unwrap().truncate(1);
        check(
            &row,
            "not running",
            "Service mail does not run yet. The trust may lack something that it needs.",
            "ocean extension inspect example.a",
        );

        row["extension"]["resources"]["services"] = json!([]);
        row["runtime"] = json!([]);
        check(&row, "on", "It has no service that could run.", DISABLE);
    }

    #[test]
    fn scopes_are_named_and_every_one_of_them_is_in_the_command() {
        let notes = json!({"id": "p-1", "name": "Notes", "enabled": true});
        let site = json!({"id": "p-2", "name": "Site", "enabled": true});
        let quiet = json!({"id": "p-3", "name": "Quiet", "enabled": false});
        for (global, projects, enabled_in) in [
            (true, json!([]), "everywhere"),
            (true, json!([notes, quiet]), "everywhere except Quiet"),
            (false, json!([quiet]), "nowhere"),
            (false, json!([notes, site, quiet]), "in Notes, Site"),
        ] {
            let mut row = listed();
            row["extension"]["global_enabled"] = json!(global);
            row["extension"]["projects"] = projects;
            assert_eq!(read(row).enabled_in(), enabled_in);
        }

        let mut row = with_service("circuit_open", json!("unexpected_exit"));
        row["extension"]["projects"] = json!([notes, quiet]);
        assert_eq!(
            read(row).view().command,
            "ocean extension disable example.a && \
             ocean extension disable example.a --project-id p-1 && \
             ocean extension enable example.a && \
             ocean extension enable example.a --project-id p-1"
        );
    }

    #[test]
    fn an_answer_without_a_list_says_why() {
        let unsupported = "This daemon does not support extension listing";
        let mut older = listed();
        older["extension"]
            .as_object_mut()
            .unwrap()
            .remove("projects");
        let older = json!({"ok": true, "extensions": [older]}).to_string();
        for (status, body, expected) in [
            (404, "", unsupported),
            (200, "<!doctype html>", unsupported),
            (200, older.as_str(), unsupported),
            (
                503,
                r#"{"error":"extension_state_busy"}"#,
                "Being changed, try again",
            ),
            (502, "daemon unreachable", "The daemon cannot be reached"),
            (504, "", "The daemon cannot be reached"),
            (
                403,
                r#"{"error":"not_allowed_from_device"}"#,
                "The extensions are shown only on the computer that Ocean runs on",
            ),
        ] {
            assert_eq!(read_extensions(status, body), Err(expected));
        }
        let broken = read_extensions(500, r#"{"error":"extension_state_unavailable"}"#);
        assert!(broken.unwrap_err().starts_with("The daemon cannot read"));
    }

    #[test]
    fn what_is_handed_on_has_no_path_and_reads_the_same() {
        let list = ExtensionList {
            extensions: vec![read(listed())],
        };
        let handed_on = serde_json::to_string(&list).unwrap();
        for private in ["/home/ada", "bin/main", "pid"] {
            assert!(!handed_on.contains(private), "{handed_on}");
        }
        assert_eq!(read_extensions(200, &handed_on), Ok(list.extensions));
    }
}
