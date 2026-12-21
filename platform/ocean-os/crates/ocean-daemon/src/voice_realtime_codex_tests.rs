use super::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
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
  esac\n\
done\n"
    );
    TempScript::write(name, &body)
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
        let _lock = ENV_LOCK.lock().await;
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
async fn version_below_gate_and_missing_binary_are_other_errors() {
    let old = mock_script("old", "codex 0.168.9", "");
    assert!(matches!(
        Client::spawn_with_bin(old.path().to_str().unwrap()).await,
        Err(Error::Other(_))
    ));
    assert!(matches!(
        Client::spawn_with_bin("/nonexistent/ocean-codex-missing-bin").await,
        Err(Error::Other(_))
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
