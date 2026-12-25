//! `ocean extension install`, `trust`, `enable`, `disable`, `update` and
//! `remove`. The daemon makes the change. This asks for it once, never again, and
//! says what the answer proves.
//!
//! Only the daemon's JSON goes to stdout, and what it means goes to stderr. A fact
//! that the answer does not prove is `unknown` there, never a guess.
//!
//! The exit codes are 0 for a change that is done or a grant that was only shown, 1
//! for a refusal, 3 for a change that is saved while the daemon still works on it, 4
//! for a registry that needs repair and 5 for an outcome that is not proven.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::Subcommand;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::read;
use crate::{urlencoding, Daemon};

/// The contract fixes this text.
const TRUST_NOTICE: &str = "Applying confirmed trust may start newly granted services, restart \
changed services, or stop revoked services within already enabled package scopes. Trust does not \
create or widen enablement; disabled packages remain inert until separately enabled.";

#[derive(Debug, Subcommand)]
pub enum Change {
    /// Copy a package folder and record it. This grants nothing and runs nothing.
    Install {
        /// Folder with an `ocean-extension.toml`.
        #[arg(long, value_name = "DIR")]
        path: PathBuf,
    },
    /// Show what a grant would change, or save it with --confirm-grant-diff.
    Trust {
        id: String,
        /// The installed version that the grant is for.
        #[arg(long)]
        digest: String,
        /// Let the package read an environment variable (repeatable).
        #[arg(long, value_name = "NAME")]
        grant_env: Vec<String>,
        /// Let the package use a secret, such as `env:SOURCE` (repeatable).
        #[arg(long, value_name = "REF")]
        grant_secret: Vec<String>,
        /// Accept that a service runs with every right of the daemon's user (repeatable).
        #[arg(long, value_name = "SERVICE")]
        ack_native_process: Vec<String>,
        /// Give a service a secret as an environment variable (repeatable).
        #[arg(long, value_name = "SERVICE:TARGET=REF")]
        bind_secret: Vec<String>,
        /// Save the grant that was shown with this confirmation.
        #[arg(long, value_name = "HASH")]
        confirm_grant_diff: Option<String>,
    },
    /// Run a trusted package everywhere, or in one project.
    Enable {
        id: String,
        #[arg(long)]
        project_id: Option<Uuid>,
    },
    /// Stop a package everywhere, or in one project.
    Disable {
        id: String,
        #[arg(long)]
        project_id: Option<Uuid>,
    },
    /// Replace a package that is disabled everywhere. The new version is not trusted.
    Update {
        id: String,
        /// Folder with an `ocean-extension.toml`.
        #[arg(long, value_name = "DIR")]
        path: PathBuf,
    },
    /// Remove a package that is disabled everywhere.
    Remove {
        id: String,
        /// Delete its data too.
        #[arg(long)]
        purge_state: bool,
    },
}

impl Change {
    /// The method, the path below `/v1/extensions` and the body, which still lacks
    /// the revision.
    fn request(&self) -> anyhow::Result<(Method, String, Value)> {
        let of = |id: &str, action: &str| format!("/{}{action}", urlencoding(id));
        Ok(match self {
            Self::Install { path } => (
                Method::POST,
                "/install".to_owned(),
                json!({"source": source(path)?}),
            ),
            Self::Trust {
                id,
                digest,
                grant_env,
                grant_secret,
                ack_native_process,
                bind_secret,
                confirm_grant_diff,
            } => (
                Method::POST,
                of(id, "/trust"),
                json!({
                    "digest": digest,
                    "capabilities": {
                        "network": [],
                        "filesystem": [],
                        "env": grant_env,
                        "secrets": grant_secret,
                    },
                    "service_grants": service_grants(ack_native_process, bind_secret)?,
                    "confirm_grant_diff": confirm_grant_diff,
                }),
            ),
            Self::Enable { id, project_id } => (
                Method::POST,
                of(id, "/enable"),
                json!({"scope": scope(*project_id)}),
            ),
            Self::Disable { id, project_id } => (
                Method::POST,
                of(id, "/disable"),
                json!({"scope": scope(*project_id)}),
            ),
            Self::Update { id, path } => (
                Method::POST,
                of(id, "/update"),
                json!({"source": source(path)?}),
            ),
            Self::Remove { id, purge_state } => (
                Method::DELETE,
                of(id, ""),
                json!({"purge_state": purge_state}),
            ),
        })
    }
}

pub(crate) async fn run(daemon: &Daemon<'_>, change: Change) -> anyhow::Result<ExitCode> {
    let (method, path, mut body) = change.request()?;
    let list = format!("{}/v1/extensions", daemon.base);
    let url = reqwest::Url::parse(&format!("{list}{path}")).context("invalid daemon address")?;
    anyhow::ensure!(
        ocean_providers::is_loopback_url(&url),
        "extensions can only be changed on the daemon's own machine, at its loopback address"
    );
    let key_file = ocean_agent::config_dir_from_env().join(ocean_providers::OPERATOR_KEY_FILE);
    let key = ocean_providers::read_operator_key(&key_file)
        .with_context(|| format!("cannot read the operator key {}", key_file.display()))?;
    // The key goes to that address only, so neither a proxy nor a redirect may take it.
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    let (status, listed) = read(&client, &list).await?;
    let revision = listed["state_revision"].as_u64();
    let revision = revision.filter(|_| status.is_success()).with_context(|| {
        let error = &listed["error"];
        format!("the daemon did not list its extensions ({status}, {error}); nothing was sent")
    })?;
    body["expected_state_revision"] = json!(revision);
    let request = client.request(method, url).header("x-ocean-operator", key);
    let request = request.json(&body).build()?;
    if matches!(change, Change::Trust { .. }) {
        eprintln!("{TRUST_NOTICE}");
    }

    let answer = async {
        let response = client.execute(request).await?;
        let status = response.status().as_u16();
        reqwest::Result::Ok((status, response.bytes().await?))
    };
    let (status, body) = match answer.await {
        Ok((status, bytes)) => match serde_json::from_slice(&bytes) {
            Ok(body) => {
                // A closed pipe must not hide what became of the change.
                let _ = writeln!(std::io::stdout(), "{body:#}");
                (status, body)
            }
            Err(_) => {
                eprintln!("The daemon answered with HTTP {status} and no JSON.");
                (status, Value::Null)
            }
        },
        Err(error) if error.is_connect() => {
            return Err(error).context("the daemon cannot be reached; nothing was sent");
        }
        Err(error) => {
            let error = anyhow::Error::from(error);
            eprintln!("The answer of the daemon was lost: {error:#}");
            (0, Value::Null)
        }
    };
    let previews = matches!(
        change,
        Change::Trust {
            confirm_grant_diff: None,
            ..
        }
    );
    let (outcome, facts) = judge(status, previews, &body);
    eprintln!("{facts}");
    report(&change, outcome, &facts, &listed, &body)
}

/// What an answer proves.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// A grant was shown and nothing changed.
    Shown,
    Done,
    /// Saved, but the daemon still has something to start, stop or delete.
    Unfinished,
    /// Saved, but the registry cannot be used before it is repaired.
    NeedsRepair,
    Refused,
    Unproven,
}

#[derive(Debug, Default, PartialEq, Deserialize)]
struct Facts {
    committed: Option<bool>,
    operation_id: Option<Uuid>,
    state_revision: Option<u64>,
    reconciliation: Option<String>,
    reap: Option<String>,
}

impl fmt::Display for Facts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn known(fact: &Option<impl ToString>) -> String {
            fact.as_ref()
                .map_or_else(|| "unknown".to_owned(), ToString::to_string)
        }
        write!(
            f,
            "committed={} operation_id={} state_revision={} reconciliation={} reap={}",
            known(&self.committed),
            known(&self.operation_id),
            known(&self.state_revision),
            known(&self.reconciliation),
            known(&self.reap),
        )
    }
}

/// An answer that does not have the form of the contract, or whose parts or status
/// contradict each other, proves nothing at all. `previews` says that the request
/// asked to see a grant, so an answer that claims a commit contradicts it.
fn judge(status: u16, previews: bool, body: &Value) -> (Outcome, Facts) {
    let nothing = (Outcome::Unproven, Facts::default());
    let ok = body["ok"].as_bool();
    if previews && ok == Some(true) {
        let shown = status == 200
            && body["applied"] == false
            && body["committed"] == false
            && body["state_revision"].is_u64()
            && body["preview"]["confirmation"].is_string();
        if !shown {
            return nothing;
        }
        let facts = Facts {
            committed: Some(false),
            state_revision: body["state_revision"].as_u64(),
            ..Facts::default()
        };
        return (Outcome::Shown, facts);
    }
    let Ok(facts) = Facts::deserialize(&body["mutation"]) else {
        return nothing;
    };
    let work = (facts.reconciliation.as_deref(), facts.reap.as_deref());
    let code = body["error"]["code"].as_str();
    let outcome = match (status, ok, code) {
        (200 | 202, Some(true), None) => {
            let saved = facts.committed == Some(true)
                && facts.operation_id.is_some()
                && facts.state_revision > Some(0);
            match (status, work) {
                (200, (Some("complete"), Some("complete" | "not_required"))) if saved => {
                    Outcome::Done
                }
                (202, (Some("complete"), Some("pending")))
                | (202, (Some("pending" | "blocked"), Some("pending" | "not_required")))
                    if saved =>
                {
                    Outcome::Unfinished
                }
                _ => return nothing,
            }
        }
        (400..=599, Some(false), Some(code)) => match (facts.committed, facts.state_revision) {
            (Some(true), Some(1..)) if status == 500 && code == "registry_recovery_required" => {
                Outcome::NeedsRepair
            }
            (Some(false), Some(_)) if code != "registry_outcome_unknown" => Outcome::Refused,
            (Some(false), _) | (Some(true), Some(1..)) => Outcome::Unproven,
            (None, _) | (Some(true), None) if status == 503 => Outcome::Unproven,
            _ => return nothing,
        },
        _ => return nothing,
    };
    (outcome, facts)
}

/// Says what to do next, and gives the exit code.
fn report(
    change: &Change,
    outcome: Outcome,
    facts: &Facts,
    listed: &Value,
    body: &Value,
) -> anyhow::Result<ExitCode> {
    let mutation = &body["mutation"];
    let error = &body["error"];
    let error = error["code"].as_str().map(|code| {
        let message = error["message"].as_str().unwrap_or("no reason given");
        format!("{message} ({code})")
    });
    if let Change::Update { id, .. } = change {
        let mut rows = listed["extensions"].as_array().into_iter().flatten();
        let installed = rows.any(|row| {
            row["extension"]["id"] == id.as_str() && row["extension"]["installed"] == true
        });
        // At another revision somebody else changed the registry since the list.
        let unchanged = facts
            .state_revision
            .is_none_or(|revision| listed["state_revision"] == revision);
        if installed && unchanged && facts.committed == Some(false) {
            eprintln!(
                "The previous version is still installed, as it was. If it is disabled, \
                 `ocean extension enable {id}` runs it again."
            );
        }
    }
    let replaced = matches!(change, Change::Install { .. } | Change::Update { .. });
    if replaced && matches!(outcome, Outcome::Done | Outcome::Unfinished) {
        if let (Some(id), Some(digest)) = (mutation["id"].as_str(), mutation["digest"].as_str()) {
            eprintln!(
                "It is not trusted yet. `ocean extension inspect {id}` shows what it asks for, \
                 and `ocean extension trust {id} --digest {digest}` is the next step."
            );
        }
    }
    Ok(match outcome {
        Outcome::Shown => {
            let confirmation = body["preview"]["confirmation"].as_str().unwrap_or_default();
            eprintln!(
                "Nothing is saved yet. The same command with --confirm-grant-diff {confirmation} \
                 saves this grant."
            );
            ExitCode::SUCCESS
        }
        Outcome::Done => ExitCode::SUCCESS,
        Outcome::Unfinished => {
            eprintln!(
                "The change is saved, but the daemon has not finished its part. Do not send it \
                 again; `ocean extension list` shows the rest."
            );
            ExitCode::from(3)
        }
        Outcome::NeedsRepair => {
            eprintln!(
                "A change is saved but not finished, and it can be an earlier one. Do not send \
                 yours again; restart the daemon, which repairs the registry."
            );
            ExitCode::from(4)
        }
        Outcome::Refused => anyhow::bail!("{}", error.unwrap_or_default()),
        Outcome::Unproven => {
            if let Some(error) = error {
                eprintln!("{error}");
            }
            let known = match facts.committed {
                Some(false) => "Your change was not saved, but the present revision is not known.",
                Some(true) => "A change is saved, but not everything about it is proven.",
                None => "It is not known whether your change was saved.",
            };
            eprintln!(
                "{known} Do not just send it again; `ocean extension list` shows what is there now."
            );
            ExitCode::from(5)
        }
    })
}

fn source(path: &Path) -> anyhow::Result<Value> {
    let current = std::env::current_dir().context("resolve the current directory")?;
    Ok(json!({"kind": "local-path", "path": absolute(path, &current)?}))
}

/// The path without `.` and `..`, as text only: the daemon refuses a package folder
/// that is a link, and following the link here would hide it.
fn absolute(path: &Path, current: &Path) -> anyhow::Result<String> {
    let mut absolute = PathBuf::new();
    for component in current.join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                absolute.pop();
            }
            part => absolute.push(part),
        }
    }
    let text = absolute.into_os_string().into_string();
    text.map_err(|_| anyhow::anyhow!("the path of a package has to be UTF-8"))
}

fn scope(project_id: Option<Uuid>) -> Value {
    match project_id {
        Some(project_id) => json!({"kind": "project", "project_id": project_id}),
        None => json!({"kind": "global"}),
    }
}

/// One row per service. A service with a secret but without an acknowledgement is
/// sent as such, and the daemon refuses it.
fn service_grants(acknowledged: &[String], secrets: &[String]) -> anyhow::Result<Vec<Value>> {
    let mut services: BTreeMap<&str, (bool, Vec<Value>)> = BTreeMap::new();
    for service in acknowledged {
        services.entry(service).or_default().0 = true;
    }
    for secret in secrets {
        let (service, target, reference) = secret
            .split_once(':')
            .and_then(|(service, rest)| Some((service, rest.split_once('=')?)))
            .map(|(service, (target, reference))| (service, target, reference))
            .filter(|(service, target, reference)| {
                ![service, target, reference]
                    .iter()
                    .any(|part| part.is_empty())
            })
            .context("--bind-secret has to be SERVICE:TARGET=REF")?;
        let (_, bindings) = services.entry(service).or_default();
        bindings.push(json!({"target_env": target, "reference": reference}));
    }
    let row = |(service, (acknowledged, bindings))| {
        json!({
            "service_id": service,
            "native_process_ack": acknowledged,
            "secret_bindings": bindings,
        })
    };
    Ok(services.into_iter().map(row).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPERATION: &str = "11111111-2222-4333-8444-555555555555";

    fn saved(reconciliation: &str, reap: &str) -> Value {
        json!({"ok": true, "mutation": {
            "operation_id": OPERATION, "committed": true, "state_revision": 9,
            "id": "example.a", "digest": "sha256:00", "effective": false,
            "reconciliation": reconciliation, "reap": reap,
        }})
    }

    fn failed(code: &str, committed: Value, state_revision: Value) -> Value {
        json!({
            "ok": false,
            "mutation": {
                "operation_id": OPERATION, "committed": committed, "state_revision": state_revision,
            },
            "error": {"code": code, "message": "m"},
        })
    }

    #[track_caller]
    fn check(status: u16, body: &Value, outcome: Outcome) -> Facts {
        let (judged, facts) = judge(status, false, body);
        assert_eq!(judged, outcome, "HTTP {status} {body}");
        facts
    }

    #[test]
    fn exit_codes_follow_the_committed_contract() {
        for reap in ["complete", "not_required"] {
            check(200, &saved("complete", reap), Outcome::Done);
        }
        for (reconciliation, reap) in [
            ("complete", "pending"),
            ("pending", "pending"),
            ("pending", "not_required"),
            ("blocked", "pending"),
            ("blocked", "not_required"),
        ] {
            check(202, &saved(reconciliation, reap), Outcome::Unfinished);
        }
        let repair = "registry_recovery_required";
        let facts = check(
            500,
            &failed(repair, json!(true), json!(9)),
            Outcome::NeedsRepair,
        );
        assert_eq!(
            (facts.committed, facts.state_revision),
            (Some(true), Some(9))
        );
        // Nothing was saved, so it is an ordinary refusal.
        check(
            500,
            &failed(repair, json!(false), json!(8)),
            Outcome::Refused,
        );
        check(
            409,
            &failed("extension_active", json!(false), json!(8)),
            Outcome::Refused,
        );
        // A proven revision of 0 is a revision.
        check(
            409,
            &failed("state_revision_conflict", json!(false), json!(0)),
            Outcome::Refused,
        );
        check(
            503,
            &failed("extension_state_busy", json!(false), json!(8)),
            Outcome::Refused,
        );
    }

    #[test]
    fn every_unproven_fact_is_kept_apart_from_the_proven_ones() {
        for code in ["registry_recovery_required", "registry_outcome_unknown"] {
            for (committed, revision) in [
                (None, None),
                (None, Some(9)),
                (Some(true), None),
                (Some(false), None),
            ] {
                let body = failed(code, json!(committed), json!(revision));
                let facts = check(503, &body, Outcome::Unproven);
                assert_eq!(
                    (facts.committed, facts.state_revision),
                    (committed, revision)
                );
            }
        }
        // A known refusal keeps its status without a revision.
        let body = failed("invalid_source", json!(false), Value::Null);
        assert_eq!(check(400, &body, Outcome::Unproven).committed, Some(false));
        // This code says itself that something is unproven.
        let body = failed("registry_outcome_unknown", json!(false), json!(8));
        check(503, &body, Outcome::Unproven);
        let body = failed("extension_state_unavailable", json!(true), json!(9));
        assert_eq!(check(500, &body, Outcome::Unproven).state_revision, Some(9));
    }

    #[test]
    fn an_answer_that_contradicts_itself_proves_nothing() {
        let refused = failed("extension_active", json!(false), json!(8));
        let mut without_operation = saved("complete", "complete");
        without_operation["mutation"]["operation_id"] = Value::Null;
        let mut revision_zero = saved("complete", "complete");
        revision_zero["mutation"]["state_revision"] = json!(0);
        let mut also_failed = saved("complete", "complete");
        also_failed["error"] = json!({"code": "extension_active"});
        let mut uncommitted = saved("complete", "complete");
        uncommitted["mutation"]["committed"] = json!(false);
        let mut without_code = refused.clone();
        without_code["error"] = json!({});
        for (status, body) in [
            // The status belongs to another answer.
            (500, saved("complete", "complete")),
            (201, saved("complete", "complete")),
            (202, saved("complete", "complete")),
            (200, saved("pending", "pending")),
            (200, refused.clone()),
            (202, refused.clone()),
            (302, refused),
            (
                500,
                failed("registry_recovery_required", json!(true), Value::Null),
            ),
            (
                500,
                failed("registry_recovery_required", Value::Null, Value::Null),
            ),
            (400, failed("invalid_source", Value::Null, json!(8))),
            (
                500,
                failed("registry_recovery_required", json!(true), json!(0)),
            ),
            (
                503,
                failed("registry_recovery_required", json!(true), json!(0)),
            ),
            // The body is not what the contract describes.
            (200, saved("complete", "later")),
            (200, without_operation),
            (200, revision_zero),
            (200, also_failed),
            (200, uncommitted),
            (409, without_code),
            (409, failed("extension_active", json!("false"), json!(8))),
            (409, failed("extension_active", json!(false), json!(-1))),
            (200, json!({"ok": true})),
            (404, json!({"error": "not found"})),
            (200, Value::Null),
            (0, Value::Null),
        ] {
            let facts = check(status, &body, Outcome::Unproven);
            assert_eq!(facts, Facts::default(), "HTTP {status} {body}");
        }
    }

    #[test]
    fn only_a_request_for_a_preview_gets_one() {
        let shown = json!({
            "ok": true, "applied": false, "committed": false, "state_revision": 3,
            "id": "example.a", "digest": "sha256:00", "preview": {"confirmation": "sha256:01"},
        });
        let (outcome, facts) = judge(200, true, &shown);
        assert_eq!(outcome, Outcome::Shown);
        assert_eq!(
            (facts.committed, facts.state_revision),
            (Some(false), Some(3))
        );

        let mut applied = shown.clone();
        applied["applied"] = json!(true);
        for (status, previews, body) in [
            (200, false, &shown),
            (202, true, &shown),
            (200, true, &applied),
            (200, true, &saved("complete", "not_required")),
            (202, true, &saved("pending", "not_required")),
        ] {
            let judged = judge(status, previews, body);
            assert_eq!(judged, (Outcome::Unproven, Facts::default()), "{body}");
        }
        let refused = failed("digest_mismatch", json!(false), json!(3));
        assert_eq!(judge(400, true, &refused).0, Outcome::Refused);
    }

    #[test]
    fn summary_always_prints_commit_identity_revision_and_progress() {
        let (_, facts) = judge(202, false, &saved("pending", "pending"));
        assert_eq!(
            facts.to_string(),
            format!(
                "committed=true operation_id={OPERATION} state_revision=9 \
                 reconciliation=pending reap=pending"
            )
        );
        assert_eq!(
            Facts::default().to_string(),
            "committed=unknown operation_id=unknown state_revision=unknown \
             reconciliation=unknown reap=unknown"
        );
    }

    #[cfg(unix)]
    #[test]
    fn relative_paths_are_made_absolute_lexically() {
        let current = Path::new("/work/tree");
        for (path, expected) in [
            ("pkg/./noop", "/work/tree/pkg/noop"),
            ("../other/noop/", "/work/other/noop"),
            ("/abs//noop", "/abs/noop"),
            ("../../../..", "/"),
            (".", "/work/tree"),
        ] {
            assert_eq!(absolute(Path::new(path), current).unwrap(), expected);
        }
    }

    #[test]
    fn service_grants_never_acknowledge_on_the_operators_behalf() {
        let rows = service_grants(
            &["lifecycle".into()],
            &[
                "lifecycle:TOKEN=env:SOURCE".into(),
                "other:NAME=env:X".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            json!(rows),
            json!([
                {"service_id": "lifecycle", "native_process_ack": true, "secret_bindings": [
                    {"target_env": "TOKEN", "reference": "env:SOURCE"}
                ]},
                {"service_id": "other", "native_process_ack": false, "secret_bindings": [
                    {"target_env": "NAME", "reference": "env:X"}
                ]},
            ])
        );
        for malformed in [
            "no-separator",
            "service:TARGET",
            ":T=env:X",
            "s:=env:X",
            "s:T=",
        ] {
            assert!(
                service_grants(&[], &[malformed.into()]).is_err(),
                "{malformed}"
            );
        }
    }
}
