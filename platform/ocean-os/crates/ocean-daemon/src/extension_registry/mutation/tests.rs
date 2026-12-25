//! The change routes through the daemon's own router, with the real writer and,
//! where a test needs one, a real supervisor that runs the fixture service.

mod acceptance;

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    net::{Ipv4Addr, SocketAddr},
    os::unix::fs::symlink,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{HeaderValue, Method},
};
use http_body_util::BodyExt as _;
use ocean_agent::AgentRuntime;
use serde_json::Value;
use tokio::{
    sync::{oneshot, MutexGuard},
    task::JoinHandle,
    time::Instant,
};
use tokio_util::task::TaskTracker;
use tower::ServiceExt as _;

use super::{
    super::{
        test_fixture::{Fixture, ID},
        transaction::{
            pause_at, CrashPoint, EnablementScope, RegistryWriter, ServiceActivity as _,
            NATIVE_AUTHORITY_NOTICE, TEST_GATE_LOCK,
        },
    },
    apply::{progress, tracked, write},
    *,
};
use crate::{
    extension_service::{ExtensionSupervisor, SupervisorReconcile},
    host_guard::AllowedHosts,
    room_operator::{OperatorIdentity, OPERATOR_HEADER},
    tests::permission_test_state,
};

const OTHER: &str = "example.other";
const OPERATOR_KEY: &str = "test-room-operator";
/// How long a test waits for something that has to happen.
const PATIENCE: Duration = Duration::from_secs(60);

/// `committed` and `state_revision` of a refusal that read no registry.
const UNREAD: (Option<bool>, Option<u64>) = (Some(false), None);

const fn kept(revision: u64) -> (Option<bool>, Option<u64>) {
    (Some(false), Some(revision))
}

type Answer = (StatusCode, Value);

/// A daemon over its own config folder. Changes share the process-wide
/// acquisition permits, so only one of these exists at a time.
#[derive(Clone)]
struct Daemon {
    state: AppState,
    fixture: Arc<Fixture>,
    gate: Arc<MutexGuard<'static, ()>>,
}

impl Daemon {
    /// Nothing follows its commits.
    async fn unsupervised() -> Self {
        let gate = Arc::new(TEST_GATE_LOCK.lock().await);
        Self::over(Arc::new(Fixture::new()), gate)
    }

    async fn start() -> Self {
        Self::unsupervised().await.restart().await
    }

    /// The next start over the same config folder.
    async fn restart(&self) -> Self {
        let mut next = Self::over(Arc::clone(&self.fixture), Arc::clone(&self.gate));
        let lifecycle = Arc::clone(&next.state.extension_lifecycle);
        let config_dir = next.fixture.config.path();
        next.state.extension_supervisor =
            Some(crate::start_extension_host(config_dir, lifecycle, HashSet::new()).await);
        next
    }

    fn over(fixture: Arc<Fixture>, gate: Arc<MutexGuard<'static, ()>>) -> Self {
        let mut state = permission_test_state();
        // Another test can take the model out of the environment at any moment.
        fs::write(fixture.config.path().join("last_model"), "fake-ok").unwrap();
        let runtime = AgentRuntime::with_config_dir(fixture.config.path().to_path_buf());
        state.runtime = Arc::new(runtime.unwrap());
        Self {
            state,
            fixture,
            gate,
        }
    }

    fn supervisor(&self) -> &ExtensionSupervisor {
        self.state.extension_supervisor.as_deref().unwrap()
    }

    /// What main does to extensions at the end.
    async fn stop(&self) {
        self.state.shutdown.cancel();
        crate::stop_extension_host(self.supervisor(), &self.state.extension_changes).await;
    }

    async fn send(&self, request: Request) -> Answer {
        let app = crate::app_router(Default::default(), Default::default(), true);
        let app = app.with_state(self.state.clone());
        answer(app.oneshot(request).await.unwrap()).await
    }

    /// Sends a request from a client of its own.
    fn spawn(&self, request: Request) -> JoinHandle<Answer> {
        let daemon = self.clone();
        tokio::spawn(async move { daemon.send(request).await })
    }

    /// Sends a change and returns once it is held at `point`. It goes on when
    /// the sender is used or dropped.
    async fn hold(
        &self,
        request: Request,
        point: CrashPoint,
    ) -> (JoinHandle<Answer>, oneshot::Sender<()>) {
        let (arrival, go_on) = pause_at(self.fixture.config.path(), point);
        let change = self.spawn(request);
        let arrived = tokio::time::timeout(PATIENCE, arrival).await;
        arrived.expect("the change never got there").unwrap();
        (change, go_on)
    }

    /// The folder with the data, cache and temporary files of `id`.
    fn state_folder(&self, id: &str) -> PathBuf {
        self.fixture.root().join("state").join(id)
    }

    /// Whether the registry holds `id`, and trusts what is installed.
    async fn trusts(&self, id: &str) -> Option<bool> {
        let (_, listed) = self.get("/v1/extensions").await;
        let listed = listed["extensions"].as_array().unwrap().iter();
        listed
            .map(|entry| &entry["extension"])
            .find(|extension| extension["id"] == id)
            .map(|extension| extension["trusted"].as_bool().unwrap())
    }

    /// Nothing of an unfinished change is left.
    #[track_caller]
    fn assert_no_leftovers(&self) {
        for left in ["staging", "transactions", "quarantine"] {
            assert!(self.fixture.entries(left).is_empty(), "{left}");
        }
    }

    async fn get(&self, uri: &str) -> Answer {
        self.send(Request::get(uri).body(Body::empty()).unwrap())
            .await
    }

    /// Previews what `service_grants` would change, then confirms that.
    async fn trust(
        &self,
        id: &str,
        digest: &Value,
        service_grants: Value,
        revision: u64,
    ) -> Answer {
        let uri = format!("/v1/extensions/{id}/trust");
        let mut body = json!({
            "expected_state_revision": revision,
            "digest": digest,
            "service_grants": service_grants,
        });
        let (status, mut preview) = self.send(change(&uri, &body)).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        let diff = preview["preview"].take();
        assert_eq!(
            preview,
            json!({
                "ok": true,
                "applied": false,
                "committed": false,
                "state_revision": revision,
                "id": id,
                "digest": digest,
                "preview": null,
            })
        );
        assert_eq!(diff["native_authority_notice"], NATIVE_AUTHORITY_NOTICE);
        assert_eq!(self.fixture.revision(), revision, "a preview committed");
        body["confirm_grant_diff"] = diff["confirmation"].clone();
        self.send(change(&uri, &body)).await
    }

    /// Creates a project and returns its id.
    async fn project(&self, name: &str) -> Value {
        let (status, created) = self.send(self.create_project(name)).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created["project"]["id"].clone()
    }

    fn create_project(&self, name: &str) -> Request {
        let folder = self.fixture.config.path().join(name);
        change(
            "/v1/projects",
            &json!({"name": name, "workspace_root": folder}),
        )
    }

    /// Installs, trusts and enables a package whose service runs, at the next
    /// three revisions.
    async fn activate(&self, id: &str) -> Service {
        let path = self.fixture.running_package(id, id);
        let revision = self.accept(id, &path).await;
        let enabled = self.send(enable(id, revision)).await;
        assert_committed(enabled, 200, revision + 1, DONE);
        self.service(id).await
    }

    /// Installs and trusts the package in this folder. Returns the revision.
    async fn accept(&self, id: &str, path: &str) -> u64 {
        let revision = self.fixture.revision();
        let installed = self.send(install(path, revision)).await;
        let installed = assert_committed(installed, 200, revision + 1, DONE);
        let trusted = self.trust(id, &installed["digest"], granted(), revision + 1);
        assert_committed(trusted.await, 200, revision + 2, DONE);
        revision + 2
    }

    /// The service of `id`, once it is healthy.
    async fn service(&self, id: &str) -> Service {
        let uri = format!("/v1/extensions/{id}/status");
        let healthy = async {
            loop {
                let (_, body) = self.get(&uri).await;
                let service = &body["services"][0];
                if service["state"] == "healthy" {
                    return Service {
                        pid: service["pid"].as_i64().unwrap() as libc::pid_t,
                        epoch: service["activation_epoch"].clone(),
                    };
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let healthy = tokio::time::timeout(PATIENCE, healthy).await;
        healthy.unwrap_or_else(|_| panic!("{id} never became healthy"))
    }
}

#[derive(Debug, PartialEq)]
struct Service {
    pid: libc::pid_t,
    epoch: Value,
}

impl Service {
    fn alive(&self) -> bool {
        alive(self.pid)
    }
}

fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 delivers nothing.
    unsafe { libc::kill(pid, 0) == 0 }
}

async fn eventually(what: &str, done: impl Fn() -> bool) {
    let poll = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let done = tokio::time::timeout(PATIENCE, poll).await;
    done.unwrap_or_else(|_| panic!("never happened: {what}"));
}

/// A change as a terminal on the daemon's own machine sends it.
fn change(uri: &str, body: &Value) -> Request {
    Request::post(uri)
        .header(header::HOST, "127.0.0.1:4780")
        .header(header::CONTENT_TYPE, "application/json")
        .header(OPERATOR_HEADER, OPERATOR_KEY)
        .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 50_000))))
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn install(path: &str, revision: u64) -> Request {
    change("/v1/extensions/install", &local(path, revision))
}

fn update(id: &str, path: &str, revision: u64) -> Request {
    change(
        &format!("/v1/extensions/{id}/update"),
        &local(path, revision),
    )
}

fn local(path: &str, revision: u64) -> Value {
    let source = json!({"kind": "local-path", "path": path});
    json!({"expected_state_revision": revision, "source": source})
}

fn remove(id: &str, revision: u64, purge_state: bool) -> Request {
    let body = json!({"expected_state_revision": revision, "purge_state": purge_state});
    delete(id, &body)
}

fn delete(id: &str, body: &Value) -> Request {
    let mut request = change(&format!("/v1/extensions/{id}"), body);
    *request.method_mut() = Method::DELETE;
    request
}

fn enable(id: &str, revision: u64) -> Request {
    change(&format!("/v1/extensions/{id}/enable"), &globally(revision))
}

fn disable(id: &str, revision: u64) -> Request {
    change(&format!("/v1/extensions/{id}/disable"), &globally(revision))
}

fn globally(revision: u64) -> Value {
    json!({"expected_state_revision": revision, "scope": {"kind": "global"}})
}

/// Enables or disables the fixture package in one project.
fn in_project(verb: &str, project: &Value, revision: u64) -> Request {
    let scope = json!({"kind": "project", "project_id": project});
    let body = json!({"expected_state_revision": revision, "scope": scope});
    change(&format!("/v1/extensions/{ID}/{verb}"), &body)
}

/// The acknowledged grant of the fixture package's one service.
fn granted() -> Value {
    json!([{"service_id": "lifecycle", "native_process_ack": true, "secret_bindings": []}])
}

async fn answer(response: Response) -> Answer {
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

/// Checks every field of a refusal, so it can say nothing else, and returns its
/// operation id.
#[track_caller]
fn assert_refused(
    (status, body): Answer,
    expected: u16,
    code: &str,
    (committed, revision): (Option<bool>, Option<u64>),
) -> Uuid {
    assert_eq!(status.as_u16(), expected, "{body}");
    let operation = &body["mutation"]["operation_id"];
    let mut error = json!({"code": code, "message": describe(code).1});
    if [
        "acquisition_capacity",
        "extension_state_busy",
        "reconciliation_in_progress",
    ]
    .contains(&code)
    {
        error["retryable"] = json!(true);
    }
    assert_eq!(
        body,
        json!({
            "ok": false,
            "mutation": {
                "operation_id": operation,
                "committed": committed,
                "state_revision": revision,
            },
            "error": error,
        })
    );
    operation.as_str().unwrap().parse().unwrap()
}

/// `reconciliation` and `reap` of a commit that stopped nothing.
const DONE: [&str; 2] = ["complete", "not_required"];
const REAPED: [&str; 2] = ["complete", "complete"];
/// Files of a removed package are left.
const FILES_LEFT: [&str; 2] = ["complete", "pending"];
/// There is no supervisor.
const UNFOLLOWED: [&str; 2] = ["blocked", "not_required"];

/// Checks a commit and returns its `mutation`.
#[track_caller]
fn assert_committed(
    (status, body): Answer,
    expected: u16,
    revision: u64,
    [reconciliation, reap]: [&str; 2],
) -> Value {
    assert_eq!(status.as_u16(), expected, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let mutation = &body["mutation"];
    assert!(mutation["operation_id"].is_string(), "{body}");
    assert_eq!(mutation["committed"], true, "{body}");
    assert_eq!(mutation["state_revision"], revision, "{body}");
    assert_eq!(mutation["reconciliation"], reconciliation, "{body}");
    assert_eq!(mutation["reap"], reap, "{body}");
    mutation.clone()
}

// Who may ask, and for what.

#[tokio::test]
async fn every_mutation_is_operator_authenticated_and_reads_stay_credential_free() {
    let daemon = Daemon::unsupervised().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let every_change = || {
        let preview = json!({"expected_state_revision": 0, "digest": "sha256:00"});
        [
            install(&path, 0),
            change(&format!("/v1/extensions/{ID}/trust"), &preview),
            enable(ID, 0),
            disable(ID, 0),
            update(ID, &path, 0),
            remove(ID, 0, true),
        ]
    };
    for (key, status, code) in [
        (None, 503, "operator_credential_missing"),
        (Some("not-the-key"), 403, "operator_credential_invalid"),
    ] {
        for mut request in every_change() {
            request.headers_mut().remove(OPERATOR_HEADER);
            if let Some(key) = key {
                let key = HeaderValue::from_static(key);
                request.headers_mut().insert(OPERATOR_HEADER, key);
            }
            assert_refused(daemon.send(request).await, status, code, UNREAD);
        }
    }

    // A daemon that could not make a key accepts none.
    let mut keyless = daemon.clone();
    keyless.state.room_operator = Arc::new(OperatorIdentity::for_test(None, Vec::new()));
    for request in every_change() {
        let refused = keyless.send(request).await;
        assert_refused(refused, 503, "operator_identity_unavailable", UNREAD);
    }
    assert!(!daemon.fixture.root().exists());

    let (status, listed) = daemon.get("/v1/extensions").await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["state_revision"], 0);
    daemon.fixture.assert_no_canary_ran();
}

/// The key is not enough: "Nothing may be installable from another machine".
#[tokio::test]
async fn a_change_has_to_come_from_the_daemons_own_machine() {
    let daemon = Daemon::unsupervised().await;
    let uri = "/v1/extensions/install";
    let code = |request: Request| {
        let refusal = authorize(&daemon.state, &request).err()?;
        Some(refusal.code)
    };

    let from = |peer: &str| {
        let mut request = change(uri, &Value::Null);
        let peer: SocketAddr = peer.parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        request
    };
    for local in [
        "127.0.0.1:1",
        "127.8.8.8:1",
        "[::1]:1",
        "[::ffff:127.0.0.1]:1",
    ] {
        assert_eq!(code(from(local)), None, "{local}");
    }
    for remote in [
        "192.0.2.1:1",
        "0.0.0.0:1",
        "[2001:db8::1]:1",
        "[::ffff:192.0.2.1]:1",
    ] {
        assert_eq!(code(from(remote)), Some("loopback_required"), "{remote}");
    }
    let mut unknown = change(uri, &Value::Null);
    unknown.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
    assert_eq!(code(unknown), Some("loopback_required"));

    let with = |name: header::HeaderName, values: &[&'static str]| {
        let mut request = change(uri, &Value::Null);
        request.headers_mut().remove(&name);
        for value in values {
            let value = HeaderValue::from_static(value);
            request.headers_mut().append(&name, value);
        }
        request
    };
    for local in ["127.0.0.1", "localhost:4780", "[::1]:4780"] {
        assert_eq!(code(with(header::HOST, &[local])), None, "{local}");
    }
    for remote in [
        &["ocean.example"][..],
        &["192.0.2.1:4780"],
        &["127.0.0.1:4780", "ocean.example"],
        &[],
    ] {
        let refused = code(with(header::HOST, remote));
        assert_eq!(refused, Some("loopback_required"), "{remote:?}");
    }
    let absolute = change(&format!("http://ocean.example{uri}"), &Value::Null);
    assert_eq!(code(absolute), Some("loopback_required"));

    // A proxy on this machine comes from loopback too, and its caller chooses
    // the Host. The marks that it adds give it away.
    for (mark, value) in [
        ("forwarded", "for=192.0.2.1"),
        ("via", "1.1 front"),
        ("x-forwarded-for", "192.0.2.1"),
        ("x-forwarded-host", "127.0.0.1:4780"),
        ("x-forwarded-proto", "https"),
    ] {
        let relayed = with(header::HeaderName::from_static(mark), &[value]);
        assert_eq!(code(relayed), Some("loopback_required"), "{mark}");
    }

    // A page in a browser on this machine is not a terminal.
    let cookie = with(header::COOKIE, &["session=1"]);
    assert_eq!(code(cookie), Some("ambient_credential_rejected"));
    let page = with(header::ORIGIN, &["https://ocean.example"]);
    assert_eq!(code(page), Some("foreign_origin_rejected"));

    // The daemon may be told to answer to the name of such a front. That lets
    // other machines read through it, and change nothing under that name.
    let bind = SocketAddr::from((Ipv4Addr::LOCALHOST, 4780));
    let hosts = AllowedHosts::new(&[bind], &[], vec!["ocean.example".to_owned()]);
    let front = crate::app_router(Default::default(), hosts, true);
    let front = front.with_state(daemon.state.clone());
    let read = Request::get("/v1/extensions").header(header::HOST, "ocean.example");
    let read = read.body(Body::empty()).unwrap();
    let read = front.clone().oneshot(read).await.unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let changed = with(header::HOST, &["ocean.example"]);
    let changed = answer(front.oneshot(changed).await.unwrap()).await;
    assert_refused(changed, 403, "loopback_required", UNREAD);
}

/// Each check runs before anything that it should keep a caller from learning.
#[tokio::test]
async fn a_change_checks_credential_then_type_then_path_then_body() {
    let daemon = Daemon::unsupervised().await;
    let send = async |credential: bool, content_type, id: &str, body: String| {
        let mut request = change(&format!("/v1/extensions/{id}/disable"), &Value::Null);
        *request.body_mut() = Body::from(body);
        if !credential {
            request.headers_mut().remove(OPERATOR_HEADER);
        }
        let content_type = HeaderValue::from_static(content_type);
        request
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
        daemon.send(request).await
    };
    let (text, json) = ("text/plain", "application/json; charset=utf-8");
    let bad = || "{".to_owned();
    let refused = send(false, text, "Not-Valid", bad()).await;
    assert_refused(refused, 503, "operator_credential_missing", UNREAD);
    let refused = send(true, text, "Not-Valid", bad()).await;
    assert_refused(refused, 415, "unsupported_media_type", UNREAD);
    let refused = send(true, json, "Not-Valid", bad()).await;
    assert_refused(refused, 400, "invalid_extension_id", UNREAD);
    let refused = send(true, json, ID, bad()).await;
    assert_refused(refused, 400, "invalid_request", UNREAD);

    // The body may have 1 MiB, spaces included.
    let body = |bytes: usize| {
        let body = globally(0).to_string();
        let padding = " ".repeat(bytes - body.len());
        body + &padding
    };
    let read = send(true, json, ID, body(1024 * 1024)).await;
    assert_refused(read, 404, "extension_not_installed", kept(0));
    let refused = send(true, json, ID, body(1024 * 1024 + 1)).await;
    assert_refused(refused, 400, "invalid_request", UNREAD);
}

#[tokio::test]
async fn strict_bodies_and_git_sources_fail_before_any_acquisition() {
    let daemon = Daemon::unsupervised().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let url = "https://example.com/repo.git";
    let installing = "/v1/extensions/install";
    let updating = format!("/v1/extensions/{ID}/update");
    let mut bodies = vec![
        (installing.to_owned(), json!("not an object")),
        (
            installing.to_owned(),
            json!({"source": {"kind": "local-path", "path": path}}),
        ),
    ];
    for source in [
        json!({"kind": "local-path"}),
        json!({"kind": "local-path", "path": path, "subdir": "x"}),
        json!({"kind": "git", "url": url}),
        json!({"kind": "git", "url": url, "revision": "a", "subdir": "x"}),
        json!({"kind": "tarball", "path": path}),
    ] {
        let body = json!({"expected_state_revision": 0, "source": source});
        bodies.push((installing.to_owned(), body.clone()));
        bodies.push((updating.clone(), body));
    }
    for scope in [
        json!("global"),
        json!({"kind": "planet"}),
        json!({"kind": "project"}),
        json!({"kind": "project", "project_id": "x"}),
        json!({"kind": "global", "project_id": Uuid::new_v4()}),
    ] {
        for verb in ["enable", "disable"] {
            let body = json!({"expected_state_revision": 0, "scope": scope});
            bodies.push((format!("/v1/extensions/{ID}/{verb}"), body));
        }
    }
    for body in [
        json!({"expected_state_revision": 0}),
        json!({"expected_state_revision": 0, "digest": "sha256:00", "force": true}),
    ] {
        bodies.push((format!("/v1/extensions/{ID}/trust"), body));
    }
    for (uri, body) in bodies {
        let refused = daemon.send(change(&uri, &body)).await;
        assert_refused(refused, 400, "invalid_request", UNREAD);
    }
    // Whether the data goes too is never a guess.
    for body in [
        json!({"expected_state_revision": 0}),
        json!({"expected_state_revision": 0, "purge_state": null}),
        json!({"purge_state": false}),
        json!({"expected_state_revision": 0, "purge_state": false, "force": true}),
    ] {
        let refused = daemon.send(delete(ID, &body)).await;
        assert_refused(refused, 400, "invalid_request", UNREAD);
    }

    let source = json!({"kind": "git", "url": url, "revision": "0".repeat(40)});
    let body = json!({"expected_state_revision": 0, "source": source});
    for uri in [installing, &updating] {
        let refused = daemon.send(change(uri, &body)).await;
        assert_refused(refused, 501, "git_connection_pinning_unavailable", UNREAD);
    }
    let created: Vec<_> = fs::read_dir(daemon.fixture.config.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("extensions"))
        .collect();
    assert!(created.is_empty(), "{created:?}");

    let refused = daemon.send(install("relative/path", 0)).await;
    assert_refused(refused, 400, "invalid_source", UNREAD);
    daemon.fixture.assert_no_canary_ran();
}

#[tokio::test]
async fn a_platform_without_a_writer_refuses_whoever_may_ask() {
    let state = permission_test_state();
    let refuse = async |request| {
        let refusal = unsupported::refuse(axum::extract::State(state.clone()), request).await;
        answer(refusal.into_response()).await
    };
    let mut anonymous = enable(ID, 0);
    anonymous.headers_mut().remove(OPERATOR_HEADER);
    let refused = refuse(anonymous).await;
    assert_refused(refused, 503, "operator_credential_missing", UNREAD);
    assert_refused(
        refuse(enable(ID, 0)).await,
        409,
        "unsupported_platform",
        UNREAD,
    );
}

// What an answer says.

/// A code without its own text would be reported as a broken registry.
#[test]
fn every_writer_code_has_a_closed_status_and_fixed_message() {
    let writer = include_str!("../transaction.rs");
    let writer = &writer[..writer.find("\n#[cfg(test)]\nmod tests {").unwrap()];
    let mut codes = BTreeSet::new();
    for (source, before) in [
        (writer, "Reject(\""),
        (writer, ": &str = \""),
        (include_str!("../mutation.rs"), "Refusal::before(\""),
        (include_str!("apply.rs"), "Refusal::before(\""),
    ] {
        let found = source.split(before).skip(1);
        let found = found.map(|rest| rest.split('"').next().unwrap());
        let closed = |code: &&str| code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
        codes.extend(found.filter(closed));
    }
    assert!(codes.len() > 30, "the scan found only {codes:?}");
    let broken = describe("extension_state_malformed");
    for code in codes {
        let (status, message) = describe(code);
        assert!((400..600).contains(&status), "{code}");
        assert_eq!(
            code.starts_with("extension_state_") && code != "extension_state_busy",
            (status, message) == broken,
            "{code} has no text of its own"
        );
    }
    for (code, status) in [
        ("invalid_source", 400),
        ("package_invalid", 400),
        ("declaration_policy_rejected", 400),
        ("extension_not_installed", 404),
        ("project_not_found", 404),
        ("already_installed", 409),
        ("state_revision_conflict", 409),
        ("extension_active", 409),
        ("reconciliation_in_progress", 409),
        ("grant_confirmation_mismatch", 409),
        ("trust_required", 409),
        ("unsupported_platform", 409),
        ("acquisition_capacity", 429),
        ("extension_state_malformed", 500),
        ("extension_state_busy", 503),
    ] {
        assert_eq!(describe(code).0, status, "{code}");
    }
}

/// 503 says that nobody knows. It keeps a code that the writer did prove.
#[tokio::test]
async fn an_unproven_fact_is_null_and_makes_the_answer_503() {
    for (committed, state_revision, code, status) in [
        (Some(true), Some(9), "registry_recovery_required", 500),
        (Some(true), None, "registry_recovery_required", 503),
        (None, None, "registry_recovery_required", 503),
        (Some(false), Some(0), "already_installed", 409),
        (Some(false), None, "invalid_source", 400),
    ] {
        let refusal = Refusal {
            operation_id: Some(Uuid::new_v4()),
            committed,
            state_revision,
            code,
        };
        let answer = answer(refusal.into_response()).await;
        assert_refused(answer, status, code, (committed, state_revision));
    }
    let recovery = describe("registry_recovery_required").1;
    assert_eq!(recovery, "extension registry recovery is required");

    // The registry has a damaged journal: what it holds cannot be told.
    let daemon = Daemon::unsupervised().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let installed = daemon.send(install(&path, 0)).await;
    assert_committed(installed, 202, 1, UNFOLLOWED);
    let journals = daemon.fixture.root().join("transactions");
    fs::create_dir_all(&journals).unwrap();
    let journal = journals.join(format!("{}.json", Uuid::new_v4()));
    fs::write(&journal, "{malformed").unwrap();
    let refused = daemon.send(disable(ID, 1)).await;
    assert_refused(refused, 503, "registry_recovery_required", (None, None));
    assert_eq!(fs::read(&journal).unwrap(), b"{malformed");
}

/// It may have died after its commit, so it can claim neither outcome.
#[tokio::test]
async fn a_dead_mutation_task_answers_503_with_null_facts() {
    let state = permission_test_state();
    let changes = &state.extension_changes;
    let writer = write::<(), Refusal>(&state, ID, None, |_| panic!("a writer died"));
    let task = tracked(changes, async { panic!("a change died") });
    for refusal in [writer.await.unwrap_err(), task.await.unwrap_err()] {
        let (status, body) = answer(refusal.into_response()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body,
            json!({
                "ok": false,
                "mutation": {"operation_id": null, "committed": null, "state_revision": null},
                "error": {
                    "code": "registry_outcome_unknown",
                    "message": "extension registry outcome is unproven",
                },
            })
        );
    }
}

/// 200 needs a finished pass. Only a change that ended the activation has
/// something to reap.
#[test]
fn a_commit_is_200_only_when_nothing_is_left_to_do() {
    use SupervisorReconcile::*;

    for (followed, ended, expected) in [
        (Complete { reaped: true }, true, (200, REAPED)),
        (Complete { reaped: false }, true, (200, DONE)),
        (CleanupIncomplete, true, (202, ["pending", "pending"])),
        (Pending { owned: true }, true, (202, ["pending", "pending"])),
        (
            Pending { owned: false },
            true,
            (202, ["pending", "not_required"]),
        ),
        (
            Pending { owned: true },
            false,
            (202, ["pending", "not_required"]),
        ),
        (Blocked { owned: true }, true, (202, ["blocked", "pending"])),
        (Blocked { owned: true }, false, (202, UNFOLLOWED)),
    ] {
        let got = |files_left| {
            let (status, reconciliation, reap) = progress(followed, ended, files_left);
            (status.as_u16(), [reconciliation, reap])
        };
        assert_eq!(got(false), expected, "{followed:?}, ended: {ended}");
        let [reconciliation, _] = expected.1;
        assert_eq!(got(true), (202, [reconciliation, "pending"]));
    }
}

#[tokio::test]
async fn a_refusal_at_proven_revision_0_reports_0() {
    let daemon = Daemon::unsupervised().await;
    let preview = |revision: u64| {
        let body = json!({"expected_state_revision": revision, "digest": "sha256:00"});
        change(&format!("/v1/extensions/{ID}/trust"), &body)
    };
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    for request in [
        preview(0),
        enable(ID, 0),
        disable(ID, 0),
        update(ID, &path, 0),
        remove(ID, 0, true),
    ] {
        let refused = daemon.send(request).await;
        assert_refused(refused, 404, "extension_not_installed", kept(0));
    }
    for request in [
        preview(1),
        enable(ID, 1),
        install(&path, 1),
        update(ID, &path, 1),
        remove(ID, 1, true),
    ] {
        let refused = daemon.send(request).await;
        assert_refused(refused, 409, "state_revision_conflict", kept(0));
    }
    assert!(!daemon.fixture.root().exists());
}

/// Nothing follows this commit, and it stands all the same.
#[tokio::test]
async fn committed_202_is_authoritative_and_a_retry_conflicts_instead_of_recommitting() {
    let daemon = Daemon::unsupervised().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let installed = daemon.send(install(&path, 0)).await;
    let installed = assert_committed(installed, 202, 1, UNFOLLOWED);
    assert_eq!(installed["id"], ID);
    assert_eq!(installed["effective"], false);

    let retried = daemon.send(install(&path, 0)).await;
    assert_refused(retried, 409, "state_revision_conflict", kept(1));
    let retried = daemon.send(install(&path, 1)).await;
    assert_refused(retried, 409, "already_installed", kept(1));
    assert!(daemon.fixture.entries("quarantine").is_empty());

    let (_, inspected) = daemon.get(&format!("/v1/extensions/{ID}/inspect")).await;
    assert_eq!(inspected["extension"]["state_revision"], 1);
    assert_eq!(inspected["extension"]["digest"], installed["digest"]);
    assert_eq!(inspected["extension"]["trusted"], false);

    let trust = |revision: u64, confirmation: Value| {
        let body = json!({
            "expected_state_revision": revision,
            "digest": installed["digest"],
            "service_grants": granted(),
            "confirm_grant_diff": confirmation,
        });
        change(&format!("/v1/extensions/{ID}/trust"), &body)
    };
    let stale = daemon.send(trust(0, Value::Null)).await;
    assert_refused(stale, 409, "state_revision_conflict", kept(1));
    let unseen = daemon.send(trust(1, installed["digest"].clone())).await;
    assert_refused(unseen, 409, "grant_confirmation_mismatch", kept(1));
    let untrusted = daemon.send(enable(ID, 1)).await;
    assert_refused(untrusted, 409, "trust_required", kept(1));
    // Nobody can tell whether it is stopped.
    for request in [update(ID, &path, 1), remove(ID, 1, false)] {
        let refused = daemon.send(request).await;
        assert_refused(refused, 409, "extension_active", kept(1));
    }
    assert_eq!(daemon.fixture.revision(), 1);
    daemon.fixture.assert_no_canary_ran();
}

#[tokio::test]
async fn only_a_project_scope_needs_the_project_list() {
    let daemon = Daemon::unsupervised().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let installed = daemon.send(install(&path, 0)).await;
    let installed = assert_committed(installed, 202, 1, UNFOLLOWED);
    let trusted = daemon.trust(ID, &installed["digest"], granted(), 1);
    assert_committed(trusted.await, 202, 2, UNFOLLOWED);

    let project = json!(Uuid::new_v4());
    let unknown = daemon.send(in_project("enable", &project, 2)).await;
    assert_refused(unknown, 404, "project_not_found", kept(2));
    let projects = daemon.fixture.config.path().join("projects.json");
    fs::write(&projects, "{malformed").unwrap();
    let unreadable = daemon.send(in_project("enable", &project, 2)).await;
    assert_refused(unreadable, 500, "project_registry_unavailable", UNREAD);
    // A damaged list must not keep an extension running that is on everywhere.
    assert_committed(daemon.send(enable(ID, 2)).await, 202, 3, UNFOLLOWED);
    assert_committed(daemon.send(disable(ID, 3)).await, 202, 4, UNFOLLOWED);
    fs::remove_file(&projects).unwrap();

    let project = daemon.project("fixture").await;
    let enabled = daemon.send(in_project("enable", &project, 4)).await;
    assert_committed(enabled, 202, 5, UNFOLLOWED);
}

// Changes that wait for each other.

#[tokio::test]
async fn a_busy_registry_is_retryable_for_writers() {
    let daemon = Daemon::unsupervised().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let installed = daemon.send(install(&path, 0)).await;
    assert_committed(installed, 202, 1, UNFOLLOWED);

    let lock = fs::File::open(daemon.fixture.root().join(".state.lock")).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    let refused = daemon.send(disable(ID, 1)).await;
    assert_refused(refused, 503, "extension_state_busy", UNREAD);
    drop(lock);
    let disabled = daemon.send(disable(ID, 1)).await;
    assert_committed(disabled, 202, 2, UNFOLLOWED);
}

#[tokio::test]
async fn a_held_install_leaves_reads_and_the_other_permits_free() {
    let daemon = Daemon::unsupervised().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let (held, go_on) = daemon.hold(install(&path, 0), CrashPoint::DuringCopy).await;
    let (status, listed) = daemon.get("/v1/extensions").await;
    assert_eq!(status, StatusCode::OK, "{listed}");

    let writer = RegistryWriter::new(daemon.fixture.config.path().to_path_buf());
    let others: Vec<_> = (0..3)
        .map(|_| writer.begin_acquisition().unwrap())
        .collect();
    let refused = daemon.send(install(&path, 0)).await;
    assert_refused(refused, 429, "acquisition_capacity", UNREAD);
    drop(others);

    go_on.send(()).unwrap();
    assert_committed(held.await.unwrap(), 202, 1, UNFOLLOWED);
}

/// A change holds the registry while it checks packages and saves. The project
/// waits for it, instead of failing after it was saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_can_be_created_while_a_change_holds_the_registry() {
    let daemon = Daemon::start().await;
    let service = daemon.activate(ID).await;
    let (disabling, go_on) = daemon.hold(disable(ID, 3), CrashPoint::AfterJournal).await;
    let creating = daemon.spawn(daemon.create_project("fixture"));
    eventually("the supervisor wants to read the registry", || {
        daemon.supervisor().snapshot(ID).reconciling
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!creating.is_finished());
    go_on.send(()).unwrap();
    let (status, created) = creating.await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{created}");
    // The pass for the project already stopped the service.
    assert_committed(disabling.await.unwrap(), 200, 4, DONE);
    assert!(!service.alive());
    daemon.stop().await;
}

/// Hanging up is not a way to undo a change, or to keep its service running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_hangs_up_does_not_end_its_change() {
    let daemon = Daemon::start().await;
    let service = daemon.activate(ID).await;
    let (disabling, go_on) = daemon.hold(disable(ID, 3), CrashPoint::AfterJournal).await;
    disabling.abort();
    assert!(disabling.await.unwrap_err().is_cancelled());
    go_on.send(()).unwrap();
    eventually("the service stops", || {
        daemon.supervisor().snapshot(ID).stopped
    })
    .await;
    assert!(!service.alive());
    assert_eq!(daemon.fixture.revision(), 4);
    daemon.stop().await;
}

// What the supervisor does about a change.

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_lifecycle_reconciles_supervisor_and_disable_reaps_before_200() {
    let daemon = Daemon::start().await;
    let status = format!("/v1/extensions/{ID}/status");
    let services = async || daemon.get(&status).await.1["services"].clone();

    let path = daemon.fixture.running_package("noop", ID);
    let installed = daemon.send(install(&path, 0)).await;
    let installed = assert_committed(installed, 200, 1, DONE);
    let digest = &installed["digest"];
    let trusted = daemon.trust(ID, digest, granted(), 1).await;
    let trusted = assert_committed(trusted, 200, 2, DONE);
    assert_eq!(trusted["effective"], false, "trust enabled the package");
    assert_eq!(services().await, json!([]));
    let enabled = daemon.send(enable(ID, 2)).await;
    assert_eq!(assert_committed(enabled, 200, 3, DONE)["effective"], true);
    let first = daemon.service(ID).await;
    assert!(first.alive());

    // A change of another package leaves this one alone.
    let other = daemon.fixture.package("other", OTHER, "1.0.0");
    assert_committed(daemon.send(install(&other, 3)).await, 200, 4, DONE);
    assert_eq!(daemon.service(ID).await, first);

    // A confirmed grant takes effect at once where the package is enabled: it
    // restarts the service, stops it and starts it again.
    let trusted = daemon.trust(ID, digest, granted(), 4).await;
    assert_committed(trusted, 200, 5, REAPED);
    assert!(!first.alive());
    let second = daemon.service(ID).await;
    assert_ne!(second.epoch, first.epoch);
    let revoked = daemon.trust(ID, digest, json!([]), 5).await;
    assert_committed(revoked, 200, 6, REAPED);
    assert!(!second.alive());
    assert_eq!(services().await, json!([]));
    let trusted = daemon.trust(ID, digest, granted(), 6).await;
    assert_committed(trusted, 200, 7, DONE);
    let third = daemon.service(ID).await;

    // While it is on, it can be neither replaced nor removed.
    let next = daemon.fixture.package("next", ID, "2.0.0");
    for request in [update(ID, &next, 7), remove(ID, 7, true)] {
        let refused = daemon.send(request).await;
        assert_refused(refused, 409, "extension_active", kept(7));
    }
    assert_eq!(daemon.service(ID).await, third);

    let disabled = daemon.send(disable(ID, 7)).await;
    assert!(!third.alive(), "answered before the process was gone");
    let disabled = assert_committed(disabled, 200, 8, REAPED);
    assert_eq!(disabled["effective"], false);
    assert_eq!(services().await, json!([]));

    // An update takes the trust back, and trust and enable are separate again.
    let updated = daemon.send(update(ID, &next, 8)).await;
    let updated = assert_committed(updated, 200, 9, DONE);
    assert_eq!(updated["id"], ID);
    assert_ne!(updated["digest"], *digest);
    assert_eq!(updated["effective"], false);
    assert_eq!(daemon.trusts(ID).await, Some(false));
    let untrusted = daemon.send(enable(ID, 9)).await;
    assert_refused(untrusted, 409, "trust_required", kept(9));

    // The way back is an update to the old folder.
    let updated = daemon.send(update(ID, &path, 9)).await;
    let updated = assert_committed(updated, 200, 10, DONE);
    assert_eq!(updated["digest"], *digest);
    assert_eq!(daemon.trusts(ID).await, Some(false));
    let trusted = daemon.trust(ID, digest, granted(), 10).await;
    assert_committed(trusted, 200, 11, DONE);
    assert_eq!(services().await, json!([]));
    assert_committed(daemon.send(enable(ID, 11)).await, 200, 12, DONE);
    let fourth = daemon.service(ID).await;
    assert_committed(daemon.send(disable(ID, 12)).await, 200, 13, REAPED);
    assert!(!fourth.alive());

    // A removal takes everything but the data, and leaves the other package.
    let starts = daemon.state_folder(ID).join("data/starts");
    let kept_starts = fs::read(&starts).unwrap();
    let removed = daemon.send(remove(ID, 13, false)).await;
    let removed = assert_committed(removed, 200, 14, DONE);
    assert_eq!(removed["id"], ID);
    assert_eq!(removed["digest"], Value::Null);
    assert_eq!(removed["effective"], false);
    assert_eq!(daemon.trusts(ID).await, None);
    assert_eq!(daemon.fixture.entries("store"), [OTHER]);
    assert_eq!(daemon.fixture.entries(&format!("state/{ID}")), ["data"]);
    let again = daemon.send(remove(ID, 14, true)).await;
    assert_refused(again, 404, "extension_not_found", kept(14));
    assert_committed(daemon.send(install(&path, 14)).await, 200, 15, DONE);
    assert_eq!(daemon.trusts(ID).await, Some(false));
    assert_eq!(fs::read(&starts).unwrap(), kept_starts);
    assert_committed(daemon.send(remove(ID, 15, true)).await, 200, 16, DONE);
    assert!(!daemon.state_folder(ID).exists());
    assert_eq!(daemon.trusts(OTHER).await, Some(false));
    daemon.assert_no_leftovers();

    daemon.stop().await;
    daemon.fixture.assert_no_canary_ran();
}

/// Every way to fail before the commit point, the last ones by damage that the
/// writer meets halfway.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_update_keeps_the_installed_version_trust_and_data() {
    let daemon = Daemon::start().await;
    let first = daemon.activate(ID).await;
    assert_committed(daemon.send(disable(ID, 3)).await, 200, 4, REAPED);
    let root = daemon.fixture.root();
    let data = daemon.state_folder(ID).join("data");
    let installed = || {
        let registry = ["installs", "trust", "enabled", "service-grants"];
        let registry = registry.map(|name| fs::read(root.join(name).with_extension("json")));
        (
            registry.map(Result::unwrap),
            daemon.fixture.entries(&format!("store/{ID}")),
            fs::read(data.join("starts")).unwrap(),
        )
    };
    let before = installed();
    let unchanged = |step: &str| {
        assert!(installed() == before, "{step}");
        daemon.assert_no_leftovers();
    };

    let next = daemon.fixture.package("next", ID, "2.0.0");
    let other = daemon.fixture.package("other", OTHER, "2.0.0");
    let broken = daemon.fixture.package("broken", ID, "2.0.0");
    fs::write(PathBuf::from(&broken).join("ocean-extension.toml"), "{").unwrap();
    for (path, revision, status, code, facts) in [
        (&next, 3, 409, "state_revision_conflict", kept(4)),
        (&broken, 4, 400, "package_invalid", UNREAD),
        (&other, 4, 400, "package_identity_mismatch", kept(4)),
    ] {
        let refused = daemon.send(update(ID, path, revision)).await;
        assert_refused(refused, status, code, facts);
        unchanged(code);
    }

    let away = daemon.fixture.config.path().join("away");
    let staged = |name: &str| {
        let operation = &daemon.fixture.entries("staging")[0];
        root.join("staging").join(operation).join(name)
    };
    let journals = root.join("transactions");
    let source = PathBuf::from(&next).join("run-me");
    let damage = |point| match point {
        // The folder to copy loses a file.
        CrashPoint::DuringCopy => fs::rename(&source, &away).unwrap(),
        // The journal cannot be written.
        CrashPoint::BeforeJournal => {
            fs::rename(&journals, &away).unwrap();
            fs::write(&journals, "").unwrap();
        }
        // The copy cannot be put in place.
        CrashPoint::AfterJournal => fs::rename(staged("artifact"), staged("gone")).unwrap(),
        // The first of the registry's files cannot be put in place.
        _ => fs::write(staged("service-grants.json"), "").unwrap(),
    };
    let repair = |point| match point {
        CrashPoint::DuringCopy => fs::rename(&away, &source).unwrap(),
        CrashPoint::BeforeJournal => {
            fs::remove_file(&journals).unwrap();
            fs::rename(&away, &journals).unwrap();
        }
        _ => (),
    };
    for point in [
        CrashPoint::DuringCopy,
        CrashPoint::BeforeJournal,
        CrashPoint::AfterJournal,
        CrashPoint::AfterStorePublish,
    ] {
        let (updating, go_on) = daemon.hold(update(ID, &next, 4), point).await;
        damage(point);
        go_on.send(()).unwrap();
        let (status, refused) = updating.await.unwrap();
        repair(point);
        assert!(status.is_client_error() || status.is_server_error());
        assert_eq!(refused["mutation"]["committed"], false, "{refused}");
        unchanged(&format!("{point:?}: {refused}"));
    }

    // It is still trusted, so it only has to be enabled.
    assert_committed(daemon.send(enable(ID, 4)).await, 200, 5, DONE);
    assert_ne!(daemon.service(ID).await.pid, first.pid);
    daemon.stop().await;
    daemon.fixture.assert_no_canary_ran();
}

/// A pass may still start what it read before the change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_and_remove_refuse_while_a_pass_is_in_flight() {
    let daemon = Daemon::start().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let next = daemon.fixture.package("next", ID, "2.0.0");
    assert_committed(daemon.send(install(&path, 0)).await, 200, 1, DONE);

    let held = daemon.supervisor().hold_passes().await;
    let pass = tokio::spawn({
        let supervisor = daemon.state.extension_supervisor.clone().unwrap();
        async move { supervisor.update_project_snapshot(HashSet::new()).await }
    });
    eventually("the pass begins", || {
        daemon.supervisor().snapshot(ID).reconciling
    })
    .await;
    for request in [update(ID, &next, 1), remove(ID, 1, true)] {
        let refused = daemon.send(request).await;
        assert_refused(refused, 409, "reconciliation_in_progress", kept(1));
    }
    drop(held);
    pass.await.unwrap().unwrap();
    assert_committed(daemon.send(update(ID, &next, 1)).await, 200, 2, DONE);
    assert_committed(daemon.send(remove(ID, 2, true)).await, 200, 3, DONE);
    daemon.stop().await;
}

/// The service goes on for the other project. It is restarted for its new scope,
/// and must not hear that it was disabled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disable_in_one_project_leaves_the_extension_on_in_the_other() {
    let daemon = Daemon::start().await;
    let (one, two) = (daemon.project("one").await, daemon.project("two").await);
    let path = daemon.fixture.running_package("noop", ID);
    let installed = daemon.send(install(&path, 0)).await;
    let installed = assert_committed(installed, 200, 1, DONE);
    let trusted = daemon.trust(ID, &installed["digest"], granted(), 1);
    assert_committed(trusted.await, 200, 2, DONE);
    let enabled = daemon.send(in_project("enable", &one, 2)).await;
    assert_committed(enabled, 200, 3, DONE);
    let enabled = daemon.send(in_project("enable", &two, 3)).await;
    assert_committed(enabled, 200, 4, REAPED);
    let both = daemon.service(ID).await;
    let last_stop = || {
        let data = daemon.fixture.root().join("state").join(ID).join("data");
        let stops = fs::read_to_string(data.join("stops")).unwrap();
        let last: Value = serde_json::from_str(stops.lines().last().unwrap()).unwrap();
        last["reason"].clone()
    };

    let disabled = daemon.send(in_project("disable", &one, 4)).await;
    let disabled = assert_committed(disabled, 200, 5, REAPED);
    assert_eq!(disabled["effective"], true);
    assert_eq!(last_stop(), "reconfigure");
    assert_ne!(daemon.service(ID).await.epoch, both.epoch);

    let disabled = daemon.send(in_project("disable", &two, 5)).await;
    let disabled = assert_committed(disabled, 200, 6, REAPED);
    assert_eq!(disabled["effective"], false);
    assert_eq!(last_stop(), "disabled");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disable_is_202_until_the_service_is_proven_gone() {
    let daemon = Daemon::start().await;
    let service = daemon.activate(ID).await;
    // The service's folder is swapped for one that the cleanup does not own.
    let folders = daemon.fixture.root().join("state").join(ID);
    let folders = fs::read_dir(folders.join("tmp/lifecycle")).unwrap();
    let mut folders = folders.map(|entry| entry.unwrap().path());
    let folder = folders.find(|path| path.is_dir()).unwrap();
    let moved = folder.with_extension("moved");
    fs::rename(&folder, &moved).unwrap();
    fs::create_dir(&folder).unwrap();

    let disabled = daemon.send(disable(ID, 3)).await;
    assert_committed(disabled, 202, 4, ["pending", "pending"]);
    assert!(!service.alive());
    fs::remove_dir(&folder).unwrap();
    fs::rename(&moved, &folder).unwrap();
    eventually("the retry proves it", || {
        daemon.supervisor().snapshot(ID).stopped
    })
    .await;
    assert!(!folder.exists());
    daemon.stop().await;
}

/// The writer first finishes a change that died after its commit point. The
/// refusal that follows is not about that change, but its service must stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_that_finished_an_earlier_change_stops_its_service() {
    let daemon = Daemon::start().await;
    let service = daemon.activate(ID).await;
    let writer = RegistryWriter::new(daemon.fixture.config.path().to_path_buf());
    writer.crash_at(Some(CrashPoint::AfterStateRename(0)));
    let died = writer
        .disable(ID, 3, EnablementScope::Global, &HashSet::new())
        .unwrap_err();
    assert!(service.alive());

    let refused = daemon.send(enable(ID, 3)).await;
    let refused = assert_refused(refused, 409, "state_revision_conflict", kept(4));
    assert_ne!(refused, died.operation_id);
    assert!(!service.alive());
    assert!(daemon.supervisor().snapshot(ID).stopped);
    daemon.stop().await;
}

/// The registry was unreadable when the disable ended, so its pass could not
/// stop the service. The enable after it must not keep the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_enable_after_an_unfinished_disable_starts_a_new_activation() {
    let daemon = Daemon::start().await;
    let first = daemon.activate(ID).await;
    let (disabling, go_on) = daemon
        .hold(disable(ID, 3), CrashPoint::AfterStateRename(0))
        .await;
    let staging = daemon.fixture.root().join("staging");
    let operation = staging.join(&daemon.fixture.entries("staging")[0]);
    let staged = operation.join("installs.json");
    let away = daemon.fixture.config.path().join("installs.json");
    fs::rename(&staged, &away).unwrap();
    go_on.send(()).unwrap();
    let unfinished = disabling.await.unwrap();
    let facts = (Some(true), Some(4));
    assert_refused(unfinished, 500, "registry_recovery_required", facts);
    assert!(first.alive());

    fs::rename(&away, &staged).unwrap();
    let enabled = daemon.send(enable(ID, 4)).await;
    // The supervisor also retries the failed pass by itself. If its pass comes
    // first, it stops the old service and leaves the enable nothing to reap.
    let retried_first = enabled.1["mutation"]["reap"] == "not_required";
    let progress = if retried_first { DONE } else { REAPED };
    assert_committed(enabled, 200, 5, progress);
    assert!(!first.alive());
    assert_ne!(daemon.service(ID).await.epoch, first.epoch);
    daemon.stop().await;
}

// What a removal deletes.

/// The retry deletes what the removal left, but not the data of a package that
/// was installed again in the meantime.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_package_reinstalled_after_a_pending_removal_keeps_its_data() {
    let daemon = Daemon::start().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let notes = daemon.state_folder(ID).join("data/notes");
    let state = daemon.fixture.root().join("state");
    let away = daemon.fixture.config.path().join("away");
    // While every state folder is behind a link, nothing there can be deleted.
    let install_then_remove = async |daemon: &Daemon, revision| {
        let installed = daemon.send(install(&path, revision)).await;
        assert_committed(installed, 200, revision + 1, DONE);
        fs::create_dir_all(notes.parent().unwrap()).unwrap();
        fs::write(&notes, "kept").unwrap();
        let removal = remove(ID, revision + 1, true);
        let (removing, go_on) = daemon.hold(removal, CrashPoint::AfterJournal).await;
        fs::rename(&state, &away).unwrap();
        symlink(&away, &state).unwrap();
        go_on.send(()).unwrap();
        assert_committed(removing.await.unwrap(), 202, revision + 2, FILES_LEFT);
        assert_eq!(daemon.trusts(ID).await, None);
        assert_eq!(daemon.fixture.entries("transactions").len(), 1);
    };
    let unblock = || {
        fs::remove_file(&state).unwrap();
        fs::rename(&away, &state).unwrap();
    };

    install_then_remove(&daemon, 0).await;
    assert_committed(daemon.send(install(&path, 2)).await, 200, 3, DONE);
    unblock();
    daemon.stop().await;
    let daemon = daemon.restart().await;
    assert_eq!(fs::read_to_string(&notes).unwrap(), "kept");
    assert_committed(daemon.send(remove(ID, 3, false)).await, 200, 4, DONE);
    assert_eq!(fs::read_to_string(&notes).unwrap(), "kept");
    daemon.assert_no_leftovers();

    install_then_remove(&daemon, 4).await;
    unblock();
    daemon.stop().await;
    let daemon = daemon.restart().await;
    assert!(!daemon.state_folder(ID).exists());
    daemon.assert_no_leftovers();
    daemon.stop().await;
}

/// A package can put links into its folders, or have one of its folders
/// replaced by one. The link goes; what it names is somebody else's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_deletes_links_and_never_what_they_name() {
    let daemon = Daemon::start().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let outside = tempfile::tempdir().unwrap();
    let theirs = outside.path().join("data/theirs");
    fs::create_dir(outside.path().join("data")).unwrap();
    fs::write(&theirs, "theirs").unwrap();
    let folder = daemon.state_folder(ID);
    let payloads = daemon.fixture.root().join("store").join(ID);

    let mut revision = 0;
    for purge in [false, true] {
        let installed = daemon.send(install(&path, revision)).await;
        assert_committed(installed, 200, revision + 1, DONE);
        fs::create_dir_all(folder.join("data")).unwrap();
        fs::create_dir_all(folder.join("tmp")).unwrap();
        fs::hard_link(&theirs, folder.join("data/same")).unwrap();
        for link in ["data/link", "cache", "tmp/lifecycle"] {
            symlink(outside.path(), folder.join(link)).unwrap();
        }
        let removed = daemon.send(remove(ID, revision + 1, purge)).await;
        assert_committed(removed, 200, revision + 2, DONE);
        assert_eq!(fs::read_to_string(&theirs).unwrap(), "theirs");
        if purge {
            assert!(!folder.exists());
        } else {
            assert_eq!(daemon.fixture.entries(&format!("state/{ID}")), ["data"]);
            fs::remove_dir_all(&folder).unwrap();
        }

        // Both of its folders become links after the last look at them.
        let installed = daemon.send(install(&path, revision + 2)).await;
        assert_committed(installed, 200, revision + 3, DONE);
        fs::create_dir_all(&folder).unwrap();
        let (removing, go_on) = daemon
            .hold(remove(ID, revision + 3, purge), CrashPoint::AfterJournal)
            .await;
        for (index, own) in [&folder, &payloads].into_iter().enumerate() {
            let away = format!("{purge}-{index}");
            fs::rename(own, daemon.fixture.config.path().join(away)).unwrap();
            symlink(outside.path(), own).unwrap();
        }
        go_on.send(()).unwrap();
        assert_committed(removing.await.unwrap(), 200, revision + 4, DONE);
        assert!(folder.symlink_metadata().is_err());
        assert!(payloads.symlink_metadata().is_err());
        assert_eq!(fs::read_to_string(&theirs).unwrap(), "theirs");
        revision += 4;
    }
    daemon.stop().await;
}

// Shutdown.

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_stops_services_without_waiting_for_a_copy() {
    let daemon = Daemon::start().await;
    let service = daemon.activate(ID).await;
    let other = daemon.fixture.package("other", OTHER, "1.0.0");
    let (copying, go_on) = daemon
        .hold(install(&other, 3), CrashPoint::DuringCopy)
        .await;
    let begun = Instant::now();
    let stopping = tokio::spawn({
        let daemon = daemon.clone();
        async move { daemon.stop().await }
    });
    eventually("the service stops", || !service.alive()).await;
    assert!(begun.elapsed() < crate::EXTENSION_CHANGE_GRACE);
    assert!(!copying.is_finished());

    go_on.send(()).unwrap();
    let refused = copying.await.unwrap();
    assert_refused(refused, 503, "extension_state_busy", UNREAD);
    stopping.await.unwrap();
    assert_eq!(daemon.fixture.revision(), 3);
    assert!(daemon.fixture.entries("quarantine").is_empty());
}

/// Up to its commit point a change can still be refused, and leaves nothing.
#[tokio::test]
async fn shutdown_refuses_every_change_before_its_commit_point() {
    let daemon = Daemon::unsupervised().await;
    let path = daemon.fixture.package("noop", ID, "1.0.0");
    let (publishing, go_on) = daemon
        .hold(install(&path, 0), CrashPoint::BeforeRootPublish)
        .await;
    daemon.state.shutdown.cancel();
    go_on.send(()).unwrap();
    let refused = publishing.await.unwrap();
    assert_refused(refused, 503, "extension_state_busy", kept(0));
    let refused = daemon.send(install(&path, 0)).await;
    assert_refused(refused, 503, "extension_state_busy", UNREAD);
    let left: Vec<_> = fs::read_dir(daemon.fixture.config.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("extensions"))
        .collect();
    assert_eq!(left, [".extensions-acquisition.lock"]);

    let daemon = daemon.restart().await;
    assert_committed(daemon.send(install(&path, 0)).await, 200, 1, DONE);
    let (disabling, go_on) = daemon.hold(disable(ID, 1), CrashPoint::BeforeJournal).await;
    daemon.state.shutdown.cancel();
    go_on.send(()).unwrap();
    let refused = disabling.await.unwrap();
    assert_refused(refused, 503, "extension_state_busy", kept(1));
    for left in ["staging", "transactions"] {
        assert!(daemon.fixture.entries(left).is_empty(), "{left}");
    }
    assert_eq!(daemon.fixture.revision(), 1);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_finishes_a_change_past_its_journal_for_the_next_start() {
    let daemon = Daemon::start().await;
    let service = daemon.activate(ID).await;
    let (disabling, go_on) = daemon.hold(disable(ID, 3), CrashPoint::AfterJournal).await;
    daemon.state.shutdown.cancel();
    go_on.send(()).unwrap();
    let disabled = disabling.await.unwrap();
    assert_committed(disabled, 202, 4, ["pending", "pending"]);
    daemon.stop().await;
    assert!(!service.alive());

    let next = daemon.restart().await;
    eventually("the next start reads the registry", || {
        next.supervisor().reconciled_revision() == Some(4)
    })
    .await;
    assert!(next.supervisor().snapshot(ID).stopped);
    next.stop().await;
}

/// The clock is simulated, so the limit passes as soon as nothing else runs.
#[tokio::test(start_paused = true)]
async fn shutdown_gives_up_on_a_change_that_never_ends() {
    let lifecycle = permission_test_state().extension_lifecycle;
    let supervisor = ExtensionSupervisor::new_with_lifecycle(lifecycle);
    let changes = TaskTracker::new();
    changes.spawn(std::future::pending::<()>());
    let begun = Instant::now();
    let stopped = crate::stop_extension_host(&supervisor, &changes);
    let stopped = tokio::time::timeout(PATIENCE, stopped).await;
    stopped.expect("shutdown waits for ever");
    assert!(begun.elapsed() >= crate::EXTENSION_CHANGE_GRACE);
}
