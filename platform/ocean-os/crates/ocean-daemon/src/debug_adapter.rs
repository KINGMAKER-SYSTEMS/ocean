//! Execution-tier debug snapshots. Only startup profiles can name adapter
//! executables, working directories, or targets.

use std::{collections::BTreeMap, path::PathBuf, process::Stdio, sync::Arc, time::Duration};

use axum::{
    body::to_bytes,
    extract::{Path, Request, State},
    http::StatusCode,
    Json,
};
use ocean_dap::{Client, Error, Output};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    process::{Child, Command},
    sync::Semaphore,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    room_agent_authority::{operator, ApiError, MapOnly},
    AppState,
};

const MAX_PROFILES: usize = 8;
const MAX_CONFIG: usize = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_TIMEOUT: Duration = Duration::from_secs(30);
const DISCONNECT_GRACE: Duration = Duration::from_millis(750);
const STDERR_TAIL_GRACE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Operation {
    Launch,
    Attach,
}

impl Operation {
    fn command(self) -> &'static str {
        match self {
            Self::Launch => "launch",
            Self::Attach => "attach",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    name: String,
    adapter_id: String,
    executable: PathBuf,
    cwd: PathBuf,
    operation: Operation,
    #[serde(default)]
    args: Vec<String>,
    target: Map<String, Value>,
}

pub(super) struct Adapters {
    profiles: BTreeMap<String, Arc<Profile>>,
    slot: Arc<Semaphore>,
}

impl Default for Adapters {
    fn default() -> Self {
        Self {
            profiles: BTreeMap::new(),
            slot: Arc::new(Semaphore::new(1)),
        }
    }
}

fn valid_name(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

impl Adapters {
    pub(super) fn from_env() -> Self {
        match std::env::var("OCEAN_DAP_PROFILES") {
            Ok(raw) => Self::parse(&raw).unwrap_or_else(|| {
                tracing::warn!("Invalid OCEAN_DAP_PROFILES; debugging disabled");
                Self::default()
            }),
            Err(std::env::VarError::NotUnicode(_)) => {
                tracing::warn!("Invalid OCEAN_DAP_PROFILES; debugging disabled");
                Self::default()
            }
            Err(std::env::VarError::NotPresent) => Self::default(),
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        if raw.len() > MAX_CONFIG {
            return None;
        }
        let profiles: Vec<Profile> = serde_json::from_str(raw).ok()?;
        if profiles.len() > MAX_PROFILES {
            return None;
        }
        let mut adapters = Self::default();
        for profile in profiles {
            if !valid_name(&profile.name)
                || !valid_name(&profile.adapter_id)
                || !profile.executable.is_absolute()
                || !profile.cwd.is_absolute()
                || profile.target.is_empty()
            {
                return None;
            }
            let name = profile.name.clone();
            if adapters.profiles.insert(name, Arc::new(profile)).is_some() {
                return None;
            }
        }
        Some(adapters)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotRequest {
    profile: String,
}

pub(super) async fn snapshot(
    State(state): State<AppState>,
    Path(operation): Path<Operation>,
    request: Request,
) -> (StatusCode, Json<Value>) {
    if let Err(error) = operator(&state, request.headers()) {
        return error.response();
    }
    if state.debug_adapters.profiles.is_empty() || state.shutdown.is_cancelled() {
        return ApiError::service_unavailable("debug_unavailable").response();
    }
    let Ok(Ok(body)) = timeout(Duration::from_secs(2), to_bytes(request.into_body(), 512)).await
    else {
        return ApiError::bad_request("invalid_debug_request").response();
    };
    let Ok(body) = serde_json::from_slice::<MapOnly<SnapshotRequest>>(&body) else {
        return ApiError::bad_request("invalid_debug_request").response();
    };
    let Some(profile) = state
        .debug_adapters
        .profiles
        .get(&body.into_inner().profile)
        .filter(|profile| profile.operation == operation)
        .cloned()
    else {
        return ApiError::not_found("debug_profile_not_found").response();
    };
    let Ok(slot) = state.debug_adapters.slot.clone().try_acquire_owned() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":"debug_busy"})),
        );
    };

    let cancel = state.shutdown.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    // Retain the slot through adapter teardown, including after HTTP cancellation.
    match tokio::spawn(async move {
        let _slot = slot;
        run(&profile, cancel).await
    })
    .await
    {
        Ok(result) => result,
        Err(_) => ApiError::internal("debug_unavailable").response(),
    }
}

type SessionResult = (StatusCode, Json<Value>);

async fn run(profile: &Profile, cancel: CancellationToken) -> SessionResult {
    if cancel.is_cancelled() {
        return ApiError::service_unavailable("debug_canceled").response();
    }
    let mut command = Command::new(&profile.executable);
    command
        .args(&profile.args)
        .current_dir(&profile.cwd)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let Ok(mut child) = command.spawn() else {
        return ApiError::service_unavailable("debug_adapter_unavailable").response();
    };
    let mut stderr = child.stderr.take().expect("piped stderr");
    let mut client = Client::new(
        child.stdout.take().expect("piped stdout"),
        child.stdin.take().expect("piped stdin"),
        REQUEST_TIMEOUT,
    );
    let mut adapter_stderr = Output::default();
    let result = {
        let work = supervise(profile, &mut child, &mut client, cancel);
        tokio::pin!(work);
        let drain = async {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = stderr.read(&mut buffer).await {
                adapter_stderr.push(&buffer[..count]);
            }
        };
        tokio::pin!(drain);
        tokio::select! {
            biased;
            () = &mut drain => work.await,
            result = &mut work => {
                // Collect the final diagnostics even if an adapter descendant
                // keeps its inherited stderr pipe open.
                let _ = timeout(STDERR_TAIL_GRACE, &mut drain).await;
                result
            }
        }
    };
    let output = client.output();
    let output = json!({
        "stdout": output.stdout.text(), "stdout_truncated": output.stdout.truncated,
        "stderr": output.stderr.text(), "stderr_truncated": output.stderr.truncated,
        "adapter_stderr": adapter_stderr.text(), "adapter_stderr_truncated": adapter_stderr.truncated,
    });
    match result {
        Ok(stack) => (
            StatusCode::OK,
            Json(json!({"stack":stack, "output":output})),
        ),
        Err(error) => {
            let (status, code) = match error {
                Error::Timeout => (StatusCode::GATEWAY_TIMEOUT, "debug_timeout"),
                Error::Ended => (StatusCode::BAD_GATEWAY, "debug_adapter_ended"),
                Error::Rejected => (StatusCode::BAD_GATEWAY, "debug_adapter_rejected"),
                Error::Canceled => (StatusCode::SERVICE_UNAVAILABLE, "debug_canceled"),
                _ => (StatusCode::BAD_GATEWAY, "debug_protocol_error"),
            };
            (status, Json(json!({"error":code, "output":output})))
        }
    }
}

async fn supervise(
    profile: &Profile,
    child: &mut Child,
    client: &mut Client<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    cancel: CancellationToken,
) -> Result<Value, Error> {
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Canceled),
        result = timeout(SESSION_TIMEOUT, inspect(profile, client)) => result.unwrap_or(Err(Error::Timeout)),
        _ = child.wait() => Err(Error::Ended),
    };
    let terminate = profile.operation == Operation::Launch;
    let result = if result.is_ok() {
        let close = client.request("disconnect", json!({"terminateDebuggee": terminate}));
        timeout(DISCONNECT_GRACE, close)
            .await
            .unwrap_or(Err(Error::Timeout))
            .and(result)
    } else {
        if let Err(error) = result {
            client.close(error);
        }
        let _ = client.send_disconnect(terminate, DISCONNECT_GRACE).await;
        result
    };
    if !matches!(timeout(DISCONNECT_GRACE, child.wait()).await, Ok(Ok(_))) {
        #[cfg(unix)]
        if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
            // We created this process group and still own its unreaped leader.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        let _ = child.kill().await;
    }
    result
}

async fn inspect(
    profile: &Profile,
    client: &mut Client<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
) -> Result<Value, Error> {
    let capabilities = client
        .request(
            "initialize",
            json!({
                "clientID": "ocean", "adapterID": profile.adapter_id,
                "linesStartAt1": true, "columnsStartAt1": true, "pathFormat": "path",
                "supportsRunInTerminalRequest": false, "supportsStartDebuggingRequest": false,
            }),
        )
        .await?;
    let start = client
        .begin(
            profile.operation.command(),
            Value::Object(profile.target.clone()),
        )
        .await?;
    client.wait_initialized(start).await?;
    let config_done = capabilities["supportsConfigurationDoneRequest"] == true;
    if !config_done
        || capabilities["exceptionBreakpointFilters"]
            .as_array()
            .is_some_and(|filters| !filters.is_empty())
    {
        client
            .request("setExceptionBreakpoints", json!({"filters":[]}))
            .await?;
    }
    if config_done {
        client.request("configurationDone", json!({})).await?;
    }
    client.response(start).await?;
    let stop = client.stopped().await?;
    let thread = match stop["threadId"].as_i64() {
        Some(thread) => thread,
        None => client.request("threads", json!({})).await?["threads"][0]["id"]
            .as_i64()
            .ok_or(Error::Malformed)?,
    };
    client
        .request("stackTrace", json!({"threadId":thread, "levels":20}))
        .await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{body::Body, Router};
    use tower::ServiceExt;

    // This adapter only exchanges fixture messages. Even attach mode never
    // opens, launches or signals a debug target.
    const ADAPTER: &str = r#"
import json, pathlib, sys

operation, behavior = sys.argv[1:]
inp = sys.stdin.buffer
out = sys.stdout.buffer
seq = 0
pathlib.Path('spawned').touch()

def read(command):
    header = inp.readline()
    assert header.startswith(b'Content-Length: ')
    assert inp.readline() == b'\r\n'
    packet = json.loads(inp.read(int(header.split()[1])))
    assert packet['command'] == command
    return packet

def send(packet):
    global seq
    seq += 1
    packet['seq'] = seq
    body = json.dumps(packet).encode()
    out.write(('Content-Length: %d\r\n\r\n' % len(body)).encode() + body)
    out.flush()

def event(name, **body):
    send(dict(type='event', event=name, body=body))

def respond(request, **body):
    send(dict(type='response', request_seq=request['seq'], command=request['command'],
              success=True, body=body))

respond(read('initialize'), supportsConfigurationDoneRequest=True)
start = read(operation)
assert start['arguments'] == {'fixtureTarget': 'owned'}
if behavior == 'exit':
    sys.exit(0)
if behavior == 'stall':
    pathlib.Path('started').touch()
else:
    event('initialized')
    respond(read('configurationDone'))
    respond(start)
    event('output', category='stdout', output='o' * 25000)
    event('output', category='stderr', output='err')
    sys.stderr.write('adapter-diagnostic' + 'd' * 25000)
    sys.stderr.flush()
    event('stopped', threadId=7)
    stack = read('stackTrace')
    assert stack['arguments'] == {'threadId': 7, 'levels': 20}
    respond(stack, stackFrames=[{'name': 'fixture'}])
disconnect = read('disconnect')
assert disconnect['arguments']['terminateDebuggee'] == (operation == 'launch')
pathlib.Path('disconnected').touch()
respond(disconnect)
"#;

    fn fixture(tmp: &tempfile::TempDir, operation: &str, behavior: &str) -> (AppState, Router) {
        let mut state = crate::tests::fake_convene_state(tmp);
        let profiles = json!([{
            "name":"fixture", "adapter_id":"test", "executable":"/usr/bin/python3",
            "cwd":tmp.path(), "operation":operation, "args":["-I", "-c", ADAPTER, operation, behavior],
            "target":{"fixtureTarget":"owned"}
        }]);
        state.debug_adapters = Arc::new(Adapters::parse(&profiles.to_string()).unwrap());
        let app =
            crate::app_router(Default::default(), Default::default()).with_state(state.clone());
        (state, app)
    }

    async fn request(
        app: Router,
        operation: &str,
        key: Option<&str>,
        body: &str,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method("POST")
            .uri(format!("/v1/debug/{operation}"));
        if let Some(key) = key {
            request = request.header("x-ocean-operator", key);
        }
        let response = app
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 512 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    const KEY: Option<&str> = Some("test-room-operator");
    const PROFILE: &str = r#"{"profile":"fixture"}"#;

    #[tokio::test]
    async fn debug_routes_require_operator_and_exact_configured_operation() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut state, app) = fixture(&tmp, "attach", "normal");
        assert_eq!(
            request(app.clone(), "attach", None, PROFILE).await.1["error"],
            "operator_credential_missing"
        );
        assert_eq!(
            request(app.clone(), "attach", Some("wrong"), PROFILE)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(app.clone(), "launch", KEY, PROFILE).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(app, "attach", KEY, r#"{"profile":"fixture","pid":123}"#)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        state.debug_adapters = Arc::default();
        let app = crate::app_router(Default::default(), Default::default()).with_state(state);
        assert_eq!(
            request(app, "attach", KEY, PROFILE).await.1["error"],
            "debug_unavailable"
        );
        assert!(!tmp.path().join("spawned").exists());
    }

    #[tokio::test]
    async fn debug_routes_capture_bounded_separate_output_and_disconnect() {
        for operation in ["launch", "attach"] {
            let tmp = tempfile::tempdir().unwrap();
            let (_, app) = fixture(&tmp, operation, "normal");
            let (status, body) = request(app, operation, KEY, PROFILE).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["stack"]["stackFrames"][0]["name"], "fixture");
            let output = &body["output"];
            assert_eq!(
                output["stdout"].as_str().unwrap().len(),
                ocean_dap::OUTPUT_LIMIT
            );
            assert_eq!(output["stdout_truncated"], true);
            assert_eq!(output["stderr"], "err");
            assert!(output["adapter_stderr"]
                .as_str()
                .unwrap()
                .contains("adapter-diagnostic"));
            assert_eq!(
                output["adapter_stderr"].as_str().unwrap().len(),
                ocean_dap::OUTPUT_LIMIT
            );
            assert_eq!(output["adapter_stderr_truncated"], true);
            assert!(tmp.path().join("disconnected").exists());
        }
    }

    #[tokio::test]
    async fn debug_routes_release_slot_after_adapter_exit_or_caller_cancellation() {
        let exited = tempfile::tempdir().unwrap();
        let (state, app) = fixture(&exited, "launch", "exit");
        assert_eq!(
            request(app, "launch", KEY, PROFILE).await.1["error"],
            "debug_adapter_ended"
        );
        assert_eq!(state.debug_adapters.slot.available_permits(), 1);

        let stalled = tempfile::tempdir().unwrap();
        let (state, app) = fixture(&stalled, "attach", "stall");
        let driver = app.clone();
        let session = tokio::spawn(request(driver, "attach", KEY, PROFILE));
        timeout(Duration::from_secs(3), async {
            while !stalled.path().join("started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            request(app, "attach", KEY, PROFILE).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        session.abort();
        assert!(session.await.unwrap_err().is_cancelled());
        let _slot = timeout(Duration::from_secs(3), state.debug_adapters.slot.acquire())
            .await
            .unwrap()
            .unwrap();
        assert!(stalled.path().join("disconnected").exists());
    }
}
