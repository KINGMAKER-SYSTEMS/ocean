use super::*;
use crate::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
use crate::{voice_realtime, voice_realtime_session};
use axum::http::StatusCode;
use axum::{extract::State, Json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SCRIPT_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempScript(PathBuf);

impl TempScript {
    #[cfg(unix)]
    fn write(name: &str, body: &str) -> Self {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let seq = SCRIPT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir();
        let base = format!("ocean-codex-mock-{name}-{}-{seq}", std::process::id());
        let (tmp, final_path) = (
            dir.join(format!("{base}.tmp")),
            dir.join(format!("{base}.sh")),
        );
        {
            let mut f = std::fs::File::create(&tmp).expect("create mock script");
            f.write_all(body.as_bytes()).expect("write mock script");
            f.sync_all().expect("sync mock script");
        }
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::rename(&tmp, &final_path).unwrap();
        // A concurrently forked child can briefly inherit the write fd, making
        // exec fail with ETXTBSY; probe until the script is executable.
        for _ in 0..200 {
            match std::process::Command::new(&final_path)
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .output()
            {
                Err(e) if e.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                _ => break,
            }
        }
        Self(final_path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct EnvGuard(Option<String>);

impl EnvGuard {
    fn set(value: &Path) -> Self {
        let prev = std::env::var(BIN_ENV).ok();
        std::env::set_var(BIN_ENV, value);
        Self(prev)
    }
}

impl EnvGuard {
    fn set_raw(value: &str) -> Self {
        Self::set(Path::new(value))
    }

    fn unset() -> Self {
        let prev = std::env::var(BIN_ENV).ok();
        std::env::remove_var(BIN_ENV);
        Self(prev)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.0 {
            Some(v) => std::env::set_var(BIN_ENV, v),
            None => std::env::remove_var(BIN_ENV),
        }
    }
}

#[cfg(unix)]
fn mock_script(name: &str, version: &str, on_start: &str) -> TempScript {
    let body = format!(
        "#!/bin/sh\n\
if [ \"$1\" = \"--version\" ]; then echo '{version}'; exit 0; fi\n\
while IFS= read -r line; do\n\
  id=$(printf '%s\\n' \"$line\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n\
  case \"$line\" in\n\
    *'\"method\":\"initialize\"'*) printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"userAgent\":\"mock\"}}}}\\n' \"$id\" ;;\n\
    *'\"method\":\"thread/start\"'*) printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"thread\":{{\"id\":\"thr_mock_1\"}}}}}}\\n' \"$id\" ;;\n\
    *'\"method\":\"thread/realtime/start\"'*)\n\
      offer=$(printf '%s\\n' \"$line\" | sed -n 's/.*\"webrtc\":{{\"sdp\":\"\\([^\"]*\\)\"}}.*/\\1/p')\n\
      thread=$(printf '%s\\n' \"$line\" | sed -n 's/.*\"threadId\":\"\\([^\"]*\\)\".*/\\1/p')\n\
      {on_start}\n\
      ;;\n\
    *'\"method\":\"thread/realtime/stop\"'*)\n\
      thread=$(printf '%s\\n' \"$line\" | sed -n 's/.*\"threadId\":\"\\([^\"]*\\)\".*/\\1/p')\n\
      printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{}}}}\\n' \"$id\"\n\
      printf '{{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/closed\",\"params\":{{\"threadId\":\"%s\"}}}}\\n' \"$thread\"\n\
      ;;\n\
  esac\ndone\n"
    );
    TempScript::write(name, &body)
}

#[cfg(unix)]
fn session_script(name: &str, on_start: &str) -> TempScript {
    mock_script(name, "codex 0.169.0", on_start)
}

#[cfg(unix)]
async fn write_session_env(_name: &str, values: &[(&str, String)]) -> LockHeldRestore {
    // Hold the shared env lock across capture, mutation AND restore: the
    // returned guard keeps it until the fixture body (and its handler) finish,
    // so parallel tests cannot swap another fixture's app-server binary,
    // credentials, or provider order mid-run. Callers must NOT already hold
    // `AUTO_CONVENE_ENV_LOCK` (a tokio mutex is not reentrant).
    let restore_guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let restore = TestEnvRestore::capture(&[
        BIN_ENV,
        ENV_REALTIME_PROVIDERS,
        ENV_REALTIME_CODEX_ACCOUNT,
        "OCEAN_AUTH_FILE",
        "OCEAN_CODEX_AUTH_FILE",
        "OCEAN_CODEX_BACKUP_AUTH_FILES",
        "OCEAN_VOICE_REALTIME_UPSTREAM_URL",
        "OCEAN_OPENAI_REALTIME_API_KEY",
        "OPENAI_REALTIME_API_KEY",
        "OCEAN_MODEL",
        "OCEAN_YOLO",
        "OCEAN_CONFIG_DIR",
    ]);
    // The host may carry real voice credentials; the codex-plan tests must
    // not silently fall through to them.
    std::env::remove_var("OCEAN_OPENAI_REALTIME_API_KEY");
    std::env::remove_var("OPENAI_REALTIME_API_KEY");
    std::env::remove_var("OCEAN_VOICE_REALTIME_UPSTREAM_URL");
    for (name, value) in values {
        std::env::set_var(name, value);
    }
    LockHeldRestore {
        restore,
        restore_guard,
    }
}

/// `TestEnvRestore` fused with the env-lock guard, so both drop together at
/// the end of the fixture body — restore before release.
#[cfg(unix)]
struct LockHeldRestore {
    restore: TestEnvRestore,
    restore_guard: tokio::sync::MutexGuard<'static, ()>,
}

/// Loopback mint upstream: bind a server answering the GA client-secret shape
/// without touching api.openai.com, and return its URL. The caller sets
/// `OCEAN_VOICE_REALTIME_UPSTREAM_URL` inside its own single `write_session_env`
/// acquisition — this helper must not touch the env lock (a tokio mutex is not
/// reentrant, and the fallback test needs the lock again afterwards).
#[cfg(unix)]
async fn spawn_mint_upstream() -> String {
    let mint = axum::Router::new().route(
        "/v1/realtime/client_secrets",
        axum::routing::post(|| async {
            (
                StatusCode::OK,
                axum::Json(json!({"value": "sess_secret_fallback", "expires_at": 1234})),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/realtime/client_secrets",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move { axum::serve(listener, mint).await.unwrap() });
    url
}

fn session_request(offer: &str) -> voice_realtime::RealtimeSessionRequest {
    voice_realtime::RealtimeSessionRequest {
        session_id: None,
        model: None,
        purpose: voice_realtime::RealtimePurpose::Conversation,
        planner_context: None,
        offer_sdp: offer.into(),
    }
}

/// Happy path: provider order resolves codex-plan first, the mock app-server
/// answers the offer, and the response names `codex-plan` with the answer SDP.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn realtime_session_codex_plan_answers_offer() {
    let script = session_script(
        "session-ok",
        "printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/started\",\"params\":{\"threadId\":\"%s\"}}\\n' \"$thread\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/sdp\",\"params\":{\"threadId\":\"%s\",\"sdp\":\"answer:%s\"}}\\n' \"$thread\" \"$offer\"",
    );
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("auth.json"),
        r#"{"openai-codex":{"type":"oauth","access":"session-token","accountId":"acct-session"}}"#,
    )
    .unwrap();
    let envs = [
        (BIN_ENV, script.path().to_string_lossy().into_owned()),
        (
            "OCEAN_AUTH_FILE",
            tmp.path().join("auth.json").to_string_lossy().into_owned(),
        ),
    ];
    let _restore = write_session_env("codex-ok", &envs).await;
    let state = fake_convene_state(&tmp);
    let (status, Json(body)) =
        voice_realtime_session(State(state), Json(session_request("v=0 ocean-offer"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["provider"], "codex-plan");
    assert_eq!(body["answer_sdp"], "answer:v=0 ocean-offer");
    assert!(body.get("client_secret").is_none());
}

/// Forced AuthOrLimit on the codex-plan path falls through to openai-api and
/// returns a minted client secret from the loopback mint server.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn realtime_session_auth_limit_falls_back_to_openai_api() {
    let url = spawn_mint_upstream().await;
    let script = session_script(
        "session-fallback",
        "printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":-32000,\"message\":\"realtime conversation requires API key auth\"}}\\n' \"$id\"",
    );
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("auth.json"),
        r#"{"openai-codex":{"type":"oauth","access":"fallback-token"}}"#,
    )
    .unwrap();
    let envs = [
        (BIN_ENV, script.path().to_string_lossy().into_owned()),
        (
            "OCEAN_AUTH_FILE",
            tmp.path().join("auth.json").to_string_lossy().into_owned(),
        ),
        (
            "OCEAN_OPENAI_REALTIME_API_KEY",
            "session-fallback-api-key".into(),
        ),
        ("OCEAN_VOICE_REALTIME_UPSTREAM_URL", url),
    ];
    let _restore = write_session_env("codex-fallback", &envs).await;
    let state = fake_convene_state(&tmp);
    let (status, Json(body)) =
        voice_realtime_session(State(state), Json(session_request("v=0 offer"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["provider"], "openai-api");
    assert_eq!(body["client_secret"], "sess_secret_fallback");
    assert_eq!(body["model"], voice_realtime::DEFAULT_REALTIME_MODEL);
    assert_eq!(body["expires_at"], 1234);
}

/// Provider order `["openai-api","codex-plan"]` serves `openai-api` first.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn realtime_session_respects_provider_order_openai_api_first() {
    let url = spawn_mint_upstream().await;
    let tmp = tempfile::tempdir().unwrap();
    let envs = [
        (
            ENV_REALTIME_PROVIDERS,
            r#"["openai-api","codex-plan"]"#.into(),
        ),
        (BIN_ENV, "/nonexistent/should-not-run".into()),
        (
            "OCEAN_OPENAI_REALTIME_API_KEY",
            "session-api-first-key".into(),
        ),
        ("OCEAN_VOICE_REALTIME_UPSTREAM_URL", url),
    ];
    let _restore = write_session_env("api-first", &envs).await;
    let state = fake_convene_state(&tmp);
    let (status, Json(body)) =
        voice_realtime_session(State(state), Json(session_request("v=0 offer"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["provider"], "openai-api");
    assert_eq!(body["client_secret"], "sess_secret_fallback");
}

/// Explicit labeled account selection resolves through `provider_accounts`:
/// a backup Codex CLI home (`OCEAN_CODEX_BACKUP_AUTH_FILES`) binds `CODEX_HOME`,
/// while an unknown label or bare Ocean auth-file block refuses to spend primary.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn realtime_session_labeled_codex_account_is_respected() {
    let script = session_script(
        "session-labeled",
        "printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/sdp\",\"params\":{\"threadId\":\"%s\",\"sdp\":\"labeled:%s\"}}\\n' \"$thread\" \"$CODEX_HOME\"",
    );
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("auth.json"),
        r#"{"openai-codex":{"type":"oauth","access":"main-token"},"openai-codex#oceanonly":{"type":"oauth","access":"ocean-only-token","accountId":"acct-ocean"}}"#,
    )
    .unwrap();
    let backup_home = tmp.path().join("2");
    std::fs::create_dir_all(&backup_home).unwrap();
    let backup_auth = backup_home.join("auth.json");
    std::fs::write(
        &backup_auth,
        r#"{"tokens":{"access_token":"backup-two-token","account_id":"acct-two"}}"#,
    )
    .unwrap();
    let envs = [
        (BIN_ENV, script.path().to_string_lossy().into_owned()),
        (
            "OCEAN_AUTH_FILE",
            tmp.path().join("auth.json").to_string_lossy().into_owned(),
        ),
        (
            ocean_providers::ENV_CODEX_BACKUP_AUTH_FILES,
            backup_auth.to_string_lossy().into_owned(),
        ),
        (ENV_REALTIME_CODEX_ACCOUNT, "openai-codex#2".into()),
    ];
    {
        let _restore = write_session_env("codex-labeled", &envs).await;
        let state = fake_convene_state(&tmp);
        let (status, Json(body)) =
            voice_realtime_session(State(state), Json(session_request("v=0 offer"))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["provider"], "codex-plan");
        assert_eq!(
            body["answer_sdp"],
            format!("labeled:{}", backup_home.display())
        );
    }

    for bad_label in ["openai-codex#missing", "openai-codex#oceanonly"] {
        let envs = [
            (BIN_ENV, script.path().to_string_lossy().into_owned()),
            (
                "OCEAN_AUTH_FILE",
                tmp.path().join("auth.json").to_string_lossy().into_owned(),
            ),
            (
                ocean_providers::ENV_CODEX_BACKUP_AUTH_FILES,
                backup_auth.to_string_lossy().into_owned(),
            ),
            (ENV_REALTIME_CODEX_ACCOUNT, bad_label.into()),
        ];
        let _restore = write_session_env("codex-labeled-bad", &envs).await;
        let state = fake_convene_state(&tmp);
        let (status, Json(body)) =
            voice_realtime_session(State(state), Json(session_request("v=0 offer"))).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "label {bad_label}");
        assert_eq!(
            body["error"],
            "no realtime voice provider could serve the session"
        );
    }
}

/// Assistant transcript notifications from `codex app-server` relay into the
/// chat session transcript through the same handoff append path as the API flow.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn realtime_session_relays_transcript_into_chat_session() {
    let script = session_script(
        "session-relay",
        "printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/sdp\",\"params\":{\"threadId\":\"%s\",\"sdp\":\"answer-relay\"}}\\n' \"$thread\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/transcript/delta\",\"params\":{\"threadId\":\"%s\",\"role\":\"assistant\",\"delta\":\"Hello \"}}\\n' \"$thread\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/transcript/delta\",\"params\":{\"threadId\":\"%s\",\"role\":\"assistant\",\"delta\":\"Ocean\"}}\\n' \"$thread\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/transcript/done\",\"params\":{\"threadId\":\"%s\",\"role\":\"assistant\",\"text\":\"Hello Ocean\"}}\\n' \"$thread\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/closed\",\"params\":{\"threadId\":\"%s\",\"reason\":\"done\"}}\\n' \"$thread\"",
    );
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("auth.json"),
        r#"{"openai-codex":{"type":"oauth","access":"relay-token"}}"#,
    )
    .unwrap();
    let envs = [
        (BIN_ENV, script.path().to_string_lossy().into_owned()),
        (
            "OCEAN_AUTH_FILE",
            tmp.path().join("auth.json").to_string_lossy().into_owned(),
        ),
    ];
    let _restore = write_session_env("codex-relay", &envs).await;
    let state = fake_convene_state(&tmp);
    let (session_id, _, _) = state
        .runtime
        .create_session(&tmp.path().to_string_lossy(), Some("surface-web".into()))
        .expect("create session");
    let mut req = session_request("v=0 relay-offer");
    req.session_id = Some(session_id.to_string());
    let (status, Json(body)) = voice_realtime_session(State(state.clone()), Json(req)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["provider"], "codex-plan");
    assert_eq!(body["answer_sdp"], "answer-relay");

    let mut found = false;
    for _ in 0..40 {
        let detail = state.runtime.session_detail(session_id).unwrap();
        if detail
            .transcript
            .iter()
            .any(|entry| entry.text == "[voice handoff] Hello Ocean")
        {
            found = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(found, "expected relayed assistant transcript in session");
}

fn sample_start_params(thread_id: &str, offer: &str) -> RealtimeStartParams {
    RealtimeStartParams {
        thread_id: thread_id.into(),
        output_modality: "audio".into(),
        transport: RealtimeTransport::webrtc(offer),
        voice: "alloy".into(),
        model: "gpt-realtime".into(),
        prompt: "hello".into(),
    }
}

#[test]
fn version_gate() {
    assert!(!version_supported("codex 0.168.9"));
    assert!(!version_supported("codex-cli 0.168"));
    assert!(!version_supported("codex-cli v0.168.0"));
    assert!(!version_supported("not a version"));
    assert!(version_supported("codex 0.169.0"));
    assert!(version_supported("codex-cli v0.169.0"));
    assert!(version_supported("codex 0.169.0-alpha.1"));
    assert!(version_supported("codex 1.0.0"));
}

#[test]
fn failure_classification() {
    assert!(matches!(
        Error::classify("realtime conversation requires API key auth"),
        Error::AuthOrLimit(_)
    ));
    assert!(matches!(
        Error::classify("usage limit exceeded"),
        Error::AuthOrLimit(_)
    ));
    assert!(matches!(
        Error::classify("usage_limit_reached: try again later"),
        Error::AuthOrLimit(_)
    ));
    assert!(matches!(
        Error::classify("codex binary unavailable: not found"),
        Error::Other(_)
    ));
    assert!(matches!(
        Error::classify("codex version must be at least 0.169"),
        Error::Other(_)
    ));
}

#[test]
fn start_params_wire_shape_and_notifications() {
    let wire = serde_json::to_value(sample_start_params("thr_1", "v=0 offer-sdp")).unwrap();
    assert_eq!(wire["threadId"], "thr_1");
    assert_eq!(wire["outputModality"], "audio");
    assert_eq!(wire["transport"]["webrtc"]["sdp"], "v=0 offer-sdp");
    assert_eq!(wire["voice"], "alloy");
    assert_eq!(wire["model"], "gpt-realtime");
    assert_eq!(wire["prompt"], "hello");

    let cases = [
        ("thread/realtime/started", json!({"threadId": "thr_1"})),
        (
            "thread/realtime/sdp",
            json!({"threadId": "thr_1", "sdp": "answer-sdp"}),
        ),
        (
            "thread/realtime/outputAudio/delta",
            json!({"audio": {"data": "AAAA", "sampleRate": 24000, "numChannels": 1}}),
        ),
        (
            "thread/realtime/transcript/delta",
            json!({"delta": "hi", "role": "assistant"}),
        ),
        (
            "thread/realtime/transcript/done",
            json!({"text": "hi there", "role": "assistant"}),
        ),
        (
            "thread/realtime/error",
            json!({"message": "usage limit exceeded"}),
        ),
        (
            "thread/realtime/closed",
            json!({"threadId": "thr_1", "reason": "stopped"}),
        ),
    ];
    for (method, params) in cases {
        assert!(
            RealtimeNotification::parse(method, params)
                .unwrap()
                .is_some(),
            "{method}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn sdp_offer_round_trip() {
    let script = mock_script(
        "roundtrip",
        "codex 0.169.0",
        "printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/started\",\"params\":{\"threadId\":\"%s\"}}\\n' \"$thread\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/sdp\",\"params\":{\"threadId\":\"%s\",\"sdp\":\"answer:%s\"}}\\n' \"$thread\" \"$offer\"",
    );
    let mut client = {
        let _lock = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = EnvGuard::set(script.path());
        Client::spawn().await.expect("spawn mock codex app-server")
    };
    let thread_id = client.start_thread().await.expect("start_thread");
    assert_eq!(thread_id, "thr_mock_1");
    let answer = client
        .start(sample_start_params(&thread_id, "v=0 offer-sdp"))
        .await
        .expect("realtime start");
    assert_eq!(answer.sdp, "answer:v=0 offer-sdp");
    assert!(matches!(
        client.next_notification().await.unwrap(),
        Some(RealtimeNotification::Started(_))
    ));
    client.stop(&thread_id).await.expect("realtime stop");
    assert!(matches!(
        client.next_notification().await.unwrap(),
        Some(RealtimeNotification::Closed(_))
    ));
    let _ = client.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn version_below_gate_and_missing_binary_are_unavailable() {
    let old = mock_script("old", "codex 0.168.9", "");
    assert!(matches!(
        Client::spawn_with_bin(old.path().to_str().unwrap()).await,
        Err(Error::Unavailable(_))
    ));
    assert!(matches!(
        Client::spawn_with_bin("/nonexistent/ocean-codex-missing-bin").await,
        Err(Error::Unavailable(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn upstream_auth_and_limit_errors_classify_as_auth_or_limit() {
    let auth = mock_script(
        "auth-err",
        "codex 0.169.0",
        "printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":-32000,\"message\":\"realtime conversation requires API key auth\"}}\\n' \"$id\"",
    );
    let mut client = Client::spawn_with_bin(auth.path().to_str().unwrap())
        .await
        .expect("spawn auth-err mock");
    assert!(matches!(
        client.start(sample_start_params("thr_auth", "offer")).await,
        Err(Error::AuthOrLimit(_))
    ));
    let _ = client.shutdown().await;

    let limit = mock_script(
        "limit-err",
        "codex 0.169.0",
        "printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$id\"\n\
         printf '{\"jsonrpc\":\"2.0\",\"method\":\"thread/realtime/error\",\"params\":{\"threadId\":\"thr_limit\",\"message\":\"usage limit exceeded\"}}\\n'",
    );
    let mut client = Client::spawn_with_bin(limit.path().to_str().unwrap())
        .await
        .expect("spawn limit-err mock");
    assert!(matches!(
        client
            .start(sample_start_params("thr_limit", "offer"))
            .await,
        Err(Error::AuthOrLimit(_))
    ));
    let _ = client.shutdown().await;
}

#[test]
fn from_message_extracts_method_and_params() {
    use serde_json::json;
    // No "method" (a JSON-RPC response) and unknown methods are ignored.
    assert_eq!(
        RealtimeNotification::from_message(&json!({"jsonrpc":"2.0","id":1,"result":{}})),
        Ok(None)
    );
    assert_eq!(
        RealtimeNotification::from_message(
            &json!({"method":"thread/realtime/unknown","params":{"threadId":"t"}})
        ),
        Ok(None)
    );
    // A missing "params" key defaults to Null, which cannot deserialize into
    // the `Closed` struct: pin the current Err(Other) behaviour.
    assert!(matches!(
        RealtimeNotification::from_message(&json!({"method":"thread/realtime/closed"})),
        Err(Error::Other(_))
    ));
    // Known method with valid params yields the matching variant.
    assert_eq!(
        RealtimeNotification::from_message(&json!({
            "jsonrpc":"2.0",
            "method":"thread/realtime/closed",
            "params":{"threadId":"thr_1","reason":"bye"}
        })),
        Ok(Some(RealtimeNotification::Closed(Closed {
            thread_id: Some("thr_1".into()),
            reason: Some("bye".into()),
        })))
    );
    assert_eq!(
        RealtimeNotification::from_message(&json!({"method":"thread/realtime/closed","params":{}})),
        Ok(Some(RealtimeNotification::Closed(Closed {
            thread_id: None,
            reason: None,
        })))
    );
}

#[tokio::test]
async fn resolve_bin_trims_and_defaults() {
    let _lock = AUTO_CONVENE_ENV_LOCK.lock().await;
    {
        let _env = EnvGuard::unset();
        assert_eq!(resolve_bin(), "codex");
    }
    {
        let _env = EnvGuard::set_raw("   ");
        assert_eq!(resolve_bin(), "codex");
    }
    {
        let _env = EnvGuard::set_raw(" /x/codex ");
        assert_eq!(resolve_bin(), "/x/codex");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn check_version_probes_stdout_then_stderr() {
    let probe = |name: &str, body: &str| TempScript::write(name, &format!("#!/bin/sh\n{body}\n"));
    async fn run(script: &TempScript) -> Result<(), Error> {
        check_version(script.path().to_str().unwrap()).await
    }

    let ok = probe("cv-stdout", "echo 'codex 0.169.0'");
    assert_eq!(run(&ok).await, Ok(()));

    let stderr_only = probe("cv-stderr", "echo 'codex 0.169.0' >&2");
    assert_eq!(run(&stderr_only).await, Ok(()));

    let failing = probe("cv-exit1", "echo 'codex 0.169.0'; exit 1");
    assert!(matches!(run(&failing).await, Err(Error::Unavailable(_))));

    let old = probe("cv-old", "echo 'codex 0.168.9'");
    assert!(matches!(run(&old).await, Err(Error::Unavailable(_))));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn transient_etxtbsy_retries_and_succeeds() {
    let script = mock_script("busy", "codex 0.169.0", "");
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .open(script.path())
        .expect("open mock script for writing");

    let raw_err = Command::new(script.path())
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect_err("open writer should trigger ETXTBSY on Linux");
    assert_eq!(raw_err.kind(), io::ErrorKind::ExecutableFileBusy);

    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        drop(writer);
    });

    let mut client = Client::spawn_with_bin(script.path().to_str().unwrap())
        .await
        .expect("spawn should retry past transient ETXTBSY");
    let _ = client.shutdown().await;
    release.await.expect("release writer task");
}
