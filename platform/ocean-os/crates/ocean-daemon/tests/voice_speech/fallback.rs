use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn key(s: &str) -> Option<String> {
    Some(s.to_string())
}

fn status(code: u16) -> SttError {
    SttError::Status {
        status: StatusCode::from_u16(code).unwrap(),
        detail: format!("boom{code}"),
    }
}

async fn run(
    xai_key: Option<String>,
    openai_key: Option<String>,
    xai: Result<&'static str, SttError>,
    openai: Result<&'static str, SttError>,
) -> (SttOutcome, usize, usize) {
    let xai_calls = AtomicUsize::new(0);
    let openai_calls = AtomicUsize::new(0);
    let outcome = transcribe_with_fallback(
        xai_key,
        openai_key,
        |_| {
            xai_calls.fetch_add(1, Ordering::SeqCst);
            async move { xai.map(str::to_string) }
        },
        |_| {
            openai_calls.fetch_add(1, Ordering::SeqCst);
            async move { openai.map(str::to_string) }
        },
    )
    .await;
    (
        outcome,
        xai_calls.load(Ordering::SeqCst),
        openai_calls.load(Ordering::SeqCst),
    )
}

fn transcribed(outcome: SttOutcome) -> (SttProvider, String) {
    match outcome {
        SttOutcome::Transcribed { provider, text } => (provider, text),
        other => panic!("expected Transcribed, got {other:?}"),
    }
}

fn failed(outcome: SttOutcome) -> String {
    let (code, body) = stt_response(outcome);
    assert_eq!(code, StatusCode::BAD_GATEWAY);
    body["error"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn xai_success_skips_openai() {
    let (outcome, x, o) = run(key("x"), key("o"), Ok("from xai"), Ok("from openai")).await;
    assert_eq!((x, o), (1, 0));
    assert_eq!(transcribed(outcome), (SttProvider::Xai, "from xai".into()));
}

#[tokio::test]
async fn missing_xai_key_uses_openai() {
    let (outcome, x, o) = run(None, key("o"), Ok("from xai"), Ok("from openai")).await;
    assert_eq!((x, o), (0, 1));
    let (provider, text) = transcribed(outcome);
    assert_eq!(provider, SttProvider::OpenAi);
    assert_eq!(provider.as_str(), "openai");
    assert_eq!(text, "from openai");
}

#[tokio::test]
async fn xai_5xx_falls_back_to_openai() {
    let (outcome, x, o) = run(key("x"), key("o"), Err(status(503)), Ok("fallback")).await;
    assert_eq!((x, o), (1, 1));
    assert_eq!(
        transcribed(outcome),
        (SttProvider::OpenAi, "fallback".into())
    );
}

#[tokio::test]
async fn xai_transport_error_falls_back_to_openai() {
    let (outcome, x, o) = run(
        key("x"),
        key("o"),
        Err(SttError::Transport("reset".into())),
        Ok("fallback"),
    )
    .await;
    assert_eq!((x, o), (1, 1));
    assert_eq!(transcribed(outcome).0, SttProvider::OpenAi);
}

#[tokio::test]
async fn neither_key_returns_503_naming_both_credentials() {
    let (outcome, x, o) = run(None, None, Ok("a"), Ok("b")).await;
    assert_eq!((x, o), (0, 0));
    let (code, body) = stt_response(outcome);
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    let error = body["error"].as_str().unwrap();
    assert_eq!(error, NO_STT_CREDENTIAL_ERROR);
    assert!(error.contains("XAI_API_KEY"));
    assert!(error.contains("OCEAN_OPENAI_REALTIME_API_KEY"));
}

#[tokio::test]
async fn xai_4xx_does_not_fall_back() {
    let (outcome, x, o) = run(key("x"), key("o"), Err(status(401)), Ok("fallback")).await;
    assert_eq!((x, o), (1, 0));
    let error = failed(outcome);
    assert!(error.starts_with("xAI: "), "{error}");
    assert!(error.contains("boom401"));
}

#[tokio::test]
async fn xai_5xx_without_openai_key_returns_502() {
    let (outcome, x, o) = run(key("x"), None, Err(status(500)), Ok("fallback")).await;
    assert_eq!((x, o), (1, 0));
    assert!(failed(outcome).starts_with("xAI: "));
}

#[tokio::test]
async fn both_providers_failing_reports_both_errors() {
    let (outcome, x, o) = run(key("x"), key("o"), Err(status(502)), Err(status(500))).await;
    assert_eq!((x, o), (1, 1));
    let error = failed(outcome);
    assert!(error.starts_with("xAI: "), "{error}");
    assert!(error.contains("boom502"));
    assert!(error.contains("; OpenAI: "));
    assert!(error.contains("boom500"));
}

#[tokio::test]
async fn openai_only_failure_is_prefixed_openai() {
    let (outcome, x, o) = run(None, key("o"), Ok("a"), Err(status(500))).await;
    assert_eq!((x, o), (0, 1));
    let error = failed(outcome);
    assert!(error.starts_with("OpenAI: "), "{error}");
    assert!(!error.contains("xAI"));
}

#[test]
fn transcribed_maps_to_200_text() {
    let (code, body) = stt_response(SttOutcome::Transcribed {
        provider: SttProvider::Xai,
        text: "hi".into(),
    });
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body, json!({ "text": "hi" }));
    assert_eq!(SttProvider::Xai.as_str(), "xai");
}

#[test]
fn xai_upstream_errors_map_to_fallback_policy() {
    for (err, fallback) in [
        (SttUpstreamError::Unavailable { status: 503 }, true),
        (SttUpstreamError::Unavailable { status: 429 }, false),
        (SttUpstreamError::Rejected { status: 401 }, false),
        (SttUpstreamError::Timeout, true),
        (SttUpstreamError::RequestFailed, true),
        (SttUpstreamError::Misconfigured, false),
        (SttUpstreamError::InvalidResponse, false),
    ] {
        assert_eq!(
            SttError::from_xai(err).warrants_fallback(),
            fallback,
            "{err:?}"
        );
    }
}
